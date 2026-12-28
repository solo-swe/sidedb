//! An item (design §2.1) and the Loro document that holds it.
//!
//! The document's layout, which every replica and every later version reads:
//! - the root map `item`: `id` and `kind`, written once at creation, and `deleted`, the tombstone; `created`, who
//!   created it and when, written once, and `updated`, who wrote its latest change and when, by every write
//!   ([`crate::author`]);
//! - the root map `fields`: every scalar field;
//! - a root container per text, list and counter field, named `text:<field>`, `list:<field>`, `counter:<field>`. Root
//!   containers, not containers inside `fields`: two replicas creating the same child container concurrently would
//!   keep only one of them, and a root container is the same container on every replica;
//! - the root map `links`: link ID → `{rel, target, attrs}`, kept whole, so two replicas adding links keep both;
//! - the root map `schema` (ADR-004): `version`, the schema version its last write was made under.
//!
//! Fields are held under their physical keys (ADR-004): [`Item::read`] reads them so, and the store reads an item at
//! its schema's version, by name ([`Schema::read`](crate::Schema)).

use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;

use loro::{LoroDoc, LoroValue};
use uuid::Uuid;

use crate::author::{CREATED, Stamp, UPDATED};
use crate::{Author, Error, ItemVersion, Kind, Result, Scalar, Value, VersionId};

pub(crate) const ITEM: &str = "item";
pub(crate) const FIELDS: &str = "fields";
pub(crate) const LINKS: &str = "links";
pub(crate) const SCHEMA: &str = "schema";
pub(crate) const TEXT_PREFIX: &str = "text:";
pub(crate) const LIST_PREFIX: &str = "list:";
pub(crate) const COUNTER_PREFIX: &str = "counter:";

/// A UUID v7: unique without coordination, and ordered by creation time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ItemId(Uuid);

impl ItemId {
    /// The database's own record (design §3.6): the nil UUID, which no item has.
    pub(crate) const DATABASE: Self = Self(Uuid::nil());
}

/// A link's own ID, a UUID v7, so links two replicas add concurrently never collide.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LinkId(Uuid);

macro_rules! uuid_id {
    ($name:ident) => {
        impl $name {
            pub(crate) fn generate() -> Self {
                Self(Uuid::now_v7())
            }

            #[allow(dead_code, reason = "not every ID needs its bits")]
            pub(crate) fn as_u128(self) -> u128 {
                self.0.as_u128()
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                self.0.hyphenated().fmt(f)
            }
        }

        impl FromStr for $name {
            type Err = uuid::Error;

            fn from_str(s: &str) -> Result<Self, Self::Err> {
                Uuid::parse_str(s).map(Self)
            }
        }

        /// As its text, hyphenated.
        impl serde::Serialize for $name {
            fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serializer.collect_str(self)
            }
        }
    };
}

/// A replica's own ID, a UUID v7: drawn when its store's file is created and kept in it, unlike its Loro peer, which
/// is drawn each time the store opens. Transports record replicas by it (design §4.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ReplicaId(Uuid);

uuid_id!(ItemId);
uuid_id!(LinkId);
uuid_id!(ReplicaId);

/// A typed edge from one item to another.
#[derive(Debug, Clone, PartialEq)]
pub struct Link {
    pub rel: String,
    pub target: ItemId,
    pub attrs: BTreeMap<String, Scalar>,
}

/// An item as read from its document, at the store's schema version: a copy, which later writes don't change.
///
/// Every field the document holds is here, by its name at that version; one the version doesn't know (a newer
/// version's), by the key the document holds it under: sidedb carries it through untouched.
#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    id: ItemId,
    kind: Kind,
    deleted: bool,
    fields: BTreeMap<String, Value>,
    links: BTreeMap<LinkId, Link>,
    read_at: ItemVersion,
    version: Option<VersionId>,
    created: Option<Stamp>,
    updated: Option<Stamp>,
    /// What the schema's expressions derive for it, from the index (ADR-005): never in its document.
    derived: BTreeMap<String, Scalar>,
}

impl Item {
    /// Its derived fields (ADR-005), as the schema's expressions last gave them, by name: a field an expression gave no
    /// value for is left out. Read from the database's index, so they are what every read of the item sees.
    pub fn derived_fields(&self) -> impl Iterator<Item = (&str, &Scalar)> {
        self.derived
            .iter()
            .map(|(name, value)| (name.as_str(), value))
    }

