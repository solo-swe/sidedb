use loro::{ExportMode, Frontiers, LoroDoc};

use super::past_of;
use crate::item::ITEM;
use crate::schema::Schema;
use crate::store::Store;
use crate::store::fake_storage::FakeStorage;
use crate::sync::PastState;
use crate::{
    Change, Error, FieldType, HistoryQuery, Item, ItemId, ItemRevisionId, Kind, KindSchema, Lens,
    Refusal, RefusedItem, RevertReport, Scalar, Value,
};

/// A task kind with a field of each type and a link relation
fn task() -> KindSchema {
    KindSchema::new()
        .field("title", FieldType::Scalar)
        .field("owner", FieldType::Scalar)
        .field("assignee", FieldType::Scalar)
        .field("description", FieldType::Text)
        .field("notes", FieldType::List)
        .field("votes", FieldType::Counter)
        // Derived from the title, so a revert can be seen to derive again
        .derived(
            "summary",
            "has(item.fields.title) ? 'task: ' + item.fields.title : null",
        )
        .link("blocks", Vec::<Kind>::new())
}

fn schema() -> Schema {
    Schema::new().kind("task", task())
}

fn store() -> Store {
    Store::on_fake_storage(schema()).unwrap()
}

/// The item as a revert sets it back: a revert is a write, with a stamp of its own
fn get(store: &Store, id: ItemId) -> Item {
    store.get(id).unwrap().unwrap().without_stamps()
}

fn last_revision(store: &Store, id: ItemId) -> ItemRevisionId {
    store
        .history(id, &HistoryQuery::new())
        .unwrap()
        .unwrap()
        .revisions
        .entries
        .last()
        .unwrap()
        .id
}

fn commit_ids(store: &Store, id: ItemId) -> Vec<ItemRevisionId> {
    store
        .history(id, &HistoryQuery::new())
        .unwrap()
        .unwrap()
        .revisions
        .entries
        .iter()
        .map(|c| c.id)
        .collect()
}

/// The item's document as another replica would hold it
fn document(store: &Store, id: ItemId) -> LoroDoc {
    let doc = LoroDoc::new();
    doc.import(&store.snapshot(id)).unwrap();
    doc
}

/// The past state holding these items of `store` as they are now
fn past(store: &Store, ids: &[ItemId], refused: Vec<RefusedItem>) -> PastState {
    let items = ids
        .iter()
        .map(|id| {
            let doc = document(store, *id);
            let item = Item::read(*id, &doc).unwrap();
            (*id, doc, item)
        })
        .collect();
    PastState::from_documents("abc123", items, refused)
}

fn create(store: &mut Store, title: &str) -> ItemId {
    store
        .put(Change::create("task").set("title", title))
        .unwrap()
}

/// Whether two items read the same, a text, list or counter that's empty counting as absent: a Loro container can't
/// be removed, so one the past didn't have reads empty after a revert
fn assert_same(got: &Item, want: &Item) {
    let present = |item: &Item| -> Vec<(String, Value)> {
        item.fields()
            .filter(|(_, v)| match v {
                Value::Text(t) => !t.is_empty(),
                Value::List(l) => !l.is_empty(),
                Value::Counter(n) => *n != 0.0,
                Value::Scalar(_) => true,
            })
            .map(|(f, v)| (f.to_owned(), v.clone()))
            .collect()
    };
    assert_eq!(present(got), present(want), "{got:?}\n{want:?}");
    assert_eq!(
        (got.id(), got.kind(), got.is_deleted(), got.schema_version()),
        (
            want.id(),
            want.kind(),
            want.is_deleted(),
            want.schema_version()
        )
    );
    assert_eq!(
        got.links().collect::<Vec<_>>(),
        want.links().collect::<Vec<_>>()
    );
}

fn report() -> RevertReport {
    RevertReport::default()
}

fn last_message(store: &Store, id: ItemId) -> Option<String> {
    store
        .history(id, &HistoryQuery::new())
        .unwrap()
        .unwrap()
        .revisions
        .entries
        .last()
        .unwrap()
        .message
        .clone()
}

