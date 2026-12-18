use std::collections::BTreeSet;

use loro::LoroDoc;
use rusqlite::{Transaction, TransactionBehavior};

use super::{DeletionRecord, RECORD_KIND};
use crate::changes::{ChangeSource, Since};
use crate::item::{FIELDS, ITEM};
use crate::schema::Schema;
use crate::store::memory_transport_tests::SharedTransport;
use crate::store::{Store, db};
use crate::{Change, FieldType, ItemId, KindSchema, Query, Refusal};

fn schema() -> Schema {
    Schema::new().kind(
        "task",
        KindSchema::new()
            .field("title", FieldType::Scalar)
            .index("title")
            .search("title"),
    )
}

fn store() -> Store {
    Store::in_memory(schema()).unwrap()
}

fn add(store: &mut Store, title: &str) -> ItemId {
    store
        .put(Change::create("task").set("title", title))
        .unwrap()
}

fn retitle(store: &mut Store, id: ItemId, title: &str) {
    store.put(Change::update(id).set("title", title)).unwrap();
}

fn title(store: &Store, id: ItemId) -> Option<String> {
    let item = store.get(id).unwrap()?;
    match item.field("title") {
        Some(crate::Value::Scalar(crate::Scalar::String(title))) => Some(title.clone()),
        _ => None,
    }
}

/// The items the application sees, by the index.
fn visible(store: &Store) -> BTreeSet<ItemId> {
    store
        .query(&Query::kind("task"))
        .unwrap()
        .into_iter()
        .collect()
}

/// What `sidedb deletedb` does to the store's file, through the store's own connection.
fn delete(store: &Store) -> Option<usize> {
    let tx = Transaction::new_unchecked(&store.conn, TransactionBehavior::Immediate).unwrap();
    let deleted = super::delete(&tx, store.committer()).unwrap();
    tx.commit().unwrap();
    deleted
}

/// What `sidedb restoredb` does: the record only; the store brings the items back when it reconciles.
fn restore(store: &Store) -> Option<usize> {
    let tx = Transaction::new_unchecked(&store.conn, TransactionBehavior::Immediate).unwrap();
    let restored = super::restore(&tx, store.committer()).unwrap();
    tx.commit().unwrap();
    restored
}

fn record(store: &Store) -> DeletionRecord {
    DeletionRecord::read(&store.conn).unwrap()
}

fn set_aside_count(store: &Store) -> usize {
    db::set_aside_versions(&store.conn)
        .unwrap()
        .iter()
        .filter(|(id, _)| *id != ItemId::DATABASE)
        .count()
}

#[test]
fn a_deletion_sets_every_item_aside_and_a_restore_brings_them_back() {
    let mut store = store();
    let (a, b) = (add(&mut store, "a"), add(&mut store, "b"));
    let since = store
        .changes(Since::Now, std::time::Duration::ZERO)
        .unwrap()
        .cursor;

    assert_eq!(delete(&store), Some(2));
    assert_eq!(store.get(a).unwrap(), None);
    assert_eq!(visible(&store), BTreeSet::new());
    assert_eq!(store.search("a").unwrap(), Vec::new());
    assert_eq!(set_aside_count(&store), 2);
    assert!(record(&store).deleted());
    assert_eq!(record(&store).restorable(), 2);
    // An application waiting on changes sees both go, as deleted
    let changes = store
        .changes(Since::After(since), std::time::Duration::ZERO)
        .unwrap();
    let gone: Vec<(ItemId, bool, Vec<ChangeSource>)> = changes
        .items
        .iter()
        .map(|c| (c.id, c.deleted, c.sources.clone()))
        .collect();
    assert_eq!(
        gone,
        vec![
            (a, true, vec![ChangeSource::Write]),
            (b, true, vec![ChangeSource::Write])
        ]
    );
    // Deleted already: nothing to delete
    assert_eq!(delete(&store), None);

    assert_eq!(restore(&store), Some(2));
    // The record says so at once; the items come back when the store next looks
    assert!(!record(&store).deleted());
    let back = store
        .changes(Since::After(changes.cursor), std::time::Duration::ZERO)
        .unwrap();
    assert_eq!(back.items.len(), 2);
    assert!(back.items.iter().all(|c| !c.deleted));
    assert_eq!(visible(&store), BTreeSet::from([a, b]));
    assert_eq!(title(&store, a).as_deref(), Some("a"));
    assert_eq!(store.search("a").unwrap(), vec![a]);
    assert_eq!(set_aside_count(&store), 0);
    // Nothing deleted: nothing to restore
    assert_eq!(restore(&store), None);
}

