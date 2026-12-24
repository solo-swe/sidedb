//! What the fuzz targets share (design §5, S9): a transport held in memory that hands the store whatever the fuzzer
//! made, a schema that indexes, searches and links, and the encoding fixtures as items a replica already holds.
//!
//! A target fails on a panic, a crash, an allocation past libFuzzer's limit, or a sync that fails: the transport here
//! never fails, so every bad document must be refused and reported, never stop the sync (§3.3).

use std::collections::HashMap;

use loro::{LoroDoc, LoroValue};
use sidedb::fuzzing::{RemoteItem, Schema, Store, SyncLimits, Transport, Version};
use sidedb::{ClashQuery, FieldType, ItemId, KindSchema, Lens, Mapping, Query, Scalar, TransportError};

/// The fixtures written by the pinned Loro (S8): real documents a store already holds before the fuzzed ones arrive,
/// so an import merges into history and not only into an empty store.
pub const FIXTURES: [&[u8]; 5] = [
    include_bytes!("../../tests/fixtures/loro-1.21.1/every-field.loro"),
    include_bytes!("../../tests/fixtures/loro-1.21.1/concurrent.loro"),
    include_bytes!("../../tests/fixtures/loro-1.21.1/deleted.loro"),
    include_bytes!("../../tests/fixtures/loro-1.21.1/shallow.loro"),
    // An item that records an integer schema version, as sidedb wrote before ADR-004: it reads as recording none
    include_bytes!("../../tests/fixtures/loro-1.21.1/versioned.loro"),
];

/// The fixtures' kinds, then a second version (ADR-004) whose lens renames, converts and adds fields: every fuzzed
/// item is read through it, along each converted field's keys.
pub fn schema() -> Schema {
    let table = |pairs: &[(&str, &str)]| {
        Mapping::Table(
            pairs
                .iter()
                .map(|(from, to)| (Scalar::from(*from), Scalar::from(*to)))
                .collect(),
        )
    };
    Schema::new()
        .kind(
            "task",
            KindSchema::new()
                .field("title", FieldType::Scalar)
                .field("estimate", FieldType::Scalar)
                .field("done", FieldType::Scalar)
                .field("tags", FieldType::Scalar)
                .field("meta", FieldType::Scalar)
                .field("status", FieldType::Scalar)
                .field("description", FieldType::Text)
                .field("notes", FieldType::List)
                .field("votes", FieldType::Counter)
                .link("depends_on", ["task"])
                .index("status")
                .index("estimate")
                .search("description"),
        )
        .lens(
            Lens::new()
                .rename_field("task", "title", "name")
                .convert_field(
                    "task",
                    "status",
                    FieldType::Scalar,
                    table(&[("todo", "open")]),
                    table(&[("open", "todo")]),
                )
                .convert_field("task", "tags", FieldType::List, Mapping::Wrap, Mapping::Head)
                .add_field("task", "priority", FieldType::Scalar, Some(Scalar::Int(4)))
                .index("task", "priority"),
        )
}

/// One document a transport lists: under an ID and a version it chose, neither of which need be true.
pub struct ListedDocument {
    pub id: ItemId,
    pub version: Version,
    pub document: Vec<u8>,
}

/// Lists and serves what it's given; takes every push.
#[derive(Default)]
pub struct MemoryTransport {
    listed: Vec<RemoteItem>,
    documents: HashMap<ItemId, Vec<u8>>,
}

impl MemoryTransport {
    #[must_use]
    pub fn new(documents: Vec<ListedDocument>) -> Self {
        let mut transport = Self::default();
        for listed in documents {
            transport.listed.push(RemoteItem {
                id: listed.id,
                version: listed.version,
            });
            transport.documents.insert(listed.id, listed.document);
        }
        transport
    }

    /// What it holds for `id`, served or pushed.
    #[must_use]
    pub fn document(&self, id: ItemId) -> Option<&[u8]> {
        self.documents.get(&id).map(Vec::as_slice)
    }
}

impl Transport for MemoryTransport {
    fn list(&mut self) -> Result<Vec<RemoteItem>, TransportError> {
        Ok(self.listed.clone())
    }

    fn fetch(&mut self, id: ItemId) -> Result<Vec<u8>, TransportError> {
        Ok(self.documents.get(&id).cloned().unwrap_or_default())
    }

    fn store(
        &mut self,
        id: ItemId,
        document: &[u8],
        _version: &Version,
        _expected: Option<&Version>,
    ) -> Result<(), TransportError> {
        self.documents.insert(id, document.to_vec());
        Ok(())
    }
}

/// The ID a document says it's of, read as a transport could: `None` when it says none.
#[must_use]
pub fn claimed_id(document: &[u8]) -> Option<ItemId> {
    let doc = LoroDoc::new();
    doc.import(document).ok()?;
    let LoroValue::Map(roots) = doc.get_deep_value() else {
        return None;
    };
    let LoroValue::Map(item) = roots.get("item")? else {
        return None;
    };
    let LoroValue::String(id) = item.get("id")? else {
        return None;
    };
    id.parse().ok()
}

/// The version a document's header names, as the git transport lists it; one change by peer 1 when the header doesn't
/// read, so the store still fetches it.
#[must_use]
pub fn header_version(document: &[u8]) -> Version {
    let encoded = LoroDoc::decode_import_blob_meta(document, true).map_or_else(
        |_| {
            let doc = LoroDoc::new();
            let _ = doc.set_peer_id(1);
            let _ = doc.get_map("m").insert("k", 1);
            doc.commit();
            doc.oplog_vv().encode()
        },
        |meta| meta.partial_end_vv.encode(),
    );
    Version::from_bytes(&encoded).expect("a version Loro encoded decodes")
}

/// A store that holds the fixtures, synced from a transport that lists them truthfully.
#[must_use]
pub fn store_with_fixtures(count: usize) -> Store {
    let mut store = Store::in_memory(schema()).expect("an in-memory store");
    let documents = FIXTURES
        .iter()
        .take(count)
        .filter_map(|bytes| {
            Some(ListedDocument {
                id: claimed_id(bytes)?,
                version: header_version(bytes),
                document: bytes.to_vec(),
            })
        })
        .collect();
    store
        .sync(&mut MemoryTransport::new(documents))
        .expect("the fixtures sync");
    store
}

/// Syncs `store` from `transport`, then reads everything back: the sync must succeed whatever the transport served,
/// and every item it holds must read and be found.
///
/// # Panics
/// When the sync or a read fails: that's the finding.
pub fn sync_and_read(store: &mut Store, transport: &mut MemoryTransport, limits: SyncLimits) {
    let report = store
        .sync_with(transport, limits)
        .unwrap_or_else(|e| panic!("a sync from a transport that never fails failed: {e}"));
    for id in report.pulled.iter().chain(&report.pushed) {
        store
            .get(*id)
            .unwrap_or_else(|e| panic!("item {id} doesn't read: {e}"))
            .unwrap_or_else(|| panic!("item {id} was synced and is missing"));
    }
    for id in store
        .list(&Query::all().with_deleted())
        .expect("the index is queried")
        .entries
    {
        store.get(id).expect("an indexed item reads");
    }
    let clashes = store
        .clashes(&ClashQuery::new())
        .expect("the clashes are listed")
        .entries;
    for clash in clashes {
        assert!(clash.sides.len() > 1, "a clash has two sides or more");
    }
}
