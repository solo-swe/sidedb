use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use loro::LoroDoc;

use super::PUSH_ATTEMPTS;
use crate::clock::FakeClock;
use crate::schema::Schema;
use crate::store::Store;
use crate::store::memory_transport_tests::MemoryTransport;
use crate::sync::{SyncLimits, Version};
use crate::{
    Change, Clash, ClashQuery, Error, FieldType, HistoryQuery, ItemId, KindSchema, Refusal,
    RefusedItem, ReplicaId, Scalar, TransportError, Value,
};

fn schema() -> Schema {
    Schema::new().kind(
        "task",
        KindSchema::new()
            .field("title", FieldType::Scalar)
            .field("status", FieldType::Scalar)
            .field("priority", FieldType::Scalar)
            .field("description", FieldType::Text),
    )
}

fn store() -> Store {
    Store::on_fake_storage(schema()).unwrap()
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
    assert_eq!(b.query(&crate::Query::kind("task")).unwrap(), [id]);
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

/// The values a clash is between, in their own order: its sides' follows from the peers the stores drew.
fn values(clash: &Clash) -> Vec<Option<Scalar>> {
    let mut values: Vec<_> = clash.sides.iter().map(|side| side.value.clone()).collect();
    values.sort_by_key(|value| format!("{value:?}"));
    values
}

#[test]
fn concurrent_writes_found() {
    let mut transport = MemoryTransport::default();
    let clock = Arc::new(FakeClock::at_millis(1_700_000_000_000));
    let mut a = store().with_clock(clock.clone());
    let id = task(&mut a, "Sign-in page");
    a.sync(&mut transport).unwrap();
    let mut b = store().with_clock(clock.clone());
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
    let [clash] = &report.clashes[..] else {
        panic!("{:?}", report.clashes);
    };
    assert_eq!((clash.item, clash.field.as_str()), (id, "status"));
    assert_eq!(
        values(clash),
        [Some("done".into()), Some("in_progress".into())]
    );
    assert_eq!(clash.kept, scalar(&a, id, "status"));

    // b takes a's merge: it finds the same clash, and both agree
    let theirs = b.sync(&mut transport).unwrap();
    assert_eq!(theirs.clashes, report.clashes);
    // Reported once: the next pull of the item brings nothing new about it
    clock.advance(Duration::from_millis(1));
    a.put(Change::update(id).set("priority", "P1")).unwrap();
    a.sync(&mut transport).unwrap();
    let again = b.sync(&mut transport).unwrap();
    assert_eq!((again.pulled, again.clashes), (vec![id], vec![]));
    assert_eq!(a.get(id).unwrap(), b.get(id).unwrap());
    assert_eq!(scalar(&a, id, "title"), Some("The sign-in page".into()));
    assert_eq!(scalar(&a, id, "priority"), Some("P1".into()));
}

#[test]
fn a_write_in_the_millisecond_of_the_one_before_is_shared_unless_it_changes_nothing() {
    for (value, is_shared) in [("P2", true), ("P1", false)] {
        let mut transport = MemoryTransport::default();
        let clock = Arc::new(FakeClock::at_millis(1_700_000_000_000));
        let mut a = store().with_clock(clock.clone());
        let id = task(&mut a, "T");
        a.put(Change::update(id).set("priority", "P1")).unwrap();
        a.sync(&mut transport).unwrap();
        let mut b = store().with_clock(clock);
        b.sync(&mut transport).unwrap();

        a.put(Change::update(id).set("priority", value)).unwrap();
        let shared: &[ItemId] = if is_shared { &[id] } else { &[] };
        assert_eq!(a.sync(&mut transport).unwrap().pushed, shared, "{value}");
        assert_eq!(b.sync(&mut transport).unwrap().pulled, shared, "{value}");
        assert_eq!(scalar(&b, id, "priority"), Some(value.into()));
        assert_eq!(b.get(id).unwrap(), a.get(id).unwrap(), "{value}");
    }
}

#[test]
fn a_same_value_write_on_both_sides_is_not_concurrent() {
    let mut transport = MemoryTransport::default();
    let mut a = store();
    let id = task(&mut a, "T");
    a.sync(&mut transport).unwrap();
    let mut b = store();
    b.sync(&mut transport).unwrap();
    // Both write the same new value: agreement, not a conflict
    a.put(Change::update(id).set("status", "done")).unwrap();
    b.put(Change::update(id).set("status", "done")).unwrap();
    b.sync(&mut transport).unwrap();
    assert_eq!(a.sync(&mut transport).unwrap().clashes, []);
    assert_eq!(scalar(&a, id, "status"), Some("done".into()));
}

/// `base` with `key` set to `value` in its fields by peer `peer`, as another replica's application would write it
fn written_by(base: &[u8], peer: u64, key: &str, value: &str) -> Vec<u8> {
    let doc = LoroDoc::new();
    doc.import(base).unwrap();
    doc.set_peer_id(peer).unwrap();
    doc.get_map("fields").insert(key, value).unwrap();
    doc.commit();
    doc.export(loro::ExportMode::snapshot()).unwrap()
}

/// Two other replicas write `key` of the item `id` concurrently: this store pulls the first, then the second
fn two_concurrent_writes(
    store: &mut Store,
    transport: &mut MemoryTransport,
    id: ItemId,
    key: &str,
) -> Vec<Clash> {
    let base = transport.items[&id].0.clone();
    transport.plant(id, written_by(&base, 1001, key, "one"));
    assert_eq!(store.sync(transport).unwrap().clashes, []);
    transport.plant(id, written_by(&base, 1002, key, "two"));
    store.sync(transport).unwrap().clashes
}

#[test]
fn a_concurrent_write_to_a_field_the_kind_doesnt_name_is_reported_by_its_key() {
    let mut transport = MemoryTransport::default();
    let mut a = store();
    let id = task(&mut a, "T");
    a.sync(&mut transport).unwrap();
    // A field a newer version of the application writes, unknown to this one
    let writes = two_concurrent_writes(&mut a, &mut transport, id, "estimate");
    let fields: Vec<&str> = writes.iter().map(|w| w.field.as_str()).collect();
    assert_eq!(fields, ["estimate"], "{writes:?}");
    // Kept as the application doesn't know it: the merge's pick of the two
    assert_eq!(writes[0].kept, Some("two".into()));
}

#[test]
fn a_concurrent_write_to_an_item_of_an_unknown_kind_is_reported_by_its_key() {
    let mut transport = MemoryTransport::default();
    let mut other = Store::on_fake_storage(
        schema().kind("note", KindSchema::new().field("body", FieldType::Scalar)),
    )
    .unwrap();
    let id = other
        .put(Change::create("note").set("body", "hello"))
        .unwrap();
    other.sync(&mut transport).unwrap();
    let mut a = store();
    a.sync(&mut transport).unwrap();
    let writes = two_concurrent_writes(&mut a, &mut transport, id, "body");
    let fields: Vec<&str> = writes.iter().map(|w| w.field.as_str()).collect();
    assert_eq!(fields, ["body"], "{writes:?}");
}

#[test]
fn an_unset_against_a_write_is_concurrent() {
    let mut transport = MemoryTransport::default();
    let mut a = store();
    // Written in opposite directions on two items: the same Lamport times, so the peers decide, and the unset wins
    // on exactly one of them whichever peers the stores drew
    let (we_unset, they_unset) = (task(&mut a, "T"), task(&mut a, "U"));
    a.sync(&mut transport).unwrap();
    let mut b = store();
    b.sync(&mut transport).unwrap();
    a.put(Change::update(we_unset).unset("status")).unwrap();
    a.put(Change::update(they_unset).set("status", "doing"))
        .unwrap();
    b.put(Change::update(we_unset).set("status", "done"))
        .unwrap();
    b.put(Change::update(they_unset).unset("status")).unwrap();
    b.sync(&mut transport).unwrap();
    let writes = a.sync(&mut transport).unwrap().clashes;
    assert_eq!(writes.len(), 2, "{writes:?}");
    for (item, value) in [(we_unset, "done"), (they_unset, "doing")] {
        let clash = writes.iter().find(|clash| clash.item == item).unwrap();
        assert_eq!(values(clash), [None, Some(value.into())]);
    }
    let kept_nothing = writes.iter().filter(|w| w.kept.is_none()).count();
    assert_eq!(kept_nothing, 1, "{writes:?}");
    for write in &writes {
        assert_eq!(write.kept, scalar(&a, write.item, "status"));
    }
}

#[test]
fn a_concurrent_write_names_the_commits_that_wrote_each_value() {
    let mut transport = MemoryTransport::default();
    let mut a = store();
    let id = task(&mut a, "T");
    a.sync(&mut transport).unwrap();
    let mut b = store();
    b.sync(&mut transport).unwrap();
    a.put(Change::update(id).set("status", "doing")).unwrap();
    b.put(Change::update(id).set("status", "done")).unwrap();
    b.sync(&mut transport).unwrap();
    let [clash] = a.sync(&mut transport).unwrap().clashes.try_into().unwrap();
    let history = a.history(id, &HistoryQuery::new()).unwrap().unwrap();
    // The last commit of each: a's first created the item
    let ours = history
        .revisions
        .entries
        .iter()
        .rfind(|c| c.peer == a.peer)
        .unwrap();
    let theirs = history
        .revisions
        .entries
        .iter()
        .rfind(|c| c.peer == b.peer)
        .unwrap();
    // Each the commit its history lists: what a revert names. Written at one Lamport time, so in their peers' order
    let mut want = [ours, theirs].map(|c| (c.id, c.author.clone(), c.time));
    want.sort_by_key(|(id, ..)| id.peer);
    let sides: Vec<_> = clash
        .sides
        .iter()
        .map(|side| (side.revision, side.author.clone(), side.time))
        .collect();
    assert_eq!(sides, want);
}

/// The task schema, with `rule` settling a concurrent write to the status.
fn ruled(rule: &str) -> Schema {
    Schema::new().kind(
        "task",
        KindSchema::new()
            .field("title", FieldType::Scalar)
            .field("status", FieldType::Scalar)
            .resolve("status", rule),
    )
}

/// `base` with the status set to `value` by peer `peer`, in a commit with `message`
fn status_by(base: &[u8], peer: u64, value: &str, message: Option<&str>) -> Vec<u8> {
    let doc = LoroDoc::new();
    doc.import(base).unwrap();
    doc.set_peer_id(peer).unwrap();
    doc.get_map("fields").insert("status", value).unwrap();
    if let Some(message) = message {
        doc.set_next_commit_message(message);
    }
    doc.commit();
    doc.export(loro::ExportMode::snapshot()).unwrap()
}

/// A store with the rule pulls an item another replica wrote, then two replicas' concurrent writes of its status,
/// "one" and "two", in commits with the messages given: the merge keeps "two", the larger peer's. The clashes the
/// second pull reports, and the store.
fn clash(rule: &str, messages: [Option<&str>; 2]) -> (Vec<Clash>, Store, ItemId) {
    let mut transport = MemoryTransport::default();
    let mut writer = store();
    let id = task(&mut writer, "T");
    writer.sync(&mut transport).unwrap();
    let mut store = Store::on_fake_storage(ruled(rule)).unwrap();
    store.sync(&mut transport).unwrap();
    let base = transport.items[&id].0.clone();
    transport.plant(id, status_by(&base, 1001, "one", messages[0]));
    assert_eq!(store.sync(&mut transport).unwrap().clashes, []);
    transport.plant(id, status_by(&base, 1002, "two", messages[1]));
    let unsettled = store.sync(&mut transport).unwrap().clashes;
    // What it reports is what it lists
    let listed = store.clashes(&ClashQuery::new()).unwrap().entries;
    assert_eq!(listed, unsettled);
    (unsettled, store, id)
}

#[test]
fn a_rule_settles_a_concurrent_write_with_one_of_its_values_or_declines() {
    let plain = [None, None];
    // (the rule, the status it leaves, whether the clash is reported)
    let cases = [
        // The first value, in the rule's order: the store writes it, as its own change
        ("values[0]", "one", false),
        // The value the merge kept: written too, as only a write settles the clash for every replica
        ("values[1]", "two", false),
        ("values[size(values) - 1]", "two", false),
        // By the item's data
        ("item.fields.title == 'T' ? values[0] : null", "one", false),
        ("item.fields.title == 'U' ? values[0] : null", "two", true),
        // Declined: null, a value of neither side, another type, a failed evaluation
        ("null", "two", true),
        ("'three'", "two", true),
        ("1", "two", true),
        ("values[5]", "two", true),
    ];
    for (rule, status, reported) in cases {
        let (writes, store, id) = clash(rule, plain);
        assert_eq!(writes.len(), usize::from(reported), "{rule}: {writes:?}");
        assert_eq!(scalar(&store, id, "status"), Some(status.into()), "{rule}");
        let last = store
            .history(id, &HistoryQuery::new())
            .unwrap()
            .unwrap()
            .revisions
            .entries
            .pop()
            .unwrap();
        let wrote = last.message.as_deref() == Some(super::RESOLUTION);
        assert_eq!(wrote, !reported, "{rule}: {last:?}");
        if wrote {
            assert_eq!(last.peer, store.peer, "{rule}");
        }
    }
}

#[test]
fn a_clash_between_two_settlements_is_left_to_the_merge() {
    let settled = Some(super::RESOLUTION);
    let (writes, store, id) = clash("values[0]", [settled, settled]);
    assert_eq!(writes.len(), 1, "{writes:?}");
    assert_eq!(scalar(&store, id, "status"), Some("two".into()));
    // One settlement against a write isn't: the rule settles it
    for messages in [[settled, None], [None, settled]] {
        let (writes, store, id) = clash("values[0]", messages);
        assert_eq!(writes, [], "{messages:?}");
        assert_eq!(scalar(&store, id, "status"), Some("one".into()));
    }
}

#[test]
fn replicas_whose_rules_disagree_converge_and_stop() {
    let mut transport = MemoryTransport::default();
    let (mut a, mut b) = (
        Store::on_fake_storage(ruled("values[0]")).unwrap(),
        Store::on_fake_storage(ruled("values[1]")).unwrap(),
    );
    let id = a.put(Change::create("task").set("status", "todo")).unwrap();
    a.sync(&mut transport).unwrap();
    b.sync(&mut transport).unwrap();
    a.put(Change::update(id).set("status", "doing")).unwrap();
    b.put(Change::update(id).set("status", "done")).unwrap();
    for _ in 0..3 {
        a.sync(&mut transport).unwrap();
        b.sync(&mut transport).unwrap();
    }
    // Each settles once at most: then nothing more to pull, and both agree
    for store in [&mut a, &mut b] {
        assert_eq!(store.sync(&mut transport).unwrap().pulled, []);
    }
    assert_eq!(a.get(id).unwrap(), b.get(id).unwrap());
}

#[test]
fn a_rule_on_a_field_that_isnt_a_scalar_is_refused() {
    let schema = Schema::new().kind(
        "task",
        KindSchema::new()
            .field("notes", FieldType::List)
            .resolve("notes", "values[0]"),
    );
    let refused = Store::on_fake_storage(schema).unwrap_err();
    assert!(
        matches!(&refused, Error::ExpressionRefused { name, reason, .. } if name == "notes" && reason.contains("isn't a scalar")),
        "{refused}"
    );
    let missing = Schema::new().kind("task", KindSchema::new().resolve("nowhere", "values[0]"));
    assert!(Store::on_fake_storage(missing).is_err());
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
    assert_eq!(report.clashes, []);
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
    // The database's record comes first, alone within its size; the items wait
    let record = transport.items[&ItemId::DATABASE].0.len();
    let first = SyncLimits {
        pull_bytes: record,
        ..limits
    };
    let report = b.sync_with(&mut transport, first).unwrap();
    assert_eq!((report.pulled.len(), report.deferred.len()), (0, 3));
    let report = b.sync_with(&mut transport, limits).unwrap();
    assert_eq!(report.pulled.len(), 1);
    assert_eq!(report.deferred.len(), 2);
    let report = b.sync_with(&mut transport, limits).unwrap();
    assert_eq!(report.pulled.len(), 1);
    let report = b.sync_with(&mut transport, limits).unwrap();
    assert_eq!(report.pulled.len(), 1);
    assert!(ids.iter().all(|id| b.get(*id).unwrap().is_some()));
}

/// A transport whose database moved, with a store that knows it, and one that goes on where the database was.
fn moved_away_from() -> (MemoryTransport, Store, Store) {
    let mut transport = MemoryTransport::default();
    let mut knows = store_at_now();
    task(&mut knows, "shared");
    knows.sync(&mut transport).unwrap();
    let mut left_behind = store_at_now();
    left_behind.sync(&mut transport).unwrap();
    (transport, knows, left_behind)
}

/// Syncs the store that was left behind: what it stores are strays.
fn sync_left_behind(transport: &mut MemoryTransport, left_behind: &mut Store) {
    let mut old_place = MemoryTransport {
        items: transport.items.clone(),
        ..MemoryTransport::default()
    };
    left_behind.sync(&mut old_place).unwrap();
    transport.strays = old_place.items;
}

#[test]
fn strays_are_merged_beside_the_listed_items_and_pushed_with_them() {
    let (mut transport, mut knows, mut left_behind) = moved_away_from();
    let shared = left_behind.query(&crate::Query::kind("task")).unwrap()[0];
    let title = Change::update(shared).set("title", "from the old place");
    left_behind.put(title).unwrap();
    let new = task(&mut left_behind, "new");
    knows
        .put(Change::update(shared).set("status", "done"))
        .unwrap();
    knows.sync(&mut transport).unwrap();
    sync_left_behind(&mut transport, &mut left_behind);

    let report = knows.sync(&mut transport).unwrap();
    let mut both = vec![shared, new];
    both.sort();
    assert_eq!((&report.pulled, &report.pushed), (&both, &both));
    assert!(transport.records.last().unwrap().merged_all);
    let title = scalar(&knows, shared, "title");
    assert_eq!(title, Some("from the old place".into()));
    assert_eq!(scalar(&knows, shared, "status"), Some("done".into()));

    let fetches = transport.fetches;
    assert_eq!(knows.sync(&mut transport).unwrap().pulled.len(), 0);
    assert_eq!(transport.fetches, fetches, "strays it holds are not read");
}

#[test]
fn a_stray_past_the_pull_limit_or_refused_is_reported_and_not_recorded_as_merged() {
    let (mut transport, mut knows, mut left_behind) = moved_away_from();
    let new = task(&mut left_behind, "new");
    sync_left_behind(&mut transport, &mut left_behind);
    let size = transport.strays[&new].0.len();
    let limits = |document_bytes, pull_bytes| SyncLimits {
        document_bytes,
        pull_bytes,
        ..SyncLimits::default()
    };

    let small_pull = limits(usize::MAX, size - 1);
    let report = knows.sync_with(&mut transport, small_pull).unwrap();
    assert_eq!((report.pulled.len(), &report.deferred[..]), (0, &[new][..]));
    assert!(!transport.records.last().unwrap().merged_all);

    let small_documents = limits(size - 1, usize::MAX);
    let report = knows.sync_with(&mut transport, small_documents).unwrap();
    assert_eq!((report.pulled.len(), report.refused[0].item), (0, new));
    assert!(!transport.records.last().unwrap().merged_all);

    assert_eq!(knows.sync(&mut transport).unwrap().pulled, [new]);
    assert!(transport.records.last().unwrap().merged_all);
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

const NOW: u64 = 1_700_000_000_000;

fn store_at_now() -> Store {
    store().with_clock(Arc::new(FakeClock::at_millis(NOW)))
}

#[test]
fn a_sync_records_the_replica_at_its_clocks_time() {
    let mut transport = MemoryTransport::default();
    let mut a = store_at_now();
    task(&mut a, "T");
    let day = Duration::from_hours(24);
    let limits = SyncLimits {
        replica_ttl: day,
        ..SyncLimits::default()
    };
    a.sync_with(&mut transport, limits).unwrap();
    let [record] = transport.records.as_slice() else {
        panic!("{:?}", transport.records);
    };
    assert_eq!(record.replica, a.replica);
    assert_eq!(record.time, 1_700_000_000_000);
    assert_eq!(record.forget_before, 1_700_000_000_000 - 86_400_000);
    assert!(record.merged_all);
}

#[test]
fn a_replica_ttl_past_the_clocks_range_forgets_no_replica() {
    let mut transport = MemoryTransport::default();
    let limits = SyncLimits {
        replica_ttl: Duration::MAX,
        ..SyncLimits::default()
    };
    store_at_now().sync_with(&mut transport, limits).unwrap();
    assert_eq!(
        transport.records[0].forget_before,
        1_700_000_000_000 - i64::MAX
    );
}

#[test]
fn a_sync_that_refused_or_deferred_an_item_records_it_merged_only_part() {
    let mut transport = MemoryTransport::default();
    transport.plant(ItemId::generate(), b"not a document".to_vec());
    store_at_now().sync(&mut transport).unwrap();
    assert!(!transport.records[0].merged_all);

    let mut transport = MemoryTransport::default();
    let mut a = store();
    task(&mut a, "one");
    task(&mut a, "two");
    a.sync(&mut transport).unwrap();
    let limits = SyncLimits {
        pull_bytes: 1,
        ..SyncLimits::default()
    };
    store_at_now().sync_with(&mut transport, limits).unwrap();
    assert!(!transport.records.last().unwrap().merged_all);
}

#[test]
fn a_push_another_replica_beat_is_pulled_and_pushed_again() {
    let mut transport = MemoryTransport {
        finishes: VecDeque::from([Err(TransportError::Conflict)]),
        ..MemoryTransport::default()
    };
    let mut a = store_at_now();
    let id = task(&mut a, "T");
    let report = a.sync(&mut transport).unwrap();
    assert_eq!(report.pushed, [id]);
    assert_eq!(report.deferred.len(), 0);
    assert_eq!(transport.records.len(), 2);
    // Both attempts are one sync, recorded at its one time
    assert_eq!(transport.records[0].time, transport.records[1].time);
    assert!(transport.items.contains_key(&id));
}

#[test]
fn a_push_beaten_at_every_attempt_waits_for_the_next_sync() {
    let mut transport = MemoryTransport {
        finishes: (0..PUSH_ATTEMPTS)
            .map(|_| Err(TransportError::Conflict))
            .collect(),
        ..MemoryTransport::default()
    };
    let mut a = store_at_now();
    let id = task(&mut a, "T");
    let report = a.sync(&mut transport).unwrap();
    assert_eq!(report.pushed.len(), 0);
    assert_eq!(report.deferred, [id]);
    assert_eq!(transport.records.len(), 3);
    assert!(transport.items.is_empty());
    assert_eq!(a.sync(&mut transport).unwrap().pushed, [id]);
}

#[test]
fn a_finish_that_fails_otherwise_fails_the_sync() {
    let mut transport = MemoryTransport {
        finishes: VecDeque::from([Err(TransportError::Git {
            command: "push".into(),
            stderr: "refused".into(),
        })]),
        ..MemoryTransport::default()
    };
    let mut a = store_at_now();
    task(&mut a, "T");
    assert!(matches!(
        a.sync(&mut transport),
        Err(Error::Transport(TransportError::Git { .. }))
    ));
    assert_eq!(transport.records.len(), 1);
}

#[test]
fn the_replicas_a_finish_dropped_are_reported() {
    let gone = ReplicaId::generate();
    let mut transport = MemoryTransport {
        finishes: VecDeque::from([Ok(vec![gone])]),
        ..MemoryTransport::default()
    };
    let report = store_at_now().sync(&mut transport).unwrap();
    assert_eq!(report.dropped_replicas, [gone]);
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
    // Trimmed where b is, as a sync trims, as far as every replica holds: b lacks only what came after
    let held = LoroDoc::new();
    held.import(&b.snapshot(id)).unwrap();
    let at = held.oplog_frontiers();
    a.put(Change::update(id).set("status", "done")).unwrap();
    let doc = LoroDoc::new();
    doc.import(&a.snapshot(id)).unwrap();
    let trimmed = doc.export(loro::ExportMode::shallow_snapshot(&at)).unwrap();
    b.merge(id, &trimmed).unwrap().unwrap();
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

/// The version of the item as `store` holds it now.
fn version_in(store: &Store, id: ItemId) -> Version {
    let doc = LoroDoc::new();
    doc.import(&store.snapshot(id)).unwrap();
    Version(doc.oplog_vv())
}

/// A store whose item has a long history, pushed, then edited again: the transport holds the pushed version.
fn pushed_then_edited() -> (Store, MemoryTransport, ItemId, Version) {
    let (mut a, _, id) = item_with_history(20);
    let mut transport = MemoryTransport::default();
    a.sync(&mut transport).unwrap();
    let pushed = version_in(&a, id);
    a.put(Change::update(id).set("status", "done")).unwrap();
    (a, transport, id, pushed)
}

/// Limits under which every document is past the history limit.
fn trim_everything() -> SyncLimits {
    SyncLimits {
        history_bytes: 0,
        ..SyncLimits::default()
    }
}

#[test]
fn a_document_past_the_history_limit_is_trimmed_to_what_every_replica_holds() {
    let (mut a, mut transport, id, pushed) = pushed_then_edited();
    transport.floors.insert(id, pushed);
    let before = a.get(id).unwrap();
    let report = a.sync_with(&mut transport, trim_everything()).unwrap();
    assert_eq!(report.trimmed, [id]);
    assert_eq!(report.pushed, [id]);
    // Its state is kept, and what was pushed is the trimmed document
    assert_eq!(a.get(id).unwrap(), before);
    assert!(is_shallow(&a.snapshot(id)));
    assert!(is_shallow(&transport.items[&id].0));
    // Trimmed as far as it was, it isn't trimmed again
    a.put(Change::update(id).set("priority", "P3")).unwrap();
    let report = a.sync_with(&mut transport, trim_everything()).unwrap();
    assert_eq!(report.trimmed.len(), 0);
    assert_eq!(report.pushed, [id]);
}

#[test]
fn a_document_isnt_trimmed_where_the_transport_cant_tell_how_far() {
    let (mut a, mut transport, id, _) = pushed_then_edited();
    let report = a.sync_with(&mut transport, trim_everything()).unwrap();
    assert_eq!(report.trimmed.len(), 0);
    assert_eq!(report.pushed, [id]);
    assert!(!is_shallow(&a.snapshot(id)));
}

#[test]
fn a_floor_holding_none_of_this_replicas_changes_trims_nothing() {
    let (mut a, mut transport, id, _) = pushed_then_edited();
    let mut other = loro::VersionVector::new();
    other.insert(0xdead, 7);
    transport.floors.insert(id, Version(other));
    let report = a.sync_with(&mut transport, trim_everything()).unwrap();
    assert_eq!(report.trimmed.len(), 0);
    assert!(!is_shallow(&a.snapshot(id)));
}

#[test]
fn a_floor_past_this_replicas_version_trims_no_further_than_it() {
    let (mut a, mut transport, id, _) = pushed_then_edited();
    let ours = version_in(&a, id);
    let mut beyond = ours.0.clone();
    for counter in beyond.values_mut() {
        *counter += 100;
    }
    beyond.insert(0xbeef, 3);
    transport.floors.insert(id, Version(beyond));
    let report = a.sync_with(&mut transport, trim_everything()).unwrap();
    assert_eq!(report.trimmed, [id]);
    let doc = LoroDoc::new();
    doc.import(&a.snapshot(id)).unwrap();
    assert_eq!(doc.shallow_since_frontiers(), doc.vv_to_frontiers(&ours.0));
}

#[test]
fn a_floor_before_an_earlier_trim_trims_nothing_more() {
    let (mut a, mut transport, id, pushed) = pushed_then_edited();
    transport.floors.insert(id, version_in(&a, id));
    a.sync_with(&mut transport, trim_everything()).unwrap();
    // A replica recorded since holds less than the trim kept: the trim stays where it is
    transport.floors.insert(id, pushed);
    a.put(Change::update(id).set("priority", "P3")).unwrap();
    let report = a.sync_with(&mut transport, trim_everything()).unwrap();
    assert_eq!(report.trimmed.len(), 0);
    assert_eq!(report.pushed, [id]);
}

#[test]
fn a_trim_asked_for_is_done_at_the_next_sync_whatever_the_size_and_then_forgotten() {
    let (mut a, _, id) = item_with_history(20);
    let mut transport = MemoryTransport::default();
    a.sync(&mut transport).unwrap();
    // Nothing new to push: only the request makes the sync look at it
    transport.floors.insert(id, version_in(&a, id));
    a.trim(id);
    let report = a.sync(&mut transport).unwrap();
    assert_eq!(report.trimmed, [id]);
    assert_eq!(report.pushed, [id]);
    assert!(a.trim_requests.is_empty());
    // Asked for where the transport can't tell, it's forgotten too
    let (mut b, _, other) = item_with_history(1);
    let mut transport = MemoryTransport::default();
    b.trim(other);
    let report = b.sync(&mut transport).unwrap();
    assert_eq!(report.trimmed.len(), 0);
    assert!(b.trim_requests.is_empty());
}

#[test]
fn a_store_the_transport_fails_fails_the_sync() {
    let mut transport = MemoryTransport {
        store_fails: true,
        ..MemoryTransport::default()
    };
    let mut a = store();
    task(&mut a, "T");
    assert!(matches!(
        a.sync(&mut transport),
        Err(Error::Transport(TransportError::Io(_)))
    ));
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