#[test]
fn an_empty_database_can_be_deleted_and_restored_and_items_written_after_a_deletion_stay() {
    let mut store = store();
    assert_eq!(delete(&store), Some(0));
    assert!(record(&store).deleted());
    let later = add(&mut store, "after");
    store.reconcile(ChangeSource::Write).unwrap();
    assert_eq!(visible(&store), BTreeSet::from([later]));
    // A database written to since its deletion isn't deleted: it can be deleted again
    assert_eq!(delete(&store), Some(1));
    assert_eq!(visible(&store), BTreeSet::new());
}

#[test]
fn a_restore_undoes_only_the_latest_deletion_in_force() {
    let mut store = store();
    let first = add(&mut store, "first");
    delete(&store);
    let second = add(&mut store, "second");
    delete(&store);
    assert_eq!(record(&store).restorable(), 1);

    assert_eq!(restore(&store), Some(1));
    store.reconcile(ChangeSource::Write).unwrap();
    assert_eq!(visible(&store), BTreeSet::from([second]));
    // The first deletion is in force still, and a second restore undoes it
    assert!(record(&store).deleted());
    assert_eq!(restore(&store), Some(1));
    store.reconcile(ChangeSource::Write).unwrap();
    assert_eq!(visible(&store), BTreeSet::from([first, second]));
}

/// Two replicas syncing through one remote.
fn pair() -> (Store, Store, SharedTransport) {
    (store(), store(), SharedTransport::default())
}

fn sync(store: &mut Store, remote: &SharedTransport) -> crate::SyncReport {
    store.sync(&mut remote.clone()).unwrap()
}

#[test]
fn a_deletion_reaches_every_replica_and_keeps_what_each_had_not_pushed() {
    let (mut a, mut b, remote) = pair();
    let shared = add(&mut a, "shared");
    sync(&mut a, &remote);
    sync(&mut b, &remote);
    // B edits and creates without syncing; A deletes and syncs
    retitle(&mut b, shared, "edited on b");
    let unpushed = add(&mut b, "only on b");
    delete(&a);
    let report = sync(&mut a, &remote);
    assert!(!report.pushed.contains(&ItemId::DATABASE));

    let report = sync(&mut b, &remote);
    assert_eq!(visible(&b), BTreeSet::new());
    assert_eq!(b.get(unpushed).unwrap(), None);
    // B's changes went out, set aside: nothing it held is lost
    assert!(report.pushed.contains(&unpushed) && report.pushed.contains(&shared));
    assert!(!report.pulled.contains(&ItemId::DATABASE));

    // A learns of B's items as set aside too, never as items
    sync(&mut a, &remote);
    assert_eq!(visible(&a), BTreeSet::new());
    assert_eq!(set_aside_count(&a), 2);

    // A restore anywhere brings back all of it, B's edit and item included
    assert_eq!(restore(&a), Some(2));
    sync(&mut a, &remote);
    sync(&mut b, &remote);
    for store in [&a, &b] {
        assert_eq!(visible(store), BTreeSet::from([shared, unpushed]));
        assert_eq!(title(store, shared).as_deref(), Some("edited on b"));
    }
}