#[test]
fn every_value_type_is_set_back_to_a_commit() {
    let mut store = store();
    let other = create(&mut store, "other");
    let third = create(&mut store, "third");
    let id = store
        .put(
            Change::create("task")
                .set("title", "Sign-in page")
                .set("owner", "ada")
                .set_text("description", "The page signs people in.")
                .push("notes", "a")
                .push("notes", "b")
                .push("notes", "c")
                .increment("votes", 2.0)
                .link("blocks", other)
                .link("blocks", third),
        )
        .unwrap();
    let then = get(&store, id);
    let at = last_revision(&store, id);
    // One link removed, one kept, one added
    let first_link = then.links().next().unwrap().0;
    store
        .put(
            Change::update(id)
                .set("title", "Log-in page")
                .unset("owner")
                .set("assignee", "bob")
                .insert_text("description", 9, "quickly ")
                .push("notes", "d")
                .increment("votes", 3.5)
                .unlink(first_link)
                .link("blocks", third)
                .delete(),
        )
        .unwrap();

    let got = store.revert_item(id, at).unwrap();
    assert_eq!(
        got,
        RevertReport {
            changed: vec![id],
            ..report()
        }
    );
    assert_eq!(get(&store, id), then);
    assert_eq!(last_message(&store, id), Some(format!("revert to {at}")));
    assert_eq!(
        store.derived(id).unwrap().get("summary"),
        Some(&Scalar::from("task: Sign-in page"))
    );
}

#[test]
fn a_revert_to_the_last_revision_changes_nothing() {
    let mut store = store();
    let id = create(&mut store, "a");
    let commits = commit_ids(&store, id);
    let got = store.revert_item(id, last_revision(&store, id)).unwrap();
    assert_eq!(
        got,
        RevertReport {
            unchanged: vec![id],
            ..report()
        }
    );
    assert_eq!(commit_ids(&store, id), commits);
}

#[test]
fn every_commit_of_an_items_history_can_be_gone_back_to() {
    let mut store = store();
    let id = create(&mut store, "v0");
    let mut states = vec![(last_revision(&store, id), get(&store, id))];
    for n in 1..4 {
        store
            .put(
                Change::update(id)
                    .set("title", format!("v{n}"))
                    .push("notes", format!("n{n}")),
            )
            .unwrap();
        states.push((last_revision(&store, id), get(&store, id)));
    }
    for (commit, state) in states.iter().rev() {
        store.revert_item(id, *commit).unwrap();
        assert_same(&get(&store, id), state);
    }
    // A later commit after going back to the first: the list comes back
    store.revert_item(id, states[3].0).unwrap();
    assert_eq!(get(&store, id), states[3].1);
}

#[test]
fn a_revert_is_undone_by_going_back_to_the_commit_before_it() {
    let mut store = store();
    let id = create(&mut store, "first");
    let first = last_revision(&store, id);
    store
        .put(Change::update(id).set("title", "second").push("notes", "x"))
        .unwrap();
    let before = get(&store, id);
    let before_revert = last_revision(&store, id);
    store.revert_item(id, first).unwrap();
    assert_ne!(get(&store, id), before);
    store.revert_item(id, before_revert).unwrap();
    assert_eq!(get(&store, id), before);
}

#[test]
fn an_unknown_commit_or_item_is_refused_and_nothing_is_written() {
    let mut store = store();
    let id = create(&mut store, "a");
    let real = last_revision(&store, id);
    let unknown = [
        ItemRevisionId {
            peer: real.peer,
            counter: real.counter + 1,
        },
        ItemRevisionId {
            peer: real.peer,
            counter: -1,
        },
        ItemRevisionId {
            peer: real.peer.wrapping_add(1),
            counter: 0,
        },
    ];
    for commit in unknown {
        let err = store.revert_item(id, commit).unwrap_err();
        assert!(
            matches!(err, Error::UnknownRevision { item, revision: c } if item == id && c == commit),
            "{err}"
        );
    }
    let missing = ItemId::generate();
    assert!(matches!(
        store.revert_item(missing, real),
        Err(Error::ItemNotFound(i)) if i == missing
    ));
    assert_eq!(commit_ids(&store, id), [real]);
}

