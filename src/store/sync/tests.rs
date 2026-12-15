use std::collections::BTreeMap;

use loro::LoroDoc;

use crate::sync::RemoteItem;
use crate::{
    Change, Error, FieldType, ItemId, KindSchema, Refusal, RefusedItem, Scalar, Schema, Store,
    SyncLimits, Transport, TransportError, Value, Version,
};

/// A transport in memory, counting what it's asked for
#[derive(Default)]
struct MemoryTransport {
    items: BTreeMap<ItemId, (Vec<u8>, Version)>,
    fetches: usize,
    stores: usize,
    /// Items another replica "stores" between this one's list and store
    conflict_on: Option<ItemId>,
    failing: bool,
}

impl Transport for MemoryTransport {
    fn list(&mut self) -> Result<Vec<RemoteItem>, TransportError> {
        if self.failing {
            return Err(std::io::Error::other("offline").into());
        }
        Ok(self
            .items
            .iter()
            .map(|(id, (_, version))| RemoteItem {
                id: *id,
                version: version.clone(),
            })
            .collect())
    }

    fn fetch(&mut self, id: ItemId) -> Result<Vec<u8>, TransportError> {
        self.fetches += 1;
        Ok(self.items[&id].0.clone())
    }

    fn store(
        &mut self,
        id: ItemId,
        document: &[u8],
        version: &Version,
        expected: Option<&Version>,
    ) -> Result<(), TransportError> {
        if self.conflict_on == Some(id) || self.items.get(&id).map(|(_, v)| v) != expected {
            return Err(TransportError::Conflict);
        }
        self.stores += 1;
        self.items.insert(id, (document.to_vec(), version.clone()));
        Ok(())
    }
}

impl MemoryTransport {
    /// Puts raw bytes in the item's place, as a hostile or broken replica could, with a version that claims news
    fn plant(&mut self, id: ItemId, bytes: Vec<u8>) {
        let doc = LoroDoc::new();
        doc.set_peer_id(0x5ad).unwrap();
        doc.get_map("x").insert("y", 1).unwrap();
        doc.commit();
        self.items.insert(id, (bytes, Version(doc.oplog_vv())));
    }
}

fn schema() -> Schema {
    Schema::new().kind(
        "task",
        KindSchema::new()
            .field("title", FieldType::Scalar)
            .field("status", FieldType::Scalar)
            .field("priority", FieldType::Scalar)
            .field("description", FieldType::Text)
            .index("status"),
    )
}

fn store() -> Store {
    Store::in_memory(schema()).unwrap()
}

fn task(store: &mut Store, title: &str) -> ItemId {
    store
        .put(
            Change::create("task")
                .set("title", title)
                .set("status", "todo")
                .set_text("description", "The page signs people in."),
        )
        .unwrap()
}

fn scalar(store: &Store, id: ItemId, field: &str) -> Option<Scalar> {
    match store.get(id).unwrap()?.field(field) {
        Some(Value::Scalar(s)) => Some(s.clone()),
        _ => None,
    }
}

#[test]
fn a_sync_pushes_new_items_and_another_store_pulls_them() {
    let mut transport = MemoryTransport::default();
    let mut a = store();
    let id = task(&mut a, "Sign-in page");
    let report = a.sync(&mut transport).unwrap();
    assert_eq!(report.pushed, [id]);
    assert_eq!(report.pulled.len(), 0);

    let mut b = store();
    let report = b.sync(&mut transport).unwrap();
    assert_eq!(report.pulled, [id]);
    assert_eq!(report.pushed.len(), 0);
    assert_eq!(b.get(id).unwrap(), a.get(id).unwrap());
    // And the index has it
    assert_eq!(
        b.query(&crate::Query::kind("task").eq("status", "todo"))
            .unwrap(),
        [id]
    );
}