#[test]
fn a_replica_that_learns_of_a_deletion_keeps_items_written_after_it_elsewhere() {
    let (mut a, mut b, remote) = pair();
    add(&mut a, "old");
    sync(&mut a, &remote);
    delete(&a);
    sync(&mut a, &remote);
    // Written by a replica that knew of the deletion: not set aside by it
    let new = add(&mut a, "new");
    sync(&mut a, &remote);

    sync(&mut b, &remote);
    assert_eq!(visible(&b), BTreeSet::from([new]));
    assert_eq!(set_aside_count(&b), 1);
}

#[test]
fn a_replica_that_never_synced_sets_aside_what_it_wrote_before_learning_of_a_deletion() {
    let (mut a, mut c, remote) = pair();
    add(&mut a, "a's");
    sync(&mut a, &remote);
    delete(&a);
    sync(&mut a, &remote);
    let unaware = add(&mut c, "c's, unaware");

    sync(&mut c, &remote);
    assert_eq!(visible(&c), BTreeSet::new());
    sync(&mut a, &remote);
    assert_eq!(a.get(unaware).unwrap(), None);
    assert_eq!(record(&a).restorable(), 2);
}

#[test]
fn a_set_aside_document_that_fails_its_checks_is_refused_and_the_rest_syncs() {
    let (mut a, mut b, remote) = pair();
    let item = add(&mut a, "item");
    sync(&mut a, &remote);
    sync(&mut b, &remote);
    delete(&a);
    sync(&mut a, &remote);
    sync(&mut b, &remote);
    // A hostile replica replaces the set-aside item with junk
    remote.with(|t| t.plant(item, b"not a document".to_vec()));
    let report = sync(&mut b, &remote);
    assert_eq!(report.refused.len(), 1);
    assert_eq!(report.refused[0].reason, Refusal::Corrupt);
    assert_eq!(set_aside_count(&b), 1);
}

fn merge_set_aside(store: &Store, id: ItemId, bytes: &[u8]) -> Result<(), Refusal> {
    let tx = Transaction::new_unchecked(&store.conn, TransactionBehavior::Immediate).unwrap();
    let merged = super::merge_set_aside(&tx, id, bytes).unwrap();
    tx.commit().unwrap();
    merged
}

#[test]
fn a_set_aside_document_that_reads_but_doesnt_merge_is_refused_and_nothing_changes() {
    let mut a = store();
    let item = add(&mut a, "first");
    // Another replica's copy, edited concurrently from the first version
    let behind = db::load(&a.conn, item).unwrap().unwrap();
    behind.set_peer_id(42).unwrap();
    behind.get_map(FIELDS).insert("title", "other").unwrap();
    behind.commit();
    retitle(&mut a, item, "second");
    let later = db::load(&a.conn, item).unwrap().unwrap();

    // Set aside here from a copy trimmed at its latest version: the edit that builds on what was trimmed can't merge
    let b = store();
    let trimmed = later
        .export(loro::ExportMode::shallow_snapshot(&later.oplog_frontiers()))
        .unwrap();
    assert_eq!(merge_set_aside(&b, item, &trimmed), Ok(()));
    let snapshot = behind.export(loro::ExportMode::snapshot()).unwrap();
    assert_eq!(
        merge_set_aside(&b, item, &snapshot),
        Err(Refusal::TooFarBehind)
    );
    // A header that reads with a body that doesn't
    let c = store();
    let mut corrupt = snapshot;
    let last = corrupt.len() - 1;
    corrupt[last] ^= 0xff;
    assert_eq!(merge_set_aside(&c, item, &corrupt), Err(Refusal::Corrupt));
    assert_eq!(set_aside_count(&c), 0);
}