#[test]
fn a_trimmed_item_goes_back_to_each_revision_it_kept_and_to_none_it_dropped() {
    let mut full = store();
    let id = create(&mut full, "v0");
    let mut states = vec![(last_revision(&full, id), get(&full, id))];
    for n in 1..5 {
        full.put(
            Change::update(id)
                .set("title", format!("v{n}"))
                .set_text("description", format!("text {n}"))
                .push("notes", format!("n{n}"))
                .message(format!("write {n}")),
        )
        .unwrap();
        states.push((last_revision(&full, id), get(&full, id)));
    }
    let trimmed_at = Frontiers::from(states[2].0.id());
    let snapshot = document(&full, id)
        .export(ExportMode::shallow_snapshot(&trimmed_at))
        .unwrap();
    let mut store = store();
    store.merge(id, &snapshot).unwrap().unwrap();

    let kept = commit_ids(&store, id);
    assert_eq!(
        kept,
        [states[2].0, states[3].0, states[4].0],
        "the trim's own revision is the oldest kept"
    );
    for (dropped, _) in &states[..2] {
        let err = store.revert_item(id, *dropped).unwrap_err();
        assert!(
            matches!(err, Error::UnknownRevision { item, revision } if item == id && revision == *dropped),
            "{err}"
        );
    }
    assert_eq!(commit_ids(&store, id), kept);

    for (commit, state) in states[2..].iter().rev().chain([&states[4]]) {
        store.revert_item(id, *commit).unwrap();
        assert_same(&get(&store, id), state);
    }
}

#[test]
fn a_trimmed_item_goes_back_to_a_revision_written_apart_from_the_one_the_trim_stopped_at() {
    let (mut a, mut b) = (store(), store());
    let id = create(&mut a, "shared");
    b.merge(id, &a.snapshot(id)).unwrap().unwrap();
    a.put(Change::update(id).set("title", "a's")).unwrap();
    let trimmed_at = Frontiers::from(last_revision(&a, id).id());
    b.put(Change::update(id).set_text("description", "b's"))
        .unwrap();
    let (apart, then) = (last_revision(&b, id), get(&b, id));
    a.merge(id, &b.snapshot(id)).unwrap().unwrap();
    let snapshot = document(&a, id)
        .export(ExportMode::shallow_snapshot(&trimmed_at))
        .unwrap();
    let mut store = store();
    store.merge(id, &snapshot).unwrap().unwrap();
    assert!(commit_ids(&store, id).contains(&apart));

    store.revert_item(id, apart).unwrap();
    assert_same(&get(&store, id), &then);
}

#[test]
fn an_operation_before_the_end_of_the_revision_a_trim_stopped_at_is_unknown() {
    let mut store = store();
    let id = create(&mut store, "before");
    store
        .put(Change::update(id).set("title", "at").push("notes", "n"))
        .unwrap();
    let last = last_revision(&store, id);
    let full = document(&store, id);
    let trimmed = LoroDoc::new();
    trimmed
        .import(
            &full
                .export(ExportMode::shallow_snapshot(&full.oplog_frontiers()))
                .unwrap(),
        )
        .unwrap();
    for counter in 0..last.counter {
        let within = ItemRevisionId { counter, ..last };
        let err = past_of(trimmed.fork(), id, within).unwrap_err();
        assert!(matches!(err, Error::UnknownRevision { .. }), "{err}");
    }
    assert!(past_of(trimmed, id, last).is_ok());
}

#[test]
fn a_concurrent_commit_after_the_one_gone_back_to_is_undone_too() {
    let (mut a, mut b) = (store(), store());
    let id = create(&mut a, "shared");
    b.merge(id, &a.snapshot(id)).unwrap().unwrap();
    a.put(Change::update(id).set("title", "a's")).unwrap();
    let at = last_revision(&a, id);
    let then = get(&a, id);
    b.put(Change::update(id).set_text("description", "b's"))
        .unwrap();
    a.merge(id, &b.snapshot(id)).unwrap().unwrap();
    assert_eq!(
        get(&a, id).field("description"),
        Some(&Value::Text("b's".into()))
    );

    a.revert_item(id, at).unwrap();
    assert_same(&get(&a, id), &then);
}