    #[must_use]
    pub fn derived_field(&self, name: &str) -> Option<&Scalar> {
        self.derived.get(name)
    }

    /// The item with `derived` as its derived fields.
    pub(crate) fn with_derived(mut self, derived: BTreeMap<String, Scalar>) -> Self {
        self.derived = derived;
        self
    }

    /// Who wrote the change that created it, as its writer claimed (SDB-39); `None` when the writer recorded no
    /// author, or wrote before sidedb recorded one.
    #[must_use]
    pub fn created_by(&self) -> Option<&Author> {
        self.created.as_ref().and_then(|s| s.author.as_ref())
    }

    /// When it was created, in milliseconds since the Unix epoch (UTC), by its writer's clock; `None` for an item
    /// written before sidedb recorded it.
    #[must_use]
    pub fn created_at(&self) -> Option<i64> {
        self.created.as_ref().map(|s| s.at)
    }

    /// Who wrote its latest change, as [`Item::created_by`]. Of two replicas' concurrent changes, the one the merge
    /// keeps, the same on every replica.
    #[must_use]
    pub fn last_updated_by(&self) -> Option<&Author> {
        self.updated.as_ref().and_then(|s| s.author.as_ref())
    }

    /// When its latest change was written, as [`Item::created_at`].
    #[must_use]
    pub fn last_updated_at(&self) -> Option<i64> {
        self.updated.as_ref().map(|s| s.at)
    }

    /// Which state of the item this is, for [`Items::update`](crate::Items::update) to write from (ADR-016): every write
    /// and every merge gives it another.
    #[must_use]
    pub fn version(&self) -> &ItemVersion {
        &self.read_at
    }

    /// The schema version its last write was made under (ADR-004); `None` for an item that records none.
    #[must_use]
    pub fn schema_version(&self) -> Option<&VersionId> {
        self.version.as_ref()
    }

    /// Its fields by physical key, as the document holds them, before it's read at a version.
    pub(crate) fn raw_fields(&self) -> &BTreeMap<String, Value> {
        &self.fields
    }

    /// The item without who wrote it and when, nor its version: what tests compare when a later write sets an item back.
    #[cfg(test)]
    pub(crate) fn without_stamps(mut self) -> Self {
        self.created = None;
        self.updated = None;
        self.read_at = ItemVersion::of(&LoroDoc::new());
        self
    }

    /// The item read at a version: its kind's name and its fields there.
    pub(crate) fn viewed_as(mut self, kind: Kind, fields: BTreeMap<String, Value>) -> Self {
        self.kind = kind;
        self.fields = fields;
        self
    }

    #[must_use]
    pub fn id(&self) -> ItemId {
        self.id
    }

    #[must_use]
    pub fn kind(&self) -> &Kind {
        &self.kind
    }

    /// Whether the item carries the tombstone: deleting an item is a change like any other, so it merges.
    #[must_use]
    pub fn is_deleted(&self) -> bool {
        self.deleted
    }

    #[must_use]
    pub fn field(&self, name: &str) -> Option<&Value> {
        self.fields.get(name)
    }

    pub fn fields(&self) -> impl Iterator<Item = (&str, &Value)> {
        self.fields
            .iter()
            .map(|(name, value)| (name.as_str(), value))
    }

    pub fn links(&self) -> impl Iterator<Item = (LinkId, &Link)> {
        self.links.iter().map(|(id, link)| (*id, link))
    }