#[test]
fn a_sync_with_nothing_new_fetches_and_stores_nothing() {
    let mut transport = MemoryTransport::default();
    let mut a = store();
    task(&mut a, "T");
    a.sync(&mut transport).unwrap();
    let mut b = store();
    b.sync(&mut transport).unwrap();
    let (fetches, stores) = (transport.fetches, transport.stores);
    for store in [&mut a, &mut b] {
        let report = store.sync(&mut transport).unwrap();
        assert!(report.pulled.is_empty() && report.pushed.is_empty() && report.deferred.is_empty());
    }
    assert_eq!((transport.fetches, transport.stores), (fetches, stores));
}

#[test]
fn an_empty_store_and_an_empty_transport_sync_to_nothing() {
    let mut transport = MemoryTransport::default();
    let report = store().sync(&mut transport).unwrap();
    assert!(report.pulled.is_empty() && report.pushed.is_empty());
}

#[test]
fn concurrent_writes_found() {
    let mut transport = MemoryTransport::default();
    let mut a = store();
    let id = task(&mut a, "Sign-in page");
    a.sync(&mut transport).unwrap();
    let mut b = store();
    b.sync(&mut transport).unwrap();

    // Both set status; only a sets title, only b sets priority: one concurrent write, two clean ones
    a.put(
        Change::update(id)
            .set("status", "in_progress")
            .set("title", "The sign-in page"),
    )
    .unwrap();
    b.put(
        Change::update(id)
            .set("status", "done")
            .set("priority", "P1"),
    )
    .unwrap();
    b.sync(&mut transport).unwrap();
    let report = a.sync(&mut transport).unwrap();
    assert_eq!(
        report.concurrent_writes.len(),
        1,
        "{:?}",
        report.concurrent_writes
    );
    let write = &report.concurrent_writes[0];
    assert_eq!((write.item, write.field.as_str()), (id, "status"));
    assert_eq!(write.ours, Some("in_progress".into()));
    assert_eq!(write.theirs, Some("done".into()));
    assert!(write.kept == write.ours || write.kept == write.theirs);
    assert_eq!(write.kept, scalar(&a, id, "status"));

    // b takes a's merge: nothing concurrent left, and both agree
    let report = b.sync(&mut transport).unwrap();
    assert_eq!(report.concurrent_writes.len(), 0);
    assert_eq!(a.get(id).unwrap(), b.get(id).unwrap());
    assert_eq!(scalar(&a, id, "title"), Some("The sign-in page".into()));
    assert_eq!(scalar(&a, id, "priority"), Some("P1".into()));
}

#[test]
fn a_same_value_write_on_both_sides_is_not_concurrent() {
    let mut transport = MemoryTransport::default();
    let mut a = store();
    let id = task(&mut a, "T");
    a.sync(&mut transport).unwrap();
    let mut b = store();
    b.sync(&mut transport).unwrap();
    a.put(Change::update(id).set("status", "todo")).unwrap();
    b.put(Change::update(id).set("status", "todo")).unwrap();
    b.sync(&mut transport).unwrap();
    assert_eq!(a.sync(&mut transport).unwrap().concurrent_writes.len(), 0);
}

#[test]
fn an_unset_against_a_write_is_concurrent() {
    let mut transport = MemoryTransport::default();
    let mut a = store();
    let id = task(&mut a, "T");
    a.sync(&mut transport).unwrap();
    let mut b = store();
    b.sync(&mut transport).unwrap();
    a.put(Change::update(id).unset("status")).unwrap();
    b.put(Change::update(id).set("status", "done")).unwrap();
    b.sync(&mut transport).unwrap();
    let writes = a.sync(&mut transport).unwrap().concurrent_writes;
    assert_eq!(writes.len(), 1);
    assert_eq!(
        (writes[0].ours.clone(), writes[0].theirs.clone()),
        (None, Some("done".into()))
    );
}