#[test]
fn a_database_is_set_back_item_by_item() {
    let mut store = store();
    let changed = create(&mut store, "changed");
    let unchanged = create(&mut store, "unchanged");
    let deleted_then = store
        .put(Change::create("task").set("title", "gone").delete())
        .unwrap();
    // Read where the database was: the past state
    let mut elsewhere = self::store();
    let lacking = create(&mut elsewhere, "only in the past");
    let mut past_items = past(&store, &[changed, unchanged, deleted_then], vec![])
        .items
        .into_iter()
        .collect::<Vec<_>>();
    past_items.extend(past(&elsewhere, &[lacking], vec![]).items);
    let past = PastState::from_documents("abc123", past_items, vec![]);
    let then = get(&store, changed);

    store
        .put(Change::update(changed).set("title", "now"))
        .unwrap();
    store.put(Change::update(deleted_then).restore()).unwrap();
    let created_since = create(&mut store, "new");

    let got = store.revert_to(&past, None).unwrap();
    let mut want_changed = vec![changed, deleted_then];
    want_changed.sort();
    assert_eq!(
        got,
        RevertReport {
            changed: want_changed,
            deleted: vec![created_since],
            unchanged: vec![unchanged],
            imported: vec![lacking],
            ..report()
        }
    );
    assert_eq!(get(&store, changed), then);
    assert!(get(&store, deleted_then).is_deleted());
    assert!(get(&store, created_since).is_deleted());
    assert_eq!(get(&store, lacking), get(&elsewhere, lacking));
    assert_eq!(
        last_message(&store, changed),
        Some("revert to abc123".to_owned())
    );
    // Created since and already deleted: nothing to write
    let again = store.revert_to(&past, Some(&[created_since])).unwrap();
    assert_eq!(
        again,
        RevertReport {
            unchanged: vec![created_since],
            ..report()
        }
    );
}

#[test]
fn a_database_is_set_back_to_the_past_state_another_store_reads() {
    let mut store = store();
    let id = create(&mut store, "then");
    let mut elsewhere = self::store();
    elsewhere.merge(id, &store.snapshot(id)).unwrap().unwrap();
    let past = elsewhere.past_state("abc123", vec![]).unwrap();
    store.put(Change::update(id).set("title", "now")).unwrap();
    assert_eq!(store.revert_to(&past, None).unwrap().changed, [id]);
    assert_eq!(
        get(&store, id).field("title"),
        Some(&Value::Scalar("then".into()))
    );
}

#[test]
fn only_the_items_named_are_set_back() {
    let mut store = store();
    let a = create(&mut store, "a");
    let b = create(&mut store, "b");
    let past = past(&store, &[a, b], vec![]);
    store.put(Change::update(a).set("title", "a2")).unwrap();
    store.put(Change::update(b).set("title", "b2")).unwrap();
    let nowhere = ItemId::generate();

    let got = store.revert_to(&past, Some(&[b, nowhere])).unwrap();
    assert_eq!(
        got,
        RevertReport {
            changed: vec![b],
            ..report()
        }
    );
    assert_eq!(
        get(&store, a).field("title"),
        Some(&Value::Scalar("a2".into()))
    );
    assert_eq!(
        get(&store, b).field("title"),
        Some(&Value::Scalar("b".into()))
    );
}

#[test]
fn an_item_the_past_refused_is_left_as_it_is_not_deleted() {
    let mut store = store();
    let refused = create(&mut store, "refused in the past");
    let past = past(
        &store,
        &[],
        vec![RefusedItem {
            item: refused,
            reason: Refusal::Corrupt,
        }],
    );
    let got = store.revert_to(&past, None).unwrap();
    assert_eq!(got, report());
    assert!(!get(&store, refused).is_deleted());
}

/// A document that claims to be `id`, of `kind`, with a title
fn forged(id: ItemId, kind: &str) -> LoroDoc {
    let doc = LoroDoc::new();
    let meta = doc.get_map(ITEM);
    meta.insert("id", id.to_string()).unwrap();
    meta.insert("kind", kind).unwrap();
    doc.commit();
    doc
}

