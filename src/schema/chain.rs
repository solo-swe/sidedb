//! The chain of schema versions a database keeps (ADR-004): each version named by the hash of its canonical JSON, the
//! first holding kinds, each later one a lens from its parent. Versions only accumulate: the merge keeps every one.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use super::{Aggregate, EventRule, FieldSpec, KindSchema, Lens, VersionKinds};
use crate::{Error, FieldType, Kind, Result, SortKey};

/// The most bytes one version's JSON may have, in a database's record or a schema file: data from a remote is capped
/// (design §5).
pub(crate) const MAX_VERSION_BYTES: usize = 64 * 1024;

/// A schema version's name: the hash of its canonical JSON, 32 hex digits. The same schema, from the same parent by
/// the same lens, has the same name on every replica.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct VersionId(String);

impl VersionId {
    /// Two FNV-1a hashes of `bytes`, with different seeds: no secret is at stake (whoever can push can set a schema),
    /// only that different versions get different names.
    pub(crate) fn of(bytes: &[u8]) -> Self {
        let hash = |seed: &[u8]| {
            seed.iter()
                .chain(bytes)
                .fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
                    (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3)
                })
        };
        Self(format!(
            "{:016x}{:016x}",
            hash(b""),
            hash(b"sidedb schema\0")
        ))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for VersionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A version's name that isn't 32 lower-case hex digits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("not a schema version: expected 32 lower-case hex digits")]
pub struct MalformedVersionId;

impl FromStr for VersionId {
    type Err = MalformedVersionId;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        if s.len() == 32 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
            Ok(Self(s.to_owned()))
        } else {
            Err(MalformedVersionId)
        }
    }
}

impl TryFrom<String> for VersionId {
    type Error = MalformedVersionId;

    fn try_from(s: String) -> Result<Self, Self::Error> {
        s.parse()
    }
}

impl From<VersionId> for String {
    fn from(id: VersionId) -> Self {
        id.0
    }
}

/// A kind as a schema's JSON declares it, by name: its fields' types, its link relations' target kinds, and which
/// fields are indexed, searched and derived.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct KindDecl {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    fields: BTreeMap<String, FieldType>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    links: BTreeMap<String, BTreeSet<String>>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    index: BTreeSet<String>,
    /// The keys of each index over several fields (ADR-011).
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    index_by: BTreeSet<Vec<SortKey>>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    search: BTreeSet<String>,
    /// The searched lists whose entries are maps, each with the key of an entry's text; a field here isn't in `search`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    search_entries: BTreeMap<String, String>,
    /// The derived fields, each by its CEL expression (ADR-005).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    derive: BTreeMap<String, String>,
    /// The events sidedb derives, by the event's kind.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    events: BTreeMap<String, EventRule>,
    /// The rules that settle a concurrent write, by field, each a CEL expression (ADR-006).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    resolve: BTreeMap<String, String>,
    /// The aggregates over the items linking to its items (ADR-008), by name.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    aggregates: BTreeMap<String, Aggregate>,
}

impl KindDecl {
    pub(crate) fn of(schema: &KindSchema) -> Self {
        Self {
            fields: schema
                .fields
                .iter()
                .map(|(name, spec)| (name.clone(), spec.ty))
                .collect(),
            links: schema
                .links
                .iter()
                .map(|(rel, targets)| {
                    (
                        rel.clone(),
                        targets.iter().map(|k| k.as_str().to_owned()).collect(),
                    )
                })
                .collect(),
            index: schema.indexed.clone(),
            index_by: schema.indexes.clone(),
            search: schema
                .searched
                .iter()
                .filter(|(_, key)| key.is_none())
                .map(|(field, _)| field.clone())
                .collect(),
            search_entries: schema
                .searched
                .iter()
                .filter_map(|(field, key)| Some((field.clone(), key.clone()?)))
                .collect(),
            derive: schema.expressions.clone(),
            events: schema.events.clone(),
            resolve: schema.resolve.clone(),
            aggregates: schema.aggregates.clone(),
        }
    }

    /// Why one of its expressions is refused: the field's or event's name, and the reason.
    pub(crate) fn check_expressions(&self) -> Result<(), (String, String)> {
        self.schema(Kind::from("")).check_expressions()
    }

