//! Kinds and their schemas (design §2.3, ADR-004): what an application declares, the chain of versions the database
//! keeps, and how an item written under one version reads under another.
//!
//! Every field has a **physical key**, the name the document holds it under: the name it was created with, which a
//! rename keeps. A conversion gives the field a new key and keeps the old one written too, so replicas on either
//! version read the latest write; nothing is ever rewritten.

mod aggregate;
mod chain;
mod lens;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::{Deserialize, Serialize};

pub use aggregate::Aggregate;
pub(crate) use aggregate::{Combination, check_all as check_aggregates};
pub(crate) use chain::{KindDecl, SchemaChain, VersionEntry, first_kinds};
pub use chain::{MalformedVersionId, SchemaChange, SchemaDescription, SchemaVersion, VersionId};
pub(crate) use lens::JsonScalar;
pub use lens::{Lens, Mapping};

use crate::expression::{self, Expression, KindRules, PartRule};
use crate::{Error, Item, ItemId, Result, Scalar, SortKey, Value};

/// The application's name for what an item is (atm: `task`, `review`): set when the item is created, never changed.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(transparent)]
pub struct Kind(String);

impl Kind {
    #[must_use]
    pub fn new(name: impl Into<String>) -> Self {
        Self(name.into())
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for Kind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<&str> for Kind {
    fn from(name: &str) -> Self {
        Self::new(name)
    }
}

/// How a field merges when two replicas change it (design §2.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FieldType {
    /// Kept whole; the last writer wins, and a concurrent write is reported.
    Scalar,
    /// Merged character by character.
    Text,
    /// An ordered list both sides append to; both appends are kept.
    List,
    /// A number both sides increment; both increments count.
    ///
    /// Right for facts each replica adds on its own: views, votes, points spent. Wrong for counts of items' state,
    /// moved in the same write as the item ("a task left to do": `n_todo` down by one): two replicas changing one item
    /// apart both move the counter, and after a merge it holds both moves while the item counts once. Such counts are
    /// derived from the merged items, the same on every replica: an aggregate over the items that link to one
    /// ([`KindSchema::aggregate`]), a derived field, or an event on each item counted with
    /// [`Events::count`](crate::Events::count). The consistency guide's *Counting* has the case.
    Counter,
}

/// A field as one version has it.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct FieldSpec {
    pub(crate) ty: FieldType,
    /// Where the document holds it.
    pub(crate) key: String,
    /// What an item without it reads, from the lens that added it.
    pub(crate) default: Option<Scalar>,
    /// The keys it was converted from, oldest first: each still written, mapped back, so older replicas read it.
    pub(crate) lineage: Vec<Conversion>,
}

/// A key a field was converted from, and the mappings between it and the next key.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Conversion {
    pub(crate) key: String,
    pub(crate) ty: FieldType,
    /// From this key's value to the next key's.
    pub(crate) forward: Mapping,
    /// From the next key's value to this key's.
    pub(crate) backward: Mapping,
}

/// The value the document holds under `key`, when it is of type `ty`.
pub(crate) fn held(raw: &BTreeMap<String, Value>, key: &str, ty: FieldType) -> Option<Value> {
    raw.get(key)
        .filter(|value| {
            matches!(
                (ty, value),
                (FieldType::Scalar, Value::Scalar(_))
                    | (FieldType::Text, Value::Text(_))
                    | (FieldType::List, Value::List(_))
                    | (FieldType::Counter, Value::Counter(_))
            )
        })
        .cloned()
}

impl FieldSpec {
    /// The field's value from what the document holds, by physical key. Along a conversion's keys, oldest first, a
    /// key holds the latest write while its value maps back to the older key's; otherwise a replica that knows only
    /// the older key wrote after it, and the older value, mapped forward, is the latest.
    pub(crate) fn read(&self, raw: &BTreeMap<String, Value>) -> Option<Value> {
        let Some(first) = self.lineage.first() else {
            return held(raw, &self.key, self.ty);
        };
        let mut value = held(raw, &first.key, first.ty);
        for (at, step) in self.lineage.iter().enumerate() {
            let (key, ty) = self
                .lineage
                .get(at + 1)
                .map_or((self.key.as_str(), self.ty), |next| {
                    (next.key.as_str(), next.ty)
                });
            value = match held(raw, key, ty) {
                Some(stored) if step.backward.map(&stored) == value => Some(stored),
                _ => value.and_then(|v| step.forward.map(&v)),
            };
        }
        value
    }