#[test]
fn a_past_document_of_another_kind_or_item_is_refused() {
    let mut store = store();
    let id = create(&mut store, "a task");
    let other_kind = forged(id, "note");
    let lacking = ItemId::generate();
    let claims_another = forged(ItemId::generate(), "task");
    let past = PastState::from_documents(
        "abc123",
        vec![
            (id, other_kind.fork(), Item::read(id, &other_kind).unwrap()),
            (
                lacking,
                claims_another,
                Item::read(id, &forged(id, "task")).unwrap(),
            ),
        ],
        vec![],
    );
    let got = store.revert_to(&past, None).unwrap();
    let mut refused = vec![
        RefusedItem {
            item: id,
            reason: Refusal::WrongItem,
        },
        RefusedItem {
            item: lacking,
            reason: Refusal::WrongItem,
        },
    ];
    refused.sort_by_key(|r| r.item);
    assert_eq!(
        got,
        RevertReport {
            refused,
            ..report()
        }
    );
    assert_eq!(store.get(lacking).unwrap(), None);
}

#[test]
fn an_item_of_an_unknown_kind_is_left_alone() {
    let other_schema = Schema::new()
        .kind("task", task())
        .kind("note", KindSchema::new().field("title", FieldType::Scalar));
    let mut other = Store::on_fake_storage(other_schema).unwrap();
    let note = other.put(Change::create("note").set("title", "n")).unwrap();
    let at = last_revision(&other, note);
    let mut store = store();
    store.merge(note, &other.snapshot(note)).unwrap().unwrap();
    assert_eq!(
        store.revert_item(note, at).unwrap(),
        RevertReport {
            unknown_kind: vec![note],
            ..report()
        }
    );
}

#[test]
fn what_the_schema_doesnt_know_is_kept() {
    let newer_schema = Schema::new().kind(
        "task",
        task()
            .field("extra", FieldType::Scalar)
            .link("follows", Vec::<Kind>::new()),
    );
    let mut newer = Store::on_fake_storage(newer_schema).unwrap();
    let target = ItemId::generate();
    let id = newer
        .put(
            Change::create("task")
                .set("title", "a")
                .link("follows", target),
        )
        .unwrap();
    let at = last_revision(&newer, id);
    let link = get(&newer, id).links().next().unwrap().0;
    newer
        .put(
            Change::update(id)
                .set("title", "b")
                .set("extra", 1)
                .unlink(link),
        )
        .unwrap();
    let mut store = store();
    store.merge(id, &newer.snapshot(id)).unwrap().unwrap();

    let got = store.revert_item(id, at).unwrap();
    assert_eq!(
        got,
        RevertReport {
            changed: vec![id],
            unknown_kept: vec![id],
            ..report()
        }
    );
    let item = get(&store, id);
    assert_eq!(item.field("title"), Some(&Value::Scalar("a".into())));
    assert_eq!(item.field("extra"), Some(&Value::Scalar(Scalar::Int(1))));
    assert_eq!(item.links().count(), 0);
}

#[test]
fn a_past_item_an_older_version_wrote_is_compared_at_the_stores_version() {
    let storage = FakeStorage::default();
    let mut old = storage.open(schema()).unwrap();
    let id = old
        .put(Change::create("task").set("title", "t").set("owner", "ada"))
        .unwrap();
    let at = last_revision(&old, id);
    old.put(Change::update(id).set("owner", "bob")).unwrap();
    // The next version calls the owner an assignee: the same field, by another name
    let newer = schema().lens(
        Lens::new()
            .drop_field("task", "assignee", None)
            .rename_field("task", "owner", "assignee"),
    );
    let mut store = storage.open(newer).unwrap();
    assert_eq!(
        get(&store, id).field("assignee"),
        Some(&Value::Scalar("bob".into()))
    );

    let report = store.revert_item(id, at).unwrap();
    assert_eq!(report.changed, [id]);
    assert_eq!(report.unknown_kept, Vec::<ItemId>::new());
    let item = get(&store, id);
    assert_eq!(item.field("owner"), None);
    assert_eq!(item.field("assignee"), Some(&Value::Scalar("ada".into())));
    assert_eq!(item.schema_version(), store.schema_version());
}

#[test]
fn a_store_opened_to_read_is_never_reverted() {
    let storage = FakeStorage::default();
    let mut writer = storage.open(schema()).unwrap();
    let id = create(&mut writer, "t");
    let at = last_revision(&writer, id);
    let mut store = storage.open_read_only().unwrap();
    assert!(matches!(store.revert_item(id, at), Err(Error::ReadOnly)));
    let past = PastState::from_documents("abc123", vec![], vec![]);
    assert!(matches!(store.revert_to(&past, None), Err(Error::ReadOnly)));
}