#[test]
fn an_item_a_deletion_in_force_names_is_set_aside_again_wherever_it_turns_up() {
    let mut store = store();
    let item = add(&mut store, "item");
    delete(&store);
    // Back among the items with the record unchanged, as no step of sidedb's leaves it
    let tx = Transaction::new_unchecked(&store.conn, TransactionBehavior::Immediate).unwrap();
    super::bring_back(&tx, &store.schema, &[item], ChangeSource::Write, 0).unwrap();
    tx.commit().unwrap();
    assert!(due(&store));
    store.reconcile(ChangeSource::Write).unwrap();
    assert_eq!(visible(&store), BTreeSet::new());
    assert_eq!(set_aside_count(&store), 1);
    assert!(!due(&store));
}

/// Writes to the record by hand, in its own transaction.
fn write_record(store: &Store, edit: impl FnOnce(&loro::LoroMap) -> crate::Result<()>) {
    let tx = Transaction::new_unchecked(&store.conn, TransactionBehavior::Immediate).unwrap();
    super::write_record(&tx, store.committer(), "by hand", edit).unwrap();
    tx.commit().unwrap();
}

#[test]
fn the_store_is_out_of_line_with_its_record_in_each_way_and_otherwise_not() {
    let mut store = store();
    assert!(!due(&store), "no record");
    let (a, b) = (add(&mut store, "a"), add(&mut store, "b"));
    assert!(!due(&store), "items, never deleted");
    // A deletion in force this replica hasn't applied: as one a sync brings
    let deletion = ItemId::generate().to_string();
    write_record(&store, |fields| {
        fields.insert(&format!("deletion:{deletion}"), 1_i64)?;
        Ok(())
    });
    assert!(due(&store));
    store.reconcile(ChangeSource::Write).unwrap();
    assert!(
        !due(&store),
        "applied: the record names both, both set aside"
    );
    assert_eq!(set_aside_count(&store), 2);
    // A deleted database holding an item written since, which no deletion names: in line
    add(&mut store, "c");
    assert!(!due(&store));
    // An item it names held again (as no step of sidedb's leaves it): among no more held than named, each held item
    // is looked for among the named; among more, each named one among the held
    let held_again = |store: &mut Store| {
        let tx = Transaction::new_unchecked(&store.conn, TransactionBehavior::Immediate).unwrap();
        super::bring_back(&tx, &store.schema, &[a], ChangeSource::Write, 0).unwrap();
        tx.commit().unwrap();
        assert!(due(store));
        store.reconcile(ChangeSource::Write).unwrap();
        assert!(!due(store));
    };
    held_again(&mut store);
    for title in ["d", "e", "f"] {
        add(&mut store, title);
    }
    held_again(&mut store);
    // Restored: what it set aside is named by no deletion in force
    assert_eq!(restore(&store), Some(2));
    assert!(due(&store));
    store.reconcile(ChangeSource::Write).unwrap();
    assert!(!due(&store));
    assert_eq!(visible(&store).len(), 6);
    assert!(visible(&store).contains(&b));
}

/// Whether the store is out of line with its record, as it reads now.
fn due(store: &Store) -> bool {
    let record = crate::store::record::RecordCache::default()
        .get(&store.conn)
        .unwrap();
    super::due(&store.conn, &record).unwrap()
}

#[test]
fn a_revert_leaves_set_aside_items_as_they_are() {
    let mut store = store();
    let kept = add(&mut store, "kept");
    let past = crate::sync::PastState::from_documents("abc", Vec::new(), Vec::new());
    delete(&store);
    let report = store.revert_to(&past, None).unwrap();
    assert!(
        report.changed.is_empty() && report.deleted.is_empty() && report.imported.is_empty(),
        "{report:?}"
    );
    assert_eq!(set_aside_count(&store), 1);
    assert_eq!(restore(&store), Some(1));
    store.reconcile(ChangeSource::Write).unwrap();
    assert_eq!(visible(&store), BTreeSet::from([kept]));
}