    /// The values to write under the older keys for `value`, the field's latest: each mapped back from the next.
    pub(crate) fn older_values(&self, value: Option<Value>) -> Vec<(&Conversion, Option<Value>)> {
        let mut values = Vec::new();
        let mut value = value;
        for step in self.lineage.iter().rev() {
            value = value.and_then(|v| step.backward.map(&v));
            values.push((step, value.clone()));
        }
        values
    }
}

/// The most fields of a kind the index has a column for (ADR-011): an SQLite table has at most 2,000.
const MAX_COLUMNS: usize = 500;
/// The most indexes over several fields a kind has: each write of an item keeps them all.
const MAX_INDEXES: usize = 32;
const MAX_KEYS: usize = 8;

/// A kind's fields and link relations, and which fields the index answers queries and searches on.
#[derive(Debug, Clone, Default)]
pub struct KindSchema {
    pub(crate) fields: BTreeMap<String, FieldSpec>,
    pub(crate) links: BTreeMap<String, BTreeSet<Kind>>,
    pub(crate) indexed: BTreeSet<String>,
    /// The keys of each index over several fields ([`KindSchema::index_by`]).
    pub(crate) indexes: BTreeSet<Vec<SortKey>>,
    /// Each searched field, with the key of its entries' text when it has one ([`KindSchema::search_entries`]).
    pub(crate) searched: BTreeMap<String, Option<String>>,
    /// The derived fields, by name: each one's CEL expression (ADR-005).
    pub(crate) expressions: BTreeMap<String, String>,
    /// The rules that settle a concurrent write (ADR-006), by field: each one's CEL expression.
    pub(crate) resolve: BTreeMap<String, String>,
    /// The events sidedb derives itself, by the event's kind.
    pub(crate) events: BTreeMap<String, EventRule>,
    /// The aggregates over the items linking to its items (ADR-008), by name.
    pub(crate) aggregates: BTreeMap<String, Aggregate>,
    /// The name its items record, which a rename keeps; `None` until a version resolves it.
    pub(crate) key: Option<Kind>,
}

/// An event sidedb derives for an item (ADR-005): when `when`, a CEL expression, is true, an event at `time`, an
/// integer expression, with `subject`, `group` and `actor` when they give strings. The [derived data guide] says what
/// an expression reads, and has every function it may call.
///
/// [derived data guide]: https://github.com/solo-swe/sidedb/blob/main/docs/SideDBDerivedDataGuide.md
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EventRule {
    pub(crate) when: String,
    pub(crate) time: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) subject: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) group: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) actor: Option<String>,
}

impl EventRule {
    #[must_use]
    pub fn new(when: impl Into<String>, time: impl Into<String>) -> Self {
        Self {
            when: when.into(),
            time: time.into(),
            subject: None,
            group: None,
            actor: None,
        }
    }

    /// The event's text, as a timeline shows it (the item's title).
    #[must_use]
    pub fn subject(mut self, subject: impl Into<String>) -> Self {
        self.subject = Some(subject.into());
        self
    }

    /// What the event is counted and filtered by (`item.fields.sprint`).
    #[must_use]
    pub fn group(mut self, group: impl Into<String>) -> Self {
        self.group = Some(group.into());
        self
    }

    /// Who did it.
    #[must_use]
    pub fn actor(mut self, actor: impl Into<String>) -> Self {
        self.actor = Some(actor.into());
        self
    }

    /// Its expressions, by the part each is.
    pub(crate) fn sources(&self) -> impl Iterator<Item = (&'static str, &str)> {
        [
            ("when", Some(&self.when)),
            ("time", Some(&self.time)),
            ("subject", self.subject.as_ref()),
            ("group", self.group.as_ref()),
            ("actor", self.actor.as_ref()),
        ]
        .into_iter()
        .filter_map(|(part, source)| Some((part, source?.as_str())))
    }