    /// The kind it declares, kept under `physical`: every field's physical key its name.
    fn schema(&self, physical: Kind) -> KindSchema {
        let mut schema = KindSchema::new();
        schema.key = Some(physical);
        for (field, ty) in &self.fields {
            schema.fields.insert(
                field.clone(),
                FieldSpec {
                    ty: *ty,
                    key: field.clone(),
                    default: None,
                    lineage: Vec::new(),
                },
            );
        }
        schema.links = self
            .links
            .iter()
            .map(|(rel, targets)| {
                (
                    rel.clone(),
                    targets.iter().map(|t| Kind::from(t.as_str())).collect(),
                )
            })
            .collect();
        schema.indexed.clone_from(&self.index);
        schema.indexes.clone_from(&self.index_by);
        schema.searched = (self.search.iter().map(|field| (field.clone(), None)))
            .chain(
                self.search_entries
                    .iter()
                    .map(|(field, key)| (field.clone(), Some(key.clone()))),
            )
            .collect();
        schema.expressions.clone_from(&self.derive);
        schema.events.clone_from(&self.events);
        schema.resolve.clone_from(&self.resolve);
        schema.aggregates.clone_from(&self.aggregates);
        schema
    }
}

/// The kinds a first version declares: every field's physical key its name.
pub(crate) fn first_kinds(declared: &BTreeMap<String, KindDecl>) -> VersionKinds {
    let mut kinds = VersionKinds::default();
    for (name, decl) in declared {
        let physical = Kind::from(name.as_str());
        let schema = decl.schema(physical.clone());
        kinds.used_kinds.insert(name.clone());
        kinds
            .used_keys
            .insert(name.clone(), decl.fields.keys().cloned().collect());
        kinds.kinds.insert(physical, schema);
    }
    kinds
}

/// One version as the database keeps it: a first one holds `kinds`; any other names its `parent` and the `lens` from
/// it. Its name is the hash of this, as JSON.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct VersionEntry {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) parent: Option<VersionId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) kinds: Option<BTreeMap<String, KindDecl>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) lens: Option<Lens>,
}

impl VersionEntry {
    /// The canonical JSON: maps in key order, as serde writes them.
    pub(crate) fn json(&self) -> String {
        serde_json::to_string(self)
            .expect("a version's JSON is made of strings, maps and finite numbers")
    }

    pub(crate) fn id(&self) -> VersionId {
        VersionId::of(self.json().as_bytes())
    }

    /// Whether it is one of the two shapes a version has.
    fn well_formed(&self) -> bool {
        matches!(
            (&self.parent, &self.kinds, &self.lens),
            (None, Some(_), None) | (Some(_), None, Some(_))
        )
    }

    /// The version `json`, as a remote or a file has it: refused when it's too large, isn't a version, or holds an
    /// operation this sidedb doesn't know.
    pub(crate) fn parse(json: &str) -> Result<Self> {
        if json.len() > MAX_VERSION_BYTES {
            return Err(Error::MalformedSchema(format!(
                "a version is at most {MAX_VERSION_BYTES} bytes of JSON"
            )));
        }
        let entry: Self =
            serde_json::from_str(json).map_err(|e| Error::MalformedSchema(e.to_string()))?;
        if !entry.well_formed() {
            return Err(Error::MalformedSchema(
                "a version is either kinds, or a parent and a lens".into(),
            ));
        }
        Ok(entry)
    }
}

/// A new schema version, as [`Schema::update`](crate::Schema::update) and `sidedb schema update` take it. [The schema guide] has the file's forms and every operation.
///
/// [The schema guide]: https://github.com/solo-swe/sidedb/blob/main/docs/SideDBSchemaGuide.md
///
/// In JSON, either a first schema, for a database that has none:
/// ```json
/// {"kinds": {"task": {"fields": {"title": "scalar", "notes": "text"}, "index": ["title"]}}}
/// ```
/// or a lens from `parent`, the database's head when left out, with the kinds it must lead to, checked when given:
/// ```json
/// {"lens": [{"op": "rename_field", "kind": "task", "from": "title", "to": "name"}],
///  "kinds": {"task": {"fields": {"name": "scalar", "notes": "text"}, "index": ["name"]}}}
/// ```
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SchemaChange {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) parent: Option<VersionId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) kinds: Option<BTreeMap<String, KindDecl>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) lens: Option<Lens>,
}

impl SchemaChange {
    /// A lens from the database's head.
    #[must_use]
    pub fn new(lens: Lens) -> Self {
        Self {
            parent: None,
            kinds: None,
            lens: Some(lens),
        }
    }

    /// A first schema, for a database with none yet: the kinds [`SchemaChange::kind`] gives.
    #[must_use]
    pub fn first() -> Self {
        Self {
            parent: None,
            kinds: Some(BTreeMap::new()),
            lens: None,
        }
    }