#[test]
fn text_edited_on_both_sides_merges_without_a_concurrent_write() {
    let mut transport = MemoryTransport::default();
    let mut a = store();
    let id = task(&mut a, "T");
    a.sync(&mut transport).unwrap();
    let mut b = store();
    b.sync(&mut transport).unwrap();
    a.put(Change::update(id).insert_text("description", 0, "Design: "))
        .unwrap();
    b.put(Change::update(id).set_text("description", "The page signs people in. With a password."))
        .unwrap();
    b.sync(&mut transport).unwrap();
    let report = a.sync(&mut transport).unwrap();
    assert_eq!(report.concurrent_writes.len(), 0);
    b.sync(&mut transport).unwrap();
    let merged = Some(Value::Text(
        "Design: The page signs people in. With a password.".into(),
    ));
    assert_eq!(
        a.get(id).unwrap().unwrap().field("description"),
        merged.as_ref()
    );
    assert_eq!(a.get(id).unwrap(), b.get(id).unwrap());
}

/// The spike's bad blobs, in the place of an item `b` already has
fn bad_blobs(good: &[u8]) -> Vec<(&'static str, Vec<u8>)> {
    vec![
        ("one byte flipped in the middle", {
            let mut bad = good.to_vec();
            let middle = bad.len() / 2;
            bad[middle] ^= 0xff;
            bad
        }),
        ("cut in half", good[..good.len() / 2].to_vec()),
        (
            "garbage",
            vec![0x6c, 0x6f, 0x72, 0x6f, 1, 2, 3, 4, 5, 6, 7, 8],
        ),
        ("empty", vec![]),
    ]
}

#[test]
fn a_corrupt_blob_refused() {
    let mut transport = MemoryTransport::default();
    let mut a = store();
    let id = task(&mut a, "T");
    a.sync(&mut transport).unwrap();
    let mut b = store();
    b.sync(&mut transport).unwrap();
    let good = transport.items[&id].0.clone();
    b.put(Change::update(id).set("status", "done")).unwrap();
    let other = task(&mut b, "U");

    for (name, bad) in bad_blobs(&good) {
        let before = b.get(id).unwrap();
        transport.plant(id, bad);
        let report = b.sync(&mut transport).unwrap();
        assert_eq!(
            report.refused,
            [RefusedItem {
                item: id,
                reason: Refusal::Corrupt
            }],
            "{name}"
        );
        assert_eq!(b.get(id).unwrap(), before, "{name}: the item changed");
        // The item isn't pushed over the bad copy; the rest of the sync went on
        assert!(!report.pushed.contains(&id), "{name}");
        assert!(transport.items.contains_key(&other), "{name}");
    }
}

#[test]
fn a_blob_of_another_item_under_an_items_name_is_refused() {
    let mut transport = MemoryTransport::default();
    let mut a = store();
    let id = task(&mut a, "T");
    let other = task(&mut a, "U");
    a.sync(&mut transport).unwrap();
    let mut b = store();
    b.sync(&mut transport).unwrap();
    let before = b.get(id).unwrap();
    let others_document = transport.items[&other].0.clone();
    transport.plant(id, others_document);
    let report = b.sync(&mut transport).unwrap();
    assert_eq!(
        report.refused,
        [RefusedItem {
            item: id,
            reason: Refusal::WrongItem
        }]
    );
    assert_eq!(b.get(id).unwrap(), before);
}

#[test]
fn a_document_that_is_no_item_is_refused() {
    let mut transport = MemoryTransport::default();
    let doc = LoroDoc::new();
    doc.get_map("fields")
        .insert("title", "no item map")
        .unwrap();
    doc.commit();
    let id = ItemId::generate();
    transport.plant(id, doc.export(loro::ExportMode::snapshot()).unwrap());
    let mut b = store();
    let report = b.sync(&mut transport).unwrap();
    assert_eq!(
        report.refused,
        [RefusedItem {
            item: id,
            reason: Refusal::WrongItem
        }]
    );
    assert_eq!(b.get(id).unwrap(), None);
}