    /// Why one of its expressions is refused, by its part.
    pub(crate) fn check(&self) -> Result<(), String> {
        for (part, source) in self.sources() {
            Expression::check(source).map_err(|reason| format!("{part}: {reason}"))?;
        }
        Ok(())
    }
}

impl KindSchema {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn field(mut self, name: impl Into<String>, field_type: FieldType) -> Self {
        let name = name.into();
        self.fields.insert(
            name.clone(),
            FieldSpec {
                ty: field_type,
                key: name,
                default: None,
                lineage: Vec::new(),
            },
        );
        self
    }

    /// Makes [`Items::list`](crate::Items::list) able to filter on the field: a scalar, a counter, or a list, whether the
    /// field is a list or a scalar holding one. A list is found by each of its strings, numbers and booleans, whole. A
    /// text isn't indexed ([`KindSchema::search`] finds its words), nor is a map.
    ///
    /// ```
    /// use sidedb::{FieldType, KindSchema, Query};
    /// let task = KindSchema::new().field("labels", FieldType::List).index("labels");
    /// let of_the_ui = Query::kind("task").eq("labels", "ui");
    /// let unlabeled = Query::kind("task").empty("labels");
    /// ```
    #[must_use]
    pub fn index(mut self, field: impl Into<String>) -> Self {
        self.indexed.insert(field.into());
        self
    }

    /// An index over several fields, for a list in their order ([`Order::by`](crate::Order::by)): each page is read from
    /// it, whatever its place in the list. One that begins with fields a query filters to one value serves that query's
    /// order by the fields after them.
    ///
    /// A key is a scalar, a counter, a derived field or an aggregate. A field here can be filtered on and ordered by, with
    /// no [`KindSchema::index`] of its own. A schema update refuses more than 8 keys, or more than 32 such indexes of a
    /// kind.
    ///
    /// ```
    /// use sidedb::{FieldType, KindSchema, SortKey};
    /// let task = KindSchema::new()
    ///     .field("sprint", FieldType::Scalar)
    ///     .field("rank", FieldType::Scalar)
    ///     .field("started_at", FieldType::Scalar)
    ///     .index_by([SortKey::descending("started_at")])
    ///     .index_by(["sprint", "rank"]); // a sprint's tasks by rank
    /// ```
    #[must_use]
    pub fn index_by<K: Into<SortKey>>(mut self, keys: impl IntoIterator<Item = K>) -> Self {
        self.indexes
            .insert(keys.into_iter().map(Into::into).collect());
        self
    }

    /// Makes [`Items::search`](crate::Items::search) find words in the field: a text, a scalar's string, or the strings
    /// of a list, whether the field is a list or a scalar holding one. Anything else in it isn't searched.
    ///
    /// A list is searched as one text: its entries can each have some of the words, but a `"phrase"` is within one.
    #[must_use]
    pub fn search(mut self, field: impl Into<String>) -> Self {
        self.searched.insert(field.into(), None);
        self
    }

    /// As [`KindSchema::search`], for a list whose entries are maps: also finds words in each one's string under `key`,
    /// and in none of its other values.
    ///
    /// ```
    /// use sidedb::{FieldType, KindSchema};
    /// // Each note is {"text": …, "author": …}: found by what it says, not by who wrote it
    /// let task = KindSchema::new().field("notes", FieldType::List).search_entries("notes", "text");
    /// ```
    #[must_use]
    pub fn search_entries(mut self, field: impl Into<String>, key: impl Into<String>) -> Self {
        self.searched.insert(field.into(), Some(key.into()));
        self
    }

    /// A field sidedb derives from `expression` in CEL (ADR-005), wherever the database is opened: kept in the index,
    /// where a query filters on it like an indexed field, and part of every item read. A change can't write it, and a
    /// name the kind also has as a field is the field's. The [derived data guide] says what an expression reads, and
    /// has every function it may call.
    ///
    /// [derived data guide]: https://github.com/solo-swe/sidedb/blob/main/docs/SideDBDerivedDataGuide.md
    #[must_use]
    pub fn derived(mut self, field: impl Into<String>, expression: impl Into<String>) -> Self {
        self.expressions.insert(field.into(), expression.into());
        self
    }