    /// Reads every root container of `doc`; `id` names the item in the error when the document isn't one.
    pub(crate) fn read(id: ItemId, doc: &LoroDoc) -> Result<Self> {
        let malformed = || Error::MalformedDocument(id);
        let LoroValue::Map(roots) = doc.get_deep_value() else {
            return Err(malformed());
        };
        let meta = roots.get(ITEM).and_then(as_map).ok_or_else(malformed)?;
        let stored_id = meta
            .get("id")
            .and_then(as_str)
            .and_then(|s| s.parse::<ItemId>().ok());
        if stored_id != Some(id) {
            return Err(malformed());
        }
        let kind = Kind::new(meta.get("kind").and_then(as_str).ok_or_else(malformed)?);
        let deleted = matches!(meta.get("deleted"), Some(LoroValue::Bool(true)));
        let created = meta.get(CREATED).and_then(Stamp::of_value);
        let updated = meta.get(UPDATED).and_then(Stamp::of_value);
        // A version that doesn't read is no version: the item reads as any other, by its keys
        let version = roots
            .get(SCHEMA)
            .and_then(as_map)
            .and_then(|schema| schema.get(VERSION))
            .and_then(as_str)
            .and_then(|version| version.parse().ok());

        let mut fields = BTreeMap::new();
        for (name, value) in roots.iter() {
            if let Some(field) = name.strip_prefix(TEXT_PREFIX) {
                if let Some(text) = as_str(value) {
                    fields.insert(field.to_owned(), Value::Text(text.to_owned()));
                }
            } else if let Some(field) = name.strip_prefix(LIST_PREFIX) {
                if let Some(Scalar::List(items)) = Scalar::from_loro(value) {
                    fields.insert(field.to_owned(), Value::List(items));
                }
            } else if let Some(field) = name.strip_prefix(COUNTER_PREFIX)
                && let LoroValue::Double(n) = value
            {
                fields.insert(field.to_owned(), Value::Counter(*n));
            }
        }
        if let Some(scalars) = roots.get(FIELDS).and_then(as_map) {
            for (name, value) in scalars.iter() {
                if let Some(scalar) = Scalar::from_loro(value) {
                    fields.insert(name.clone(), Value::Scalar(scalar));
                }
            }
        }

        let mut links = BTreeMap::new();
        if let Some(stored) = roots.get(LINKS).and_then(as_map) {
            for (link_id, value) in stored.iter() {
                if let (Ok(link_id), Some(link)) = (link_id.parse(), read_link(value)) {
                    links.insert(link_id, link);
                }
            }
        }
        Ok(Self {
            id,
            kind,
            deleted,
            fields,
            links,
            read_at: ItemVersion::of(doc),
            version,
            created,
            updated,
            derived: BTreeMap::new(),
        })
    }
}

/// The `schema` map's key for the version a write was made under.
pub(crate) const VERSION: &str = "version";

pub(crate) fn link_value(link: &Link) -> LoroValue {
    let attrs = Scalar::Map(link.attrs.clone());
    Scalar::Map(BTreeMap::from([
        ("rel".to_owned(), Scalar::String(link.rel.clone())),
        ("target".to_owned(), Scalar::String(link.target.to_string())),
        ("attrs".to_owned(), attrs),
    ]))
    .into_loro()
}

fn read_link(value: &LoroValue) -> Option<Link> {
    let Scalar::Map(mut entries) = Scalar::from_loro(value)? else {
        return None;
    };
    let Scalar::String(rel) = entries.remove("rel")? else {
        return None;
    };
    let Scalar::String(target) = entries.remove("target")? else {
        return None;
    };
    let attrs = match entries.remove("attrs") {
        Some(Scalar::Map(attrs)) => attrs,
        _ => BTreeMap::new(),
    };
    Some(Link {
        rel,
        target: target.parse().ok()?,
        attrs,
    })
}

fn as_map(value: &LoroValue) -> Option<&loro::LoroMapValue> {
    match value {
        LoroValue::Map(map) => Some(map),
        _ => None,
    }
}