#[test]
fn a_document_past_the_size_limit_is_refused_and_one_at_it_taken() {
    let mut transport = MemoryTransport::default();
    let mut a = store();
    let id = task(&mut a, "T");
    a.sync(&mut transport).unwrap();
    let size = transport.items[&id].0.len();

    let limits = |document_bytes| SyncLimits {
        document_bytes,
        pull_bytes: usize::MAX,
        ..SyncLimits::default()
    };
    let mut b = store();
    let report = b.sync_with(&mut transport, limits(size - 1)).unwrap();
    assert_eq!(
        report.refused,
        [RefusedItem {
            item: id,
            reason: Refusal::TooLarge {
                bytes: size,
                limit: size - 1
            }
        }]
    );
    assert_eq!(b.get(id).unwrap(), None);
    let report = b.sync_with(&mut transport, limits(size)).unwrap();
    assert_eq!(report.pulled, [id]);
}

#[test]
fn items_past_the_pull_limit_wait_for_the_next_sync() {
    let mut transport = MemoryTransport::default();
    let mut a = store();
    let ids: Vec<_> = (0..3).map(|n| task(&mut a, &format!("T{n}"))).collect();
    a.sync(&mut transport).unwrap();
    let one = transport.items[&ids[0]].0.len();
    let limits = SyncLimits {
        document_bytes: usize::MAX,
        pull_bytes: one + one / 2,
        ..SyncLimits::default()
    };

    let mut b = store();
    let report = b.sync_with(&mut transport, limits).unwrap();
    assert_eq!(report.pulled.len(), 1);
    assert_eq!(report.deferred.len(), 2);
    let report = b.sync_with(&mut transport, limits).unwrap();
    assert_eq!(report.pulled.len(), 1);
    let report = b.sync_with(&mut transport, limits).unwrap();
    assert_eq!(report.pulled.len(), 1);
    assert!(ids.iter().all(|id| b.get(*id).unwrap().is_some()));
}

#[test]
fn a_store_another_replica_beat_waits_for_the_next_sync() {
    let mut transport = MemoryTransport::default();
    let mut a = store();
    let id = task(&mut a, "T");
    transport.conflict_on = Some(id);
    let report = a.sync(&mut transport).unwrap();
    assert_eq!(report.deferred, [id]);
    assert_eq!(report.pushed.len(), 0);
    transport.conflict_on = None;
    assert_eq!(a.sync(&mut transport).unwrap().pushed, [id]);
}

#[test]
fn a_transport_that_fails_fails_the_sync() {
    let mut transport = MemoryTransport {
        failing: true,
        ..MemoryTransport::default()
    };
    assert!(matches!(
        store().sync(&mut transport),
        Err(Error::Transport(_))
    ));
}

#[test]
fn a_deletion_on_one_side_and_an_edit_on_the_other_both_survive_a_sync() {
    let mut transport = MemoryTransport::default();
    let mut a = store();
    let id = task(&mut a, "T");
    a.sync(&mut transport).unwrap();
    let mut b = store();
    b.sync(&mut transport).unwrap();
    a.put(Change::update(id).delete()).unwrap();
    b.put(Change::update(id).set("title", "Renamed")).unwrap();
    a.sync(&mut transport).unwrap();
    b.sync(&mut transport).unwrap();
    a.sync(&mut transport).unwrap();
    let item = a.get(id).unwrap().unwrap();
    assert!(item.is_deleted());
    assert_eq!(scalar(&a, id, "title"), Some("Renamed".into()));
    assert_eq!(Some(item), b.get(id).unwrap());
    // The index follows the merge: a deleted item leaves lists on both sides
    assert_eq!(b.query(&crate::Query::kind("task")).unwrap(), []);
}