    /// How a concurrent write to `field` is settled (ADR-006): `expression`, in CEL, reads `item` and `values`, the
    /// values written concurrently in one order every replica sees, and gives the one to keep, or `null` to leave the
    /// clash unsettled. The sync that finds the clash writes the choice as this replica's own change.
    #[must_use]
    pub fn resolve(mut self, field: impl Into<String>, expression: impl Into<String>) -> Self {
        self.resolve.insert(field.into(), expression.into());
        self
    }

    /// An event sidedb derives for the kind's items, named `kind`, by `rule`.
    #[must_use]
    pub fn event(mut self, kind: impl Into<String>, rule: EventRule) -> Self {
        self.events.insert(kind.into(), rule);
        self
    }

    /// A count or a sum, `name`, over the items linking to this kind's (ADR-008): kept in the index from each linking
    /// item's part, read and queried like a derived field. Its name can't be a field's or a derived field's of the kind.
    #[must_use]
    pub fn aggregate(mut self, name: impl Into<String>, aggregate: Aggregate) -> Self {
        self.aggregates.insert(name.into(), aggregate);
        self
    }

    /// Why one of its expressions is refused: the field's, event's or aggregate's name, and the reason.
    pub(crate) fn check_expressions(&self) -> Result<(), (String, String)> {
        for (field, source) in &self.expressions {
            Expression::check(source).map_err(|reason| (field.clone(), reason))?;
        }
        for (name, aggregate) in &self.aggregates {
            aggregate.check().map_err(|reason| (name.clone(), reason))?;
        }
        for (name, rule) in &self.events {
            rule.check().map_err(|reason| (name.clone(), reason))?;
        }
        for (field, source) in &self.resolve {
            // A rule's choice is written as a scalar (ADR-006)
            if self.field_type(field) != Some(FieldType::Scalar) {
                return Err((
                    field.clone(),
                    format!("{field} isn't a scalar field: a rule settles a scalar"),
                ));
            }
            Expression::check_resolve(source).map_err(|reason| (field.clone(), reason))?;
        }
        Ok(())
    }

    /// Whether the index holds `field` for the kind's items, from an expression or an aggregate, and the kind has no
    /// field of the name.
    #[must_use]
    pub fn is_derived(&self, field: &str) -> bool {
        (self.expressions.contains_key(field) || self.aggregates.contains_key(field))
            && !self.fields.contains_key(field)
    }

    /// The derived fields, by name: those of `expressions` the kind doesn't also have as a field.
    pub(crate) fn derived_fields(&self) -> impl Iterator<Item = &str> {
        self.expressions
            .keys()
            .map(String::as_str)
            .filter(|field| !self.fields.contains_key(*field))
    }

    /// The fields the index has a column for, by name: those indexed, alone or with others, but a text, and those
    /// derived.
    pub(crate) fn columns(&self) -> BTreeSet<&str> {
        let keys = self.indexes.iter().flatten().map(|key| key.field.as_str());
        self.indexed
            .iter()
            .map(String::as_str)
            .chain(keys.filter(|field| self.fields.contains_key(*field)))
            .filter(|field| self.field_type(field) != Some(FieldType::Text))
            .chain(self.derived_fields())
            .chain(self.aggregates.keys().map(String::as_str))
            .collect()
    }

    /// Whether an index can have the field as a key: it has a column, and isn't a list.
    pub(crate) fn sorts_by(&self, field: &str) -> bool {
        self.columns().contains(field) && self.field_type(field) != Some(FieldType::List)
    }