    /// A kind of a first schema; of a lens, a kind it must lead to, checked when it's applied.
    #[must_use]
    #[allow(
        clippy::needless_pass_by_value,
        reason = "a builder takes the kind's schema as KindSchema's builders make it"
    )]
    pub fn kind(mut self, kind: impl Into<crate::Kind>, schema: crate::KindSchema) -> Self {
        self.kinds
            .get_or_insert_default()
            .insert(kind.into().as_str().to_owned(), KindDecl::of(&schema));
        self
    }

    /// The version the lens starts from, instead of the head: needed when the database has several heads.
    #[must_use]
    pub fn parent(mut self, parent: VersionId) -> Self {
        self.parent = Some(parent);
        self
    }

    /// Reads a schema file.
    ///
    /// # Errors
    /// [`Error::MalformedSchema`] for JSON that isn't a schema change, or past 64 KiB.
    pub fn from_json(json: &str) -> Result<Self> {
        if json.len() > MAX_VERSION_BYTES {
            return Err(Error::MalformedSchema(format!(
                "a schema file is at most {MAX_VERSION_BYTES} bytes"
            )));
        }
        let change: Self =
            serde_json::from_str(json).map_err(|e| Error::MalformedSchema(e.to_string()))?;
        if change.lens.is_none() && (change.kinds.is_none() || change.parent.is_some()) {
            return Err(Error::MalformedSchema(
                "a schema change is either kinds, or a lens with an optional parent and kinds"
                    .into(),
            ));
        }
        Ok(change)
    }
}

/// One version a database keeps ([`Schema::list`](crate::Schema::list)): its parent and what it changed.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[non_exhaustive]
pub struct SchemaVersion {
    pub id: VersionId,
    /// `None` for the first version, which declares the kinds.
    pub parent: Option<VersionId>,
    /// What it changed of its parent; `None` for the first version.
    pub lens: Option<Lens>,
    /// No other version names it as its parent.
    pub head: bool,
}

/// A version's kinds in full ([`Schema::show`](crate::Schema::show)): each kind's fields, links, indexed and
/// searched fields, derived fields, events and the rules that settle a concurrent write. In JSON, its `kinds` are a
/// first schema's, as [`SchemaChange::from_json`] reads them.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[non_exhaustive]
pub struct SchemaDescription {
    /// `None` for a database with no schema yet, which has no kinds.
    pub version: Option<VersionId>,
    kinds: BTreeMap<String, KindDecl>,
}

impl SchemaDescription {
    /// The version `id`'s kinds, as `chain` resolves them.
    pub(crate) fn of(chain: &SchemaChain, id: Option<&VersionId>) -> Result<Self> {
        let Some(id) = id else {
            return Ok(Self {
                version: None,
                kinds: BTreeMap::new(),
            });
        };
        let kinds = chain
            .kinds_at(id)
            .ok_or_else(|| Error::UnknownSchemaVersion(id.clone()))?;
        Ok(Self {
            version: Some(id.clone()),
            kinds: kinds
                .kinds
                .iter()
                .map(|(name, schema)| (name.as_str().to_owned(), KindDecl::of(schema)))
                .collect(),
        })
    }

    /// Its kinds' names, in order.
    pub fn kinds(&self) -> impl Iterator<Item = &str> {
        self.kinds.keys().map(String::as_str)
    }

    /// Its kinds as a first schema: what a new database would be made with to start where this version is.
    #[must_use]
    pub fn first_schema(&self) -> SchemaChange {
        SchemaChange {
            parent: None,
            kinds: Some(self.kinds.clone()),
            lens: None,
        }
    }
}

impl SchemaChain {
    /// Every version it keeps, each after its parent: by how many versions come before it, then by name.
    pub(crate) fn versions(&self) -> Vec<SchemaVersion> {
        let heads = self.heads();
        let mut versions: Vec<(usize, SchemaVersion)> = self
            .entries
            .iter()
            .map(|(id, entry)| {
                (
                    self.lineage(id).len(),
                    SchemaVersion {
                        id: id.clone(),
                        parent: entry.parent.clone(),
                        lens: entry.lens.clone(),
                        head: heads.contains(id),
                    },
                )
            })
            .collect();
        versions.sort_by(|(a, x), (b, y)| a.cmp(b).then_with(|| x.id.cmp(&y.id)));
        versions.into_iter().map(|(_, version)| version).collect()
    }
}

