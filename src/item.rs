//! An item (design §2.1) and the Loro document that holds it.
//!
//! The document's layout, which every replica and every later version reads:
//! - the root map `item`: `id` and `kind`, written once at creation, and `deleted`, the tombstone;
//! - the root map `fields`: every scalar field;
//! - a root container per text, list and counter field, named `text:<field>`, `list:<field>`, `counter:<field>`. Root
//!   containers, not containers inside `fields`: two replicas creating the same child container concurrently would
//!   keep only one of them, and a root container is the same container on every replica;
//! - the root map `links`: link ID → `{rel, target, attrs}`, kept whole, so two replicas adding links keep both;
//! - the root map `schema` (design §2.6): one key per version of its kind the item was written or migrated at, its
//!   decimal number, with that version's floor (the oldest version that may still write it) as the value. Keys only
//!   accumulate, so a merge keeps the highest; an item without the map is at version 0.

use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;

use loro::{LoroDoc, LoroValue};
use uuid::Uuid;

use crate::{Error, Kind, Result, Scalar, Value};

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

/// A link's own ID, a UUID v7, so links two replicas add concurrently never collide; a UUID v8 for a link a migration
/// adds, the same on every replica (design §2.6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LinkId(Uuid);

impl LinkId {
    /// The ID of the link a migration step to version `step` adds from `item` to `target`: derived from those, so two
    /// replicas migrating the same item add one link. Two FNV-1a hashes of them make its 128 bits; no secret is at
    /// stake, only that different links get different IDs.
    pub(crate) fn of_migration(item: ItemId, rel: &str, target: ItemId, step: u32) -> Self {
        let named = format!("{item}\0{rel}\0{target}\0{step}");
        let hash = |seed: &[u8]| {
            seed.iter()
                .chain(named.as_bytes())
                .fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
                    (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3)
                })
        };
        let mut bytes = [0; 16];
        bytes[..8].copy_from_slice(&hash(b"").to_be_bytes());
        bytes[8..].copy_from_slice(&hash(b"sidedb link\0").to_be_bytes());
        Self(uuid::Builder::from_custom_bytes(bytes).into_uuid())
    }
}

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

/// An item as read from its document: a copy, which later writes don't change.
///
/// Every field the document holds is here, also those the application's schema doesn't know (written by a newer
/// version of it): sidedb carries them through untouched.
#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    id: ItemId,
    kind: Kind,
    deleted: bool,
    fields: BTreeMap<String, Value>,
    links: BTreeMap<LinkId, Link>,
    version: u32,
    floor: u32,
}

impl Item {
    /// The version of its kind it was last written or migrated at (design §2.6); 0 for an item that records none.
    #[must_use]
    pub fn schema_version(&self) -> u32 {
        self.version
    }

    /// The oldest version of its kind that may write it: its version's floor, as the application that wrote that
    /// version declared it ([`KindSchema::writable_from`](crate::KindSchema::writable_from)).
    #[must_use]
    pub fn writable_from(&self) -> u32 {
        self.floor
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
        let (version, floor) = match roots.get(SCHEMA) {
            None => (0, 0),
            Some(value) => read_versions(value).ok_or_else(malformed)?,
        };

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
            version,
            floor,
        })
    }
}

/// The item's version and its floor from its `schema` map: the highest key, and that key's value. `None` when the map
/// isn't one, or holds a key that isn't a version written as sidedb writes it (decimal, no sign, no leading zero) or a
/// value that isn't a version at most its key: data from a remote, checked before it's trusted (design §5).
fn read_versions(value: &LoroValue) -> Option<(u32, u32)> {
    let mut highest = (0, 0);
    for (key, floor) in as_map(value)?.iter() {
        let version: u32 = key.parse().ok()?;
        if version.to_string() != *key {
            return None;
        }
        let LoroValue::I64(floor) = floor else {
            return None;
        };
        let floor = u32::try_from(*floor).ok().filter(|f| *f <= version)?;
        if version >= highest.0 {
            highest = (version, floor);
        }
    }
    Some(highest)
}

/// The `schema` map's entry for `version` with its `floor`, as [`read_versions`] reads it back.
pub(crate) fn version_entry(version: u32, floor: u32) -> (String, LoroValue) {
    (version.to_string(), LoroValue::I64(i64::from(floor)))
}