    /// Why one of its indexes, or how many there are, is refused (ADR-011).
    pub(crate) fn check_indexes(&self) -> Result<(), String> {
        let columns = self.columns().len();
        if columns > MAX_COLUMNS {
            return Err(format!(
                "{columns} indexed and derived fields, over the limit of {MAX_COLUMNS}"
            ));
        }
        if self.indexes.len() > MAX_INDEXES {
            return Err(format!(
                "{} indexes over several fields, over the limit of {MAX_INDEXES}",
                self.indexes.len()
            ));
        }
        for keys in &self.indexes {
            if keys.is_empty() || keys.len() > MAX_KEYS {
                return Err(format!(
                    "an index by {} fields: it takes 1 to {MAX_KEYS}",
                    keys.len()
                ));
            }
            let mut fields = BTreeSet::new();
            for key in keys {
                if !fields.insert(&key.field) {
                    return Err(format!("an index by {} twice", key.field));
                }
                if !self.sorts_by(&key.field) {
                    return Err(format!(
                        "an index by {}, which isn't a scalar, a counter, a derived field or an aggregate of it",
                        key.field
                    ));
                }
            }
        }
        Ok(())
    }

    #[must_use]
    pub fn is_indexed(&self, field: &str) -> bool {
        self.indexed.contains(field)
    }

    #[must_use]
    pub fn is_searched(&self, field: &str) -> bool {
        self.searched.contains_key(field)
    }

    /// A link relation, and the kinds its target may be; no kinds means any kind.
    #[must_use]
    pub fn link<K: Into<Kind>>(
        mut self,
        rel: impl Into<String>,
        targets: impl IntoIterator<Item = K>,
    ) -> Self {
        self.links
            .insert(rel.into(), targets.into_iter().map(Into::into).collect());
        self
    }

    #[must_use]
    pub fn field_type(&self, name: &str) -> Option<FieldType> {
        self.fields.get(name).map(|spec| spec.ty)
    }

    /// Every field it declares, by name.
    pub(crate) fn fields(&self) -> impl Iterator<Item = (&str, FieldType)> {
        self.fields
            .iter()
            .map(|(name, spec)| (name.as_str(), spec.ty))
    }

    pub(crate) fn spec(&self, name: &str) -> Option<&FieldSpec> {
        self.fields.get(name)
    }

    /// The field whose own key is `key`, by name.
    pub(crate) fn name_of_key(&self, key: &str) -> Option<&str> {
        self.fields
            .iter()
            .find(|(_, spec)| spec.key == key)
            .map(|(name, _)| name.as_str())
    }

    /// Whether `key` is an older key of a converted field: written for older versions, never read as itself.
    pub(crate) fn is_lineage_key(&self, key: &str) -> bool {
        self.fields
            .values()
            .any(|spec| spec.lineage.iter().any(|step| step.key == key))
    }

    /// The name items of this kind record, `name` being its name at this version.
    pub(crate) fn physical(&self, name: &Kind) -> Kind {
        self.key.clone().unwrap_or_else(|| name.clone())
    }

    /// The kinds a link of `rel` may point to (empty: any), or `None` when the kind has no such relation.
    #[must_use]
    pub fn link_targets(&self, rel: &str) -> Option<&BTreeSet<Kind>> {
        self.links.get(rel)
    }
}

/// The kinds at one version, and what resolving them needs to carry on: every physical name used so far, and the
/// backwards defaults of the fields dropped.
#[derive(Debug, Clone, Default)]
pub(crate) struct VersionKinds {
    pub(crate) kinds: BTreeMap<Kind, KindSchema>,
    pub(crate) used_kinds: BTreeSet<String>,
    pub(crate) used_keys: BTreeMap<String, BTreeSet<String>>,
    pub(crate) dropped: BTreeMap<(Kind, String), Scalar>,
}

