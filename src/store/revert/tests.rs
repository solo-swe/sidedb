use std::path::PathBuf;

use loro::{ExportMode, LoroDoc};

use super::{LIST_DIFF_CELLS, Step, align, list_ops, past_of};
use crate::change::FieldOp;
use crate::derive::{DerivedData, Neighbor};
use crate::item::ITEM;
use crate::{
    Change, CommitId, Error, FieldType, Hook, Item, ItemId, Kind, KindSchema, PastState, Refusal,
    RefusedItem, RevertReport, Scalar, Schema, Store, Value,
};

/// A task kind with a field of each type and a link relation, at `version`
fn task(version: u32) -> KindSchema {
    KindSchema::new()
        .field("title", FieldType::Scalar)
        .field("owner", FieldType::Scalar)
        .field("assignee", FieldType::Scalar)
        .field("description", FieldType::Text)
        .field("notes", FieldType::List)
        .field("votes", FieldType::Counter)
        .derived("summary")
        .link("blocks", Vec::<Kind>::new())
        .version(version)
}

/// Derives `summary` from the title, so a revert can be seen to derive again
#[derive(Debug)]
struct Summary;

impl Hook for Summary {
    fn version(&self) -> &'static str {
        "1"
    }

    fn derive(&self, item: &Item, _: &[Neighbor]) -> DerivedData {
        let mut data = DerivedData::new();
        if let Some(Value::Scalar(Scalar::String(title))) = item.field("title") {
            data = data.field("summary", format!("task: {title}"));
        }
        data
    }
}

fn schema() -> Schema {
    Schema::new().kind("task", task(0)).hook(Summary)
}

fn store() -> Store {
    Store::in_memory(schema()).unwrap()
}

fn get(store: &Store, id: ItemId) -> Item {
    store.get(id).unwrap().unwrap()
}

fn last_commit(store: &Store, id: ItemId) -> CommitId {
    store
        .history(id)
        .unwrap()
        .unwrap()
        .commits
        .last()
        .unwrap()
        .id
}