/// The versions a database keeps, by name, each with its kinds. A version is left out and counted when it doesn't read
/// (a later sidedb's operation, or a form from before a format change), when its name isn't its hash, or when its kinds can't be reached: a parent the chain
/// lacks, or a lens that doesn't apply, its own or an ancestor's (a forged version). So every version kept, a head
/// included, has its kinds.
#[derive(Debug, Clone, Default)]
pub(crate) struct SchemaChain {
    pub(crate) entries: BTreeMap<VersionId, VersionEntry>,
    pub(crate) unreadable: usize,
    kinds: BTreeMap<VersionId, VersionKinds>,
}

impl SchemaChain {
    /// The chain from `(name, json)` pairs, as the database's record keeps them.
    pub(crate) fn of<'a>(versions: impl IntoIterator<Item = (&'a str, &'a str)>) -> Self {
        let mut chain = Self::default();
        for (name, json) in versions {
            match (name.parse::<VersionId>(), VersionEntry::parse(json)) {
                (Ok(id), Ok(entry)) if entry.id() == id => {
                    chain.entries.insert(id, entry);
                }
                _ => chain.unreadable += 1,
            }
        }
        chain.resolve();
        chain
    }

    /// The chain of `entries` under the names given, which `of` checks against their hashes: what a forged hash could
    /// make.
    #[cfg(test)]
    pub(crate) fn of_entries(entries: BTreeMap<VersionId, VersionEntry>) -> Self {
        let mut chain = Self {
            entries,
            ..Self::default()
        };
        chain.resolve();
        chain
    }

    /// Resolves every version's kinds once, each from its parent's, and leaves out the ones that can't be.
    fn resolve(&mut self) {
        let mut failed = BTreeSet::new();
        let ids: Vec<VersionId> = self.entries.keys().cloned().collect();
        for id in ids {
            // Up to a version resolved already, or a first version, or one that can't be
            let mut path: Vec<VersionId> = Vec::new();
            let mut on_path = BTreeSet::new();
            let mut at = id;
            let mut kinds = loop {
                if let Some(kinds) = self.kinds.get(&at) {
                    break Some(kinds.clone());
                }
                let Some(entry) = self.entries.get(&at) else {
                    break None;
                };
                // A name is its entry's hash, so a loop can't be made; it is still never followed
                if failed.contains(&at) || !on_path.insert(at.clone()) {
                    break None;
                }
                match (&entry.parent, &entry.kinds) {
                    (Some(parent), _) => {
                        let parent = parent.clone();
                        path.push(std::mem::replace(&mut at, parent));
                    }
                    (None, Some(declared)) => {
                        let kinds = first_kinds(declared);
                        self.kinds.insert(at, kinds.clone());
                        break Some(kinds);
                    }
                    (None, None) => {
                        failed.insert(at);
                        break None;
                    }
                }
            };
            // And down again, through each lens
            while let Some(id) = path.pop() {
                let lens = self.entries[&id].lens.as_ref();
                kinds = match (kinds, lens) {
                    (Some(parent), Some(lens)) => lens.apply(&parent, id.as_str()).ok(),
                    _ => None,
                };
                match &kinds {
                    Some(resolved) => {
                        self.kinds.insert(id, resolved.clone());
                    }
                    None => {
                        failed.insert(id);
                    }
                }
            }
        }
        self.unreadable += failed.len();
        self.entries.retain(|id, _| !failed.contains(id));
    }

    /// The versions no other names as its parent, in name order.
    pub(crate) fn heads(&self) -> Vec<VersionId> {
        let parents: BTreeSet<&VersionId> = self
            .entries
            .values()
            .filter_map(|e| e.parent.as_ref())
            .collect();
        self.entries
            .keys()
            .filter(|id| !parents.contains(id))
            .cloned()
            .collect()
    }

    /// `id` and every version before it that the chain holds.
    pub(crate) fn lineage(&self, id: &VersionId) -> BTreeSet<VersionId> {
        let mut lineage = BTreeSet::new();
        let mut at = Some(id);
        while let Some(id) = at
            && self.entries.contains_key(id)
            && lineage.insert(id.clone())
        {
            at = self.entries[id].parent.as_ref();
        }
        lineage
    }

    /// The kinds at `id`: its first version's, through every lens since. `None` when the chain lacks it.
    pub(crate) fn kinds_at(&self, id: &VersionId) -> Option<&VersionKinds> {
        self.kinds.get(id)
    }

    /// What every drop with a backwards default in the chain says a field reads as, by the kind's and the field's
    /// physical names: a replica on an older version reads it for an item written without the field.
    pub(crate) fn dropped(&self) -> BTreeMap<(Kind, String), crate::Scalar> {
        self.kinds
            .values()
            .flat_map(|kinds| kinds.dropped.clone())
            .collect()
    }
}