/// The schema a store opens at: the database's own ([`Schema::stored`], what a [`Database`](crate::Database) opens),
/// one version it keeps, or, for the engine's tests and the fuzzer, kinds and lenses given in code.
///
/// The kinds given with [`Schema::kind`] are the database's first version; each [`Schema::lens`] makes the next, in
/// order. The database keeps every version, and an item written under one reads under any other.
#[derive(Debug, Clone, Default)]
pub struct Schema {
    #[cfg(any(test, fuzzing))]
    declared: BTreeMap<Kind, KindSchema>,
    #[cfg(any(test, fuzzing))]
    lenses: Vec<Lens>,
    /// [`Schema::stored`]: the database's own head, whatever it is.
    stored: bool,
    /// [`Schema::stored_at`]: one version the database keeps, whatever its head.
    pinned: Option<VersionId>,
    /// The kinds at [`Schema::version`], by name.
    kinds: BTreeMap<Kind, KindSchema>,
    version: Option<VersionId>,
    /// The versions it declares, first to last.
    entries: Vec<(VersionId, VersionEntry)>,
    /// Why a lens or an expression was refused, when one was.
    refused: Option<SchemaRefusal>,
    /// The rules at [`Schema::version`] (derived fields, events, and what settles a concurrent write), compiled, by kind
    /// name: kinds with none are left out.
    rules: BTreeMap<Kind, KindRules>,
    /// The parts the items of each kind give to aggregates (ADR-008), compiled, by the linking kind's name: kinds that
    /// give none are left out.
    parts: BTreeMap<Kind, Vec<PartRule>>,
    /// Each kind's name by the name its items record.
    by_key: BTreeMap<Kind, Kind>,
    /// What a dropped field reads as for an older version, by the kind's and the field's physical names.
    dropped: BTreeMap<(Kind, String), Scalar>,
}

impl Schema {
    #[cfg(any(test, fuzzing))]
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The schema the database keeps: its head, as its last schema update left it. What the `sidedb`
    /// command opens a database with. A store opened with it follows the head: one a sync pulls, or another process
    /// sets, it reads, writes and indexes at from then on.
    #[must_use]
    pub fn stored() -> Self {
        Self {
            stored: true,
            ..Self::default()
        }
    }

    /// The version `version` the database keeps, as the database keeps it: a store opened with it reads and writes
    /// at that version through the lenses, and never follows the head.
    pub(crate) fn stored_at(version: VersionId) -> Self {
        Self {
            pinned: Some(version),
            ..Self::default()
        }
    }

    /// The version [`Schema::stored_at`] opens at.
    pub(crate) fn pinned(&self) -> Option<&VersionId> {
        self.pinned.as_ref()
    }

    /// A kind of the first version.
    #[cfg(any(test, fuzzing))]
    #[must_use]
    pub fn kind(mut self, kind: impl Into<Kind>, schema: KindSchema) -> Self {
        self.declared.insert(kind.into(), schema);
        self.resolve();
        self
    }

    /// The next version: this lens applied to the last. A lens that doesn't apply (a field it names isn't there, a
    /// conversion it can't make) fails the open with [`Error::LensRefused`].
    #[cfg(any(test, fuzzing))]
    #[must_use]
    pub fn lens(mut self, lens: Lens) -> Self {
        self.lenses.push(lens);
        self.resolve();
        self
    }

    #[must_use]
    pub fn get(&self, kind: &Kind) -> Option<&KindSchema> {
        self.kinds.get(kind)
    }

    /// Each kind the index has a table for: those with a column ([`KindSchema::columns`]).
    pub(crate) fn tables(&self) -> impl Iterator<Item = (&Kind, &KindSchema)> {
        self.kinds
            .iter()
            .filter(|(_, schema)| !schema.columns().is_empty())
    }

    /// The version it opens a database at, `None` for a schema with no kinds.
    #[must_use]
    pub fn version(&self) -> Option<&VersionId> {
        self.version.as_ref()
    }

    pub(crate) fn is_stored(&self) -> bool {
        self.stored
    }

    /// The versions it declares, first to last, or why one of its lenses or expressions is refused.
    pub(crate) fn entries(&self) -> Result<&[(VersionId, VersionEntry)]> {
        match &self.refused {
            Some(SchemaRefusal::Lens {
                version,
                op,
                reason,
            }) => Err(Error::LensRefused {
                version: version.clone(),
                op: *op,
                reason: reason.clone(),
            }),
            Some(SchemaRefusal::Expression { kind, name, reason }) => {
                Err(Error::ExpressionRefused {
                    kind: kind.clone(),
                    name: name.clone(),
                    reason: reason.clone(),
                })
            }
            None => Ok(&self.entries),
        }
    }

    /// Whether a store derives anything for its items: whether any kind has a derived field, an event or an aggregate.
    pub(crate) fn derives(&self) -> bool {
        self.rules.values().any(|rules| !rules.is_empty())
            || self
                .kinds
                .values()
                .any(|schema| !schema.aggregates.is_empty())
    }