fn as_str(value: &LoroValue) -> Option<&str> {
    match value {
        LoroValue::String(s) => Some(s.as_str()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_round_trip_through_their_text() {
        let id = ItemId::generate();
        assert_eq!(id.to_string().parse::<ItemId>().unwrap(), id);
        let link = LinkId::generate();
        assert_eq!(link.to_string().parse::<LinkId>().unwrap(), link);
    }

    #[test]
    fn ids_are_ordered_by_creation() {
        let first = ItemId::generate();
        let second = ItemId::generate();
        assert!(first < second);
    }

    #[test]
    fn a_malformed_id_is_refused() {
        for text in ["", "not-a-uuid", "0190f0e0-0000-7000-8000"] {
            assert!(text.parse::<ItemId>().is_err(), "{text:?}");
        }
    }

    #[test]
    fn a_document_without_the_item_map_is_malformed() {
        let doc = LoroDoc::new();
        doc.get_map(FIELDS).insert("title", "x").unwrap();
        let id = ItemId::generate();
        assert!(matches!(Item::read(id, &doc), Err(Error::MalformedDocument(e)) if e == id));
    }

    #[test]
    fn a_document_of_another_item_is_malformed() {
        let doc = LoroDoc::new();
        let meta = doc.get_map(ITEM);
        meta.insert("id", ItemId::generate().to_string()).unwrap();
        meta.insert("kind", "task").unwrap();
        assert!(matches!(
            Item::read(ItemId::generate(), &doc),
            Err(Error::MalformedDocument(_))
        ));
    }

    #[test]
    fn a_link_that_doesnt_read_is_left_out() {
        let target = ItemId::generate().to_string();
        let link = |entries: Vec<(&str, Scalar)>| -> LoroValue {
            Scalar::Map(
                entries
                    .into_iter()
                    .map(|(k, v)| (k.to_owned(), v))
                    .collect(),
            )
            .into_loro()
        };
        let cases: [(&str, LoroValue); 7] = [
            ("not a map", Scalar::String("depends_on".into()).into_loro()),
            ("no rel", link(vec![("target", target.as_str().into())])),
            (
                "a rel that isn't text",
                link(vec![
                    ("rel", Scalar::Int(1)),
                    ("target", target.as_str().into()),
                ]),
            ),
            ("no target", link(vec![("rel", "depends_on".into())])),
            (
                "a target that isn't text",
                link(vec![
                    ("rel", "depends_on".into()),
                    ("target", Scalar::Int(7)),
                ]),
            ),
            (
                "a target that isn't an ID",
                link(vec![
                    ("rel", "depends_on".into()),
                    ("target", "nope".into()),
                ]),
            ),
            (
                "not a scalar",
                LoroValue::Container(loro::ContainerID::new_root("x", loro::ContainerType::Map)),
            ),
        ];
        for (case, value) in cases {
            assert_eq!(read_link(&value), None, "{case}");
        }
        // Attributes that aren't a map are read as none
        let read = read_link(&link(vec![
            ("rel", "depends_on".into()),
            ("target", target.as_str().into()),
            ("attrs", Scalar::Int(3)),
        ]))
        .unwrap();
        assert_eq!(read.attrs, BTreeMap::new());
    }

    #[test]
    fn an_item_map_of_the_wrong_shape_is_malformed() {
        let id = ItemId::generate();
        // The item's root holds a list, not a map
        let doc = LoroDoc::new();
        doc.get_list(ITEM).push("x").unwrap();
        assert!(matches!(
            Item::read(id, &doc),
            Err(Error::MalformedDocument(_))
        ));
        // Its ID, or its kind, isn't text
        for (key, value) in [("id", LoroValue::I64(5)), ("kind", LoroValue::Bool(true))] {
            let doc = LoroDoc::new();
            let meta = doc.get_map(ITEM);
            meta.insert("id", id.to_string()).unwrap();
            meta.insert("kind", "task").unwrap();
            meta.insert(key, value).unwrap();
            assert!(
                matches!(Item::read(id, &doc), Err(Error::MalformedDocument(_))),
                "{key}"
            );
        }
    }

    #[test]
    fn an_items_version_is_the_one_its_schema_map_names_and_anything_else_is_none() {
        let id = ItemId::generate();
        let version = "0123456789abcdef0123456789abcdef";
        let doc_with = |schema: Option<LoroValue>| {
            let doc = LoroDoc::new();
            let meta = doc.get_map(ITEM);
            meta.insert("id", id.to_string()).unwrap();
            meta.insert("kind", "task").unwrap();
            match schema {
                Some(LoroValue::List(_)) => {
                    doc.get_list(SCHEMA).push(version).unwrap();
                }
                Some(value) => {
                    doc.get_map(SCHEMA).insert(VERSION, value).unwrap();
                }
                None => {}
            }
            doc
        };
        let cases: [(&str, Option<LoroValue>, Option<&str>); 6] = [
            ("none recorded", None, None),
            ("a version", Some(version.into()), Some(version)),
            ("not a version's name", Some("v2".into()), None),
            ("upper-case hex", Some(version.to_uppercase().into()), None),
            ("not text", Some(LoroValue::I64(2)), None),
            // Read as data from a remote: the item still reads, by its keys
            (
                "a list for the map",
                Some(LoroValue::List(vec![].into())),
                None,
            ),
        ];
        for (case, schema, want) in cases {
            let item = Item::read(id, &doc_with(schema)).unwrap();
            assert_eq!(item.schema_version().map(VersionId::as_str), want, "{case}");
        }
    }
}