/// A record written by hand, as another replica could: `fields` set in its fields map.
fn record_of(fields: &[(&str, loro::LoroValue)]) -> DeletionRecord {
    let doc = LoroDoc::new();
    let meta = doc.get_map(ITEM);
    meta.insert("id", ItemId::DATABASE.to_string()).unwrap();
    meta.insert("kind", RECORD_KIND).unwrap();
    let map = doc.get_map(FIELDS);
    for (name, value) in fields {
        map.insert(name, value.clone()).unwrap();
    }
    doc.commit();
    DeletionRecord::of(&doc)
}

#[test]
fn a_record_reads_what_it_can_and_leaves_the_rest_out() {
    let item = ItemId::generate();
    let good = record_of(&[
        ("deletion:d1", 5.into()),
        (&format!("deleted:d1:{item}"), true.into()),
    ]);
    assert!(good.deleted());
    assert_eq!(good.set_aside(), BTreeSet::from([item]));

    let cases: Vec<Vec<(String, loro::LoroValue)>> = vec![
        // A deletion's time that isn't a number: no deletion
        vec![("deletion:d1".into(), "soon".into())],
        // Restored, however the restore's time reads
        vec![
            ("deletion:d1".into(), 5.into()),
            ("restore:d1".into(), 6.into()),
        ],
        // An item that isn't one, or isn't set aside
        vec![
            ("deletion:d1".into(), 5.into()),
            ("deleted:d1:not-an-id".into(), true.into()),
            (format!("deleted:d1:{item}"), false.into()),
            ("deleted:no-colon".into(), true.into()),
            ("other".into(), 1.into()),
        ],
    ];
    let expected = [(false, 0), (false, 0), (true, 0)];
    for (fields, (deleted, set_aside)) in cases.iter().zip(expected) {
        let fields: Vec<(&str, loro::LoroValue)> = fields
            .iter()
            .map(|(k, v)| (k.as_str(), v.clone()))
            .collect();
        let record = record_of(&fields);
        assert_eq!(record.deleted(), deleted, "{fields:?}");
        assert_eq!(record.set_aside().len(), set_aside, "{fields:?}");
    }
    // A restore's time that isn't a number restores nothing
    let unread = record_of(&[("deletion:d1", 5.into()), ("restore:d1", "now".into())]);
    assert!(unread.deleted());
    // A deletion that is text, not a time: no deletion
    let doc = LoroDoc::new();
    let meta = doc.get_map(ITEM);
    meta.insert("id", ItemId::DATABASE.to_string()).unwrap();
    meta.insert("kind", RECORD_KIND).unwrap();
    doc.get_map(FIELDS)
        .insert_container("deletion:d1", loro::LoroText::new())
        .unwrap()
        .insert(0, "5")
        .unwrap();
    doc.commit();
    assert_eq!(DeletionRecord::of(&doc), DeletionRecord::default());
    // Fields that read as text or a list, not a scalar, are left out
    let doc = LoroDoc::new();
    let meta = doc.get_map(ITEM);
    meta.insert("id", ItemId::DATABASE.to_string()).unwrap();
    meta.insert("kind", RECORD_KIND).unwrap();
    doc.get_text("text:deletion:d1").insert(0, "5").unwrap();
    doc.get_list("list:deletion:d2").push(5).unwrap();
    doc.commit();
    assert_eq!(DeletionRecord::of(&doc), DeletionRecord::default());
    // A document that isn't the record reads as none
    let doc = LoroDoc::new();
    doc.get_map(ITEM).insert("id", "wrong").unwrap();
    doc.commit();
    assert_eq!(DeletionRecord::of(&doc), DeletionRecord::default());
}

#[test]
fn the_latest_deletion_is_the_last_made_and_by_name_when_made_together() {
    let record = record_of(&[
        ("deletion:a", 5.into()),
        ("deletion:b", 5.into()),
        ("deletion:c", 4.into()),
    ]);
    assert_eq!(record.latest(), Some("b"));
    assert_eq!(record_of(&[]).restorable(), 0);
}