    /// The expressions of the kind called `kind` here, compiled.
    pub(crate) fn rules(&self, kind: &Kind) -> Option<&KindRules> {
        self.rules.get(kind)
    }

    /// The parts an item of the kind called `kind` gives to aggregates (ADR-008); none for most kinds.
    pub(crate) fn parts_of(&self, kind: &Kind) -> &[PartRule] {
        self.parts.get(kind).map_or(&[], Vec::as_slice)
    }

    /// The aggregate `name` of the kind called `kind`.
    pub(crate) fn aggregate(&self, kind: &Kind, name: &str) -> Option<&Aggregate> {
        self.kinds.get(kind)?.aggregates.get(name)
    }

    /// Resolves the declared kinds and lenses into the versions they make, and the kinds at the last. Run after a kind
    /// or a lens is added, so there is a first version.
    #[cfg(any(test, fuzzing))]
    fn resolve(&mut self) {
        self.entries.clear();
        self.refused = None;
        let first = VersionEntry {
            parent: None,
            kinds: Some(
                self.declared
                    .iter()
                    .map(|(name, schema)| (name.as_str().to_owned(), KindDecl::of(schema)))
                    .collect(),
            ),
            lens: None,
        };
        let mut id = first.id();
        let mut kinds = chain::first_kinds(first.kinds.as_ref().expect("just set"));
        self.entries.push((id.clone(), first));
        // Where an application sets its schema, as `schema update` is for the command: its expressions are checked here
        if let Some((kind, (name, reason))) = self
            .declared
            .iter()
            .find_map(|(kind, schema)| Some((kind, schema.check_expressions().err()?)))
        {
            self.refused = Some(SchemaRefusal::Expression {
                kind: kind.as_str().to_owned(),
                name,
                reason,
            });
        }
        if self.refused.is_none()
            && let Err((kind, name, reason)) = aggregate::check_all(&kinds.kinds)
        {
            self.refused = Some(SchemaRefusal::Expression { kind, name, reason });
        }
        for lens in &self.lenses {
            if self.refused.is_some() {
                break;
            }
            let entry = VersionEntry {
                parent: Some(id.clone()),
                kinds: None,
                lens: Some(lens.clone()),
            };
            let next_id = entry.id();
            match lens
                .check_expressions()
                .and_then(|()| lens.apply(&kinds, next_id.as_str()))
            {
                Ok(next) => {
                    if let Err((kind, name, reason)) = aggregate::check_all(&next.kinds) {
                        self.refused = Some(SchemaRefusal::Expression { kind, name, reason });
                        break;
                    }
                    kinds = next;
                }
                Err((op, reason)) => {
                    // At the last version that applied: the open refuses it all the same
                    self.refused = Some(SchemaRefusal::Lens {
                        version: next_id.to_string(),
                        op,
                        reason,
                    });
                    break;
                }
            }
            id = next_id;
            self.entries.push((id.clone(), entry));
        }
        self.dropped.clone_from(&kinds.dropped);
        self.set_kinds(Some(id), kinds.kinds);
    }

    /// Puts the schema at version `id`, with its kinds.
    pub(crate) fn set_kinds(&mut self, id: Option<VersionId>, kinds: BTreeMap<Kind, KindSchema>) {
        self.by_key = kinds
            .iter()
            .map(|(name, schema)| (schema.physical(name), name.clone()))
            .collect();
        self.rules = kinds
            .iter()
            .map(|(name, schema)| (name.clone(), KindRules::compile(schema)))
            .filter(|(_, rules)| !rules.is_empty() || rules.settles())
            .collect();
        self.parts = PartRule::compile_all(&kinds);
        self.kinds = kinds;
        self.version = id;
    }

    /// Adds what the database's chain says a dropped field reads as.
    pub(crate) fn add_dropped(&mut self, dropped: BTreeMap<(Kind, String), Scalar>) {
        self.dropped.extend(dropped);
    }

    /// The item `id` in `doc`, read at this version.
    pub(crate) fn read(&self, id: ItemId, doc: &loro::LoroDoc) -> Result<Item> {
        Ok(self.translate(Item::read(id, doc)?))
    }