/// The item's document as `store` holds it, trimmed at its current version: as a trimming replica would push it
fn trimmed_at_its_version(store: &Store, id: ItemId) -> Vec<u8> {
    let doc = LoroDoc::new();
    doc.import(&store.snapshot(id)).unwrap();
    doc.export(loro::ExportMode::shallow_snapshot(&doc.oplog_frontiers()))
        .unwrap()
}

fn is_shallow(bytes: &[u8]) -> bool {
    let doc = LoroDoc::new();
    doc.import(bytes).unwrap();
    doc.is_shallow()
}

/// An item with a history of `edits` writes, and a replica holding it
fn item_with_history(edits: usize) -> (Store, Store, ItemId) {
    let mut a = store();
    let id = task(&mut a, "T");
    for n in 0..edits {
        a.put(Change::update(id).set("title", format!("edit {n}")))
            .unwrap();
    }
    let mut b = store();
    b.merge(id, &a.snapshot(id)).unwrap().unwrap();
    (a, b, id)
}

#[test]
fn a_trimmed_document_with_nothing_to_add_to_replaces_ours() {
    let (mut a, mut b, id) = item_with_history(100);
    a.put(Change::update(id).set("status", "done")).unwrap();
    b.merge(id, &trimmed_at_its_version(&a, id))
        .unwrap()
        .unwrap();
    assert!(is_shallow(&b.snapshot(id)));
    assert_eq!(a.get(id).unwrap(), b.get(id).unwrap());
    // And it goes on from there
    b.put(Change::update(id).set("priority", "P1")).unwrap();
    a.merge(id, &b.snapshot(id)).unwrap().unwrap();
    assert_eq!(scalar(&a, id, "priority"), Some("P1".into()));
}

#[test]
fn a_trimmed_document_is_merged_into_ours_with_our_unpushed_changes() {
    let (mut a, mut b, id) = item_with_history(100);
    let trimmed = trimmed_at_its_version(&a, id);
    b.put(Change::update(id).set("priority", "P2")).unwrap();
    a.put(Change::update(id).set("status", "done")).unwrap();
    b.merge(id, &a.snapshot(id)).unwrap().unwrap();
    b.merge(id, &trimmed).unwrap().unwrap();
    // b has a change the trimmed one lacks: it keeps its own whole
    assert!(!is_shallow(&b.snapshot(id)));
    assert_eq!(scalar(&b, id, "priority"), Some("P2".into()));
    assert_eq!(scalar(&b, id, "status"), Some("done".into()));
}

#[test]
fn a_replica_behind_a_trim_refuses_the_trimmed_document_and_keeps_its_own() {
    let (mut a, mut behind, id) = item_with_history(50);
    behind
        .put(Change::update(id).set("status", "blocked"))
        .unwrap();
    for n in 0..50 {
        a.put(Change::update(id).set("title", format!("later {n}")))
            .unwrap();
    }
    let before = behind.get(id).unwrap();
    assert_eq!(
        behind.merge(id, &trimmed_at_its_version(&a, id)).unwrap(),
        Err(Refusal::TooFarBehind)
    );
    assert_eq!(behind.get(id).unwrap(), before);
}

#[test]
fn a_trimmed_replica_refuses_an_edit_from_before_its_trim() {
    let (mut a, mut behind, id) = item_with_history(50);
    behind
        .put(Change::update(id).set("status", "blocked"))
        .unwrap();
    for n in 0..50 {
        a.put(Change::update(id).set("title", format!("later {n}")))
            .unwrap();
    }
    let mut trimmed = store();
    trimmed
        .merge(id, &trimmed_at_its_version(&a, id))
        .unwrap()
        .unwrap();
    let before = trimmed.get(id).unwrap();
    assert_eq!(
        trimmed.merge(id, &behind.snapshot(id)).unwrap(),
        Err(Refusal::TooFarBehind)
    );
    assert_eq!(trimmed.get(id).unwrap(), before);
}