fn commit_ids(store: &Store, id: ItemId) -> Vec<CommitId> {
    store
        .history(id)
        .unwrap()
        .unwrap()
        .commits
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
    PastState::of("abc123", items, refused)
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
        (
            got.id(),
            got.kind(),
            got.is_deleted(),
            got.schema_version(),
            got.writable_from()
        ),
        (
            want.id(),
            want.kind(),
            want.is_deleted(),
            want.schema_version(),
            want.writable_from()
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
        .history(id)
        .unwrap()
        .unwrap()
        .commits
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
    let at = last_commit(&store, id);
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
fn a_revert_to_the_last_commit_changes_nothing() {
    let mut store = store();
    let id = create(&mut store, "a");
    let commits = commit_ids(&store, id);
    let got = store.revert_item(id, last_commit(&store, id)).unwrap();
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
    let mut states = vec![(last_commit(&store, id), get(&store, id))];
    for n in 1..4 {
        store
            .put(
                Change::update(id)
                    .set("title", format!("v{n}"))
                    .push("notes", format!("n{n}")),
            )
            .unwrap();
        states.push((last_commit(&store, id), get(&store, id)));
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
    let first = last_commit(&store, id);
    store
        .put(Change::update(id).set("title", "second").push("notes", "x"))
        .unwrap();
    let before = get(&store, id);
    let before_revert = last_commit(&store, id);
    store.revert_item(id, first).unwrap();
    assert_ne!(get(&store, id), before);
    store.revert_item(id, before_revert).unwrap();
    assert_eq!(get(&store, id), before);
}

#[test]
fn an_unknown_commit_or_item_is_refused_and_nothing_is_written() {
    let mut store = store();
    let id = create(&mut store, "a");
    let real = last_commit(&store, id);
    let unknown = [
        CommitId {
            peer: real.peer,
            counter: real.counter + 1,
        },
        CommitId {
            peer: real.peer,
            counter: -1,
        },
        CommitId {
            peer: real.peer.wrapping_add(1),
            counter: 0,
        },
    ];
    for commit in unknown {
        let err = store.revert_item(id, commit).unwrap_err();
        assert!(
            matches!(err, Error::UnknownCommit { item, commit: c } if item == id && c == commit),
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
fn a_commit_a_trim_dropped_is_unknown() {
    let mut store = store();
    let id = create(&mut store, "before");
    let dropped = last_commit(&store, id);
    store.put(Change::update(id).set("title", "at")).unwrap();
    let full = document(&store, id);
    let trimmed = LoroDoc::new();
    trimmed
        .import(
            &full
                .export(ExportMode::shallow_snapshot(&full.oplog_frontiers()))
                .unwrap(),
        )
        .unwrap();
    let err = past_of(&trimmed, id, dropped).unwrap_err();
    assert!(matches!(err, Error::UnknownCommit { .. }), "{err}");
    assert!(past_of(&full, id, dropped).is_ok());
}

#[test]
fn a_concurrent_commit_after_the_one_gone_back_to_is_undone_too() {
    let (mut a, mut b) = (store(), store());
    let id = create(&mut a, "shared");
    b.merge(id, &a.snapshot(id)).unwrap().unwrap();
    a.put(Change::update(id).set("title", "a's")).unwrap();
    let at = last_commit(&a, id);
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
    let past = PastState::of("abc123", past_items, vec![]);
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
    let past = PastState::of(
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
fn an_item_a_newer_application_wrote_or_of_an_unknown_kind_is_left_alone() {
    let newer_schema = Schema::new()
        .kind("task", task(2).writable_from(2))
        .kind("note", KindSchema::new().field("title", FieldType::Scalar));
    let mut newer = Store::in_memory(newer_schema).unwrap();
    let task = newer
        .put(Change::create("task").set("title", "v2"))
        .unwrap();
    let note = newer.put(Change::create("note").set("title", "n")).unwrap();
    let at = (last_commit(&newer, task), last_commit(&newer, note));
    let mut store = store();
    for id in [task, note] {
        store.merge(id, &newer.snapshot(id)).unwrap().unwrap();
    }
    assert_eq!(
        store.revert_item(task, at.0).unwrap(),
        RevertReport {
            newer: vec![task],
            ..report()
        }
    );
    assert_eq!(
        store.revert_item(note, at.1).unwrap(),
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
        task(0)
            .field("extra", FieldType::Scalar)
            .link("follows", Vec::<Kind>::new()),
    );
    let mut newer = Store::in_memory(newer_schema).unwrap();
    let target = ItemId::generate();
    let id = newer
        .put(
            Change::create("task")
                .set("title", "a")
                .link("follows", target),
        )
        .unwrap();
    let at = last_commit(&newer, id);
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

/// The hook of the application at version 2: step 2 copies `owner` into `assignee`; `fail` makes it write a field the
/// schema doesn't have
#[derive(Debug)]
struct CopyOwner {
    fail: bool,
}

impl Hook for CopyOwner {
    fn version(&self) -> &'static str {
        "2"
    }

    fn derive(&self, _: &Item, _: &[Neighbor]) -> DerivedData {
        DerivedData::new()
    }

    fn migrate(&self, item: &Item, to: u32) -> Option<Change> {
        if to != 2 {
            return None;
        }
        if self.fail {
            return Some(Change::update(item.id()).set("nope", 1));
        }
        let Some(Value::Scalar(owner)) = item.field("owner") else {
            return None;
        };
        Some(Change::update(item.id()).set("assignee", owner.clone()))
    }
}

fn tempfile() -> PathBuf {
    let dir = std::env::temp_dir().join(format!("sidedb-test-{}", ItemId::generate()));
    std::fs::create_dir_all(&dir).unwrap();
    dir.join("store.db")
}

#[test]
fn a_past_item_at_a_lower_version_is_compared_in_todays_shape() {
    let path = tempfile();
    let (id, at) = {
        let mut old = Store::open(&path, Schema::new().kind("task", task(1))).unwrap();
        let id = old
            .put(Change::create("task").set("title", "t").set("owner", "ada"))
            .unwrap();
        let at = last_commit(&old, id);
        old.put(Change::update(id).set("owner", "bob")).unwrap();
        (id, at)
    };
    let schema = Schema::new()
        .kind("task", task(2))
        .hook(CopyOwner { fail: false });
    let mut store = Store::open(&path, schema).unwrap();
    assert_eq!(
        get(&store, id).field("assignee"),
        Some(&Value::Scalar("bob".into()))
    );

    store.revert_item(id, at).unwrap();
    let item = get(&store, id);
    assert_eq!(item.field("owner"), Some(&Value::Scalar("ada".into())));
    assert_eq!(item.field("assignee"), Some(&Value::Scalar("ada".into())));
    assert_eq!(item.schema_version(), 2);
    drop(store);
    std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
}

#[test]
fn a_failing_step_on_a_past_item_writes_nothing() {
    let path = tempfile();
    let (id, at) = {
        let mut old = Store::open(&path, Schema::new().kind("task", task(1))).unwrap();
        let id = create(&mut old, "t");
        let at = last_commit(&old, id);
        old.put(Change::update(id).set("title", "u")).unwrap();
        (id, at)
    };
    // Opened without the hook, so the open migrates nothing; the revert's steps fail
    let commits = {
        let store = Store::open(&path, Schema::new().kind("task", task(2))).unwrap();
        commit_ids(&store, id)
    };
    let schema = Schema::new()
        .kind("task", task(2))
        .hook(CopyOwner { fail: true });
    // Every item is at version 2 already, so the open has no step to run
    let mut store = Store::open(&path, schema).unwrap();
    let err = store.revert_item(id, at).unwrap_err();
    assert!(matches!(err, Error::MigrationStep { step: 2, .. }), "{err}");
    assert_eq!(commit_ids(&store, id), commits);
    drop(store);
    std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
}

#[test]
fn a_store_opened_to_read_is_never_reverted() {
    let path = tempfile();
    let (id, at) = {
        let mut store = Store::open(&path, schema()).unwrap();
        let id = create(&mut store, "t");
        (id, last_commit(&store, id))
    };
    let mut store = Store::open_read_only(&path).unwrap();
    assert!(matches!(store.revert_item(id, at), Err(Error::ReadOnly)));
    let past = PastState::of("abc123", vec![], vec![]);
    assert!(matches!(store.revert_to(&past, None), Err(Error::ReadOnly)));
    drop(store);
    std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
}

fn s(v: &str) -> Scalar {
    Scalar::from(v)
}

/// The list `ops` make of `current`
fn applied(current: &[Scalar], ops: &[FieldOp]) -> Vec<Scalar> {
    let mut list = current.to_vec();
    for op in ops {
        match op {
            FieldOp::ListInsert(_, at, value) => list.insert(*at, value.clone()),
            FieldOp::ListDelete(_, at) => {
                list.remove(*at);
            }
            other => panic!("not a list op: {other:?}"),
        }
    }
    list
}

#[test]
fn a_list_is_set_back_by_the_fewest_deletes_and_inserts() {
    let cases: [(&[&str], &[&str], usize); 10] = [
        (&[], &[], 0),
        (&["a"], &[], 1),
        (&[], &["a"], 1),
        (&["a", "b", "c"], &["a", "b", "c"], 0),
        (&["a", "b", "c"], &["a", "c"], 1),
        (&["a", "c"], &["a", "b", "c"], 1),
        (&["a", "b"], &["b", "a"], 2),
        (&["x", "a", "y"], &["a"], 2),
        (&["a", "b", "c", "d"], &["d", "c", "b", "a"], 6),
        (&["a", "a", "b"], &["a", "b", "b"], 2),
    ];
    for (past, current, count) in cases {
        let past: Vec<Scalar> = past.iter().copied().map(s).collect();
        let current: Vec<Scalar> = current.iter().copied().map(s).collect();
        let mut ops = Vec::new();
        list_ops("notes", &past, &current, &mut ops);
        assert_eq!(applied(&current, &ops), past, "{past:?} from {current:?}");
        assert_eq!(ops.len(), count, "{past:?} from {current:?}: {ops:?}");
    }
}

#[test]
fn a_list_too_long_to_diff_is_replaced_between_its_common_ends() {
    // Two lists with nothing in common, just past the table's size
    let side = 1 + LIST_DIFF_CELLS.isqrt();
    let int = |n: usize| i64::try_from(n).unwrap();
    let past: Vec<Scalar> = (0..side).map(|n| Scalar::Int(int(n))).collect();
    let current: Vec<Scalar> = (0..side).map(|n| Scalar::Int(-int(n) - 1)).collect();
    let steps = align(&past, &current);
    assert_eq!(steps.len(), 2 * side);
    assert!(steps[..side].iter().all(|s| *s == Step::Delete));
    let mut ops = Vec::new();
    list_ops("notes", &past, &current, &mut ops);
    assert_eq!(applied(&current, &ops), past);
}