    /// `item`, read by physical keys, at this version: its kind and fields by their names here, a field it lacks by
    /// its default, and what the schema doesn't know as the document holds it. An item of a kind this version
    /// doesn't have stays as it is.
    pub(crate) fn translate(&self, item: Item) -> Item {
        let Some(name) = self.by_key.get(item.kind()) else {
            return item;
        };
        let schema = &self.kinds[name];
        let physical = item.kind().clone();
        let raw = item.raw_fields();
        let mut fields = BTreeMap::new();
        let mut known = BTreeSet::new();
        for (field, spec) in &schema.fields {
            known.insert(spec.key.as_str());
            known.extend(spec.lineage.iter().map(|step| step.key.as_str()));
            let value = spec
                .read(raw)
                .or_else(|| spec.default.clone().map(Value::Scalar))
                .or_else(|| {
                    self.dropped
                        .get(&(physical.clone(), spec.key.clone()))
                        .cloned()
                        .map(Value::Scalar)
                });
            if let Some(value) = value {
                fields.insert(field.clone(), value);
            }
        }
        for (key, value) in raw {
            if !known.contains(key.as_str()) && !schema.fields.contains_key(key) {
                fields.insert(key.clone(), value.clone());
            }
        }
        item.viewed_as(name.clone(), fields)
    }

    /// The name at this version of the field an item of the physical kind `kind` holds under `key`: the field whose
    /// key it is, or one of whose former keys; `key` itself for a key this version doesn't know.
    pub(crate) fn field_of_key(&self, kind: &Kind, key: &str) -> String {
        let fields = self.by_key.get(kind).map(|name| &self.kinds[name].fields);
        let named = fields
            .into_iter()
            .flatten()
            .find(|(_, spec)| spec.key == key || spec.lineage.iter().any(|step| step.key == key));
        named.map_or_else(|| key.to_owned(), |(name, _)| name.clone())
    }

    /// The name items of the kind called `name` here record.
    pub(crate) fn physical_kind(&self, name: &Kind) -> Kind {
        self.kinds
            .get(name)
            .map_or_else(|| name.clone(), |schema| schema.physical(name))
    }

    /// What the index's contents depend on: the version the items are read at, the indexed, searched and derived
    /// fields of every kind, and the expression engine. The index is rebuilt when a store is opened with a schema whose
    /// signature differs from the one it was built with.
    pub(crate) fn index_signature(&self) -> String {
        use std::fmt::Write as _;
        let mut signature = match &self.version {
            Some(version) => format!("version {version}\n"),
            None => String::new(),
        };
        for (kind, schema) in &self.kinds {
            // Lengths first, so no name can run into the next
            let _ = write!(signature, "{}:{kind}", kind.as_str().len());
            // An entries' key isn't here: it's part of the version
            let marked = (schema.indexed.iter().map(|f| ("i", f.as_str())))
                .chain(schema.searched.keys().map(|f| ("s", f.as_str())))
                .chain(schema.expressions.keys().map(|f| ("d", f.as_str())))
                .chain(schema.aggregates.keys().map(|a| ("a", a.as_str())));
            for (mark, field) in marked {
                let _ = write!(signature, ";{mark}{}:{field}", field.len());
            }
            for keys in &schema.indexes {
                let _ = write!(signature, ";b{}", keys.len());
                for key in keys {
                    let key = key.to_string();
                    let _ = write!(signature, ",{}:{key}", key.len());
                }
            }
            signature.push('\n');
        }
        if self.derives() {
            let _ = write!(signature, "\nexpressions {}", expression::ENGINE);
        }
        signature
    }
}

/// Why a schema given in code is refused, kept until a store opens with it.
#[derive(Debug, Clone)]
#[cfg_attr(
    not(any(test, fuzzing)),
    expect(
        dead_code,
        reason = "only a schema given in code, for the engine's tests and the fuzzer, is refused here"
    )
)]
enum SchemaRefusal {
    Lens {
        version: String,
        op: usize,
        reason: String,
    },
    Expression {
        kind: String,
        name: String,
        reason: String,
    },
}

#[cfg(test)]
mod tests;