pub(crate) fn link_value(link: &Link) -> LoroValue {
    let attrs = Scalar::Map(link.attrs.clone());
    Scalar::Map(BTreeMap::from([
        ("rel".to_owned(), Scalar::String(link.rel.clone())),
        ("target".to_owned(), Scalar::String(link.target.to_string())),
        ("attrs".to_owned(), attrs),
    ]))
    .into()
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
    fn a_migrations_link_id_is_the_same_for_the_same_link_and_differs_otherwise() {
        let (item, target, other) = (ItemId::generate(), ItemId::generate(), ItemId::generate());
        let id = LinkId::of_migration(item, "owner", target, 2);
        assert_eq!(LinkId::of_migration(item, "owner", target, 2), id);
        let others = [
            LinkId::of_migration(target, "owner", item, 2),
            LinkId::of_migration(item, "owners", target, 2),
            LinkId::of_migration(item, "owner", other, 2),
            LinkId::of_migration(item, "owner", target, 3),
        ];
        let mut all: std::collections::BTreeSet<LinkId> = others.into_iter().collect();
        all.insert(id);
        assert_eq!(all.len(), 5);
        // Its text parses back, as any link's ID does
        assert_eq!(id.to_string().parse::<LinkId>().unwrap(), id);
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
            .into()
        };
        let cases: [(&str, LoroValue); 7] = [
            ("not a map", Scalar::String("depends_on".into()).into()),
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

    /// A task's document whose `schema` map holds `entries`
    /// A `schema` map's entries, as a test writes them
    type Entries<'a> = &'a [(&'a str, LoroValue)];

    fn versioned(id: ItemId, entries: Entries) -> LoroDoc {
        let doc = LoroDoc::new();
        let meta = doc.get_map(ITEM);
        meta.insert("id", id.to_string()).unwrap();
        meta.insert("kind", "task").unwrap();
        let schema = doc.get_map(SCHEMA);
        for (key, value) in entries {
            schema.insert(key, value.clone()).unwrap();
        }
        doc
    }

    #[test]
    fn an_items_version_is_its_highest_key_and_its_floor_that_keys_value() {
        let id = ItemId::generate();
        let cases: [(Entries, (u32, u32)); 6] = [
            (&[], (0, 0)),
            (&[("0", LoroValue::I64(0))], (0, 0)),
            (&[("1", LoroValue::I64(1))], (1, 1)),
            (&[("3", LoroValue::I64(1))], (3, 1)),
            // Keys accumulate as an item is migrated: the highest decides, compared as numbers, not as text
            (
                &[
                    ("1", LoroValue::I64(1)),
                    ("10", LoroValue::I64(4)),
                    ("9", LoroValue::I64(9)),
                ],
                (10, 4),
            ),
            (&[("4294967295", LoroValue::I64(0))], (u32::MAX, 0)),
        ];
        for (entries, want) in cases {
            let item = Item::read(id, &versioned(id, entries)).unwrap();
            assert_eq!(
                (item.schema_version(), item.writable_from()),
                want,
                "{entries:?}"
            );
        }
    }

    #[test]
    fn a_schema_map_that_isnt_as_sidedb_writes_it_is_malformed() {
        let id = ItemId::generate();
        let cases: [(&str, Entries); 12] = [
            ("a key that isn't a number", &[("two", LoroValue::I64(1))]),
            ("an empty key", &[("", LoroValue::I64(0))]),
            ("a negative key", &[("-1", LoroValue::I64(0))]),
            ("a signed key", &[("+2", LoroValue::I64(1))]),
            ("a leading zero", &[("02", LoroValue::I64(1))]),
            ("a key past u32", &[("4294967296", LoroValue::I64(1))]),
            (
                "a value that isn't a number",
                &[("2", LoroValue::Bool(true))],
            ),
            ("a value as text", &[("2", LoroValue::String("1".into()))]),
            ("a float value", &[("2", LoroValue::Double(1.0))]),
            ("a negative value", &[("2", LoroValue::I64(-1))]),
            ("a value above its key", &[("2", LoroValue::I64(3))]),
            (
                "one bad key among good ones",
                &[("1", LoroValue::I64(1)), ("x", LoroValue::I64(1))],
            ),
        ];
        let read: Vec<&str> = cases
            .into_iter()
            // Reading fails only as `MalformedDocument`: the other tests above say so
            .filter(|(_, entries)| Item::read(id, &versioned(id, entries)).is_ok())
            .map(|(case, _)| case)
            .collect();
        assert_eq!(read, Vec::<&str>::new(), "read as an item");
        // The root holds a list named `schema`, not a map
        let doc = LoroDoc::new();
        let meta = doc.get_map(ITEM);
        meta.insert("id", id.to_string()).unwrap();
        meta.insert("kind", "task").unwrap();
        doc.get_list(SCHEMA).push(1).unwrap();
        assert!(matches!(
            Item::read(id, &doc),
            Err(Error::MalformedDocument(_))
        ));
    }

    #[test]
    fn a_version_entry_reads_back() {
        let id = ItemId::generate();
        let (key, value) = version_entry(7, 2);
        let item = Item::read(id, &versioned(id, &[(&key, value)])).unwrap();
        assert_eq!((item.schema_version(), item.writable_from()), (7, 2));
    }
}
