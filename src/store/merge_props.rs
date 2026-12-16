//! The merge's properties (AGENTS.md): replicas that edited one item each in their own way, then exchanged their
//! documents in any order, all end with the same item; merging a document again changes nothing; and each replica's
//! index agrees with its documents after every merge. Changes are generated over every field type, links, delete and
//! restore. In-memory stores, documents passed by hand: no transport.

use proptest::prelude::*;

use crate::{
    Change, Direction, FieldType, Item, ItemId, KindSchema, LinkId, Query, Scalar, Schema, Store,
    Value,
};

const STATUSES: [&str; 3] = ["todo", "doing", "done"];

fn schema() -> Schema {
    Schema::new().kind(
        "task",
        KindSchema::new()
            .field("status", FieldType::Scalar)
            .field("title", FieldType::Scalar)
            .field("description", FieldType::Text)
            .field("notes", FieldType::List)
            .field("votes", FieldType::Counter)
            .index("status")
            .index("votes")
            .search("description")
            .link("depends_on", ["task"]),
    )
}

/// One edit a replica makes. Text positions are fractions of the text's length then, so every edit applies.
#[derive(Debug, Clone)]
enum Edit {
    Set(&'static str, usize),
    Unset(&'static str),
    InsertText {
        at: f64,
        text: String,
    },
    DeleteText {
        at: f64,
        len: usize,
    },
    Push(i64),
    Increment(i8),
    Link(usize),
    /// Removes the replica's n-th link, as it sees them, when it has one
    Unlink(usize),
    Delete,
    Restore,
}

fn edit() -> impl Strategy<Value = Edit> {
    let field = prop_oneof![Just("status"), Just("title")];
    prop_oneof![
        (field.clone(), 0..STATUSES.len()).prop_map(|(f, v)| Edit::Set(f, v)),
        field.prop_map(Edit::Unset),
        (0.0..=1.0, "[a-z ]{1,4}").prop_map(|(at, text)| Edit::InsertText { at, text }),
        (0.0..=1.0, 1..4_usize).prop_map(|(at, len)| Edit::DeleteText { at, len }),
        (0..100_i64).prop_map(Edit::Push),
        any::<i8>().prop_map(Edit::Increment),
        (0..2_usize).prop_map(Edit::Link),
        (0..3_usize).prop_map(Edit::Unlink),
        Just(Edit::Delete),
        Just(Edit::Restore),
    ]
}

fn text_len(item: &Item) -> usize {
    match item.field("description") {
        Some(Value::Text(text)) => text.chars().count(),
        _ => 0,
    }
}

/// `at` of `len`, as a position from 0 to `len`; the cast is of a fraction of `len`, so within it
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss,
    reason = "a fraction of a text's length, from 0 to the length"
)]
fn position(at: f64, len: usize) -> usize {
    ((at * len as f64) as usize).min(len)
}

fn apply(store: &mut Store, id: ItemId, targets: &[ItemId], edit: &Edit) {
    let item = store.get(id).unwrap().unwrap();
    let change = Change::update(id);
    let change = match edit {
        Edit::Set(field, value) => change.set(*field, STATUSES[*value]),
        Edit::Unset(field) => change.unset(*field),
        Edit::InsertText { at, text } => {
            change.insert_text("description", position(*at, text_len(&item)), text.clone())
        }
        Edit::DeleteText { at, len } => {
            let total = text_len(&item);
            let from = position(*at, total);
            change.delete_text("description", from, (*len).min(total - from))
        }
        Edit::Push(n) => change.push("notes", *n),
        Edit::Increment(by) => change.increment("votes", f64::from(*by)),
        Edit::Link(target) => change.link("depends_on", targets[*target]),
        Edit::Unlink(n) => {
            let links: Vec<LinkId> = item.links().map(|(link, _)| link).collect();
            match links.get(*n) {
                Some(link) => change.unlink(*link),
                None => return,
            }
        }
        Edit::Delete => change.delete(),
        Edit::Restore => change.restore(),
    };
    store.put(change).unwrap();
}

/// The index's answers for the item agree with its document: its status, its votes, its links and its tombstone.
fn assert_index_agrees(store: &Store, id: ItemId, targets: &[ItemId]) {
    let item = store.get(id).unwrap().unwrap();
    let found = |query: Query| store.query(&query.with_deleted()).unwrap().contains(&id);
    for status in STATUSES {
        let holds = item.field("status") == Some(&Value::Scalar(Scalar::from(status)));
        assert_eq!(
            found(Query::kind("task").eq("status", status)),
            holds,
            "status {status}"
        );
    }
    if let Some(Value::Counter(votes)) = item.field("votes") {
        assert!(
            found(Query::kind("task").eq("votes", *votes)),
            "votes {votes}"
        );
    }
    let listed = store.query(&Query::kind("task")).unwrap().contains(&id);
    assert_eq!(listed, !item.is_deleted(), "the tombstone");
    for target in targets {
        let indexed = store
            .links_of(*target, Some("depends_on"), Direction::Incoming)
            .unwrap()
            .len();
        let held = item
            .links()
            .filter(|(_, link)| link.target == *target)
            .count();
        assert_eq!(indexed, held, "links to {target}");
    }
}

/// Replicas that each merged the item's first document, so they share it before they edit
fn replicas(count: usize) -> (Vec<Store>, ItemId) {
    let mut first = Store::in_memory(schema()).unwrap();
    let id = first
        .put(
            Change::create("task")
                .set("status", "todo")
                .set_text("description", "the page signs people in"),
        )
        .unwrap();
    let snapshot = first.snapshot(id);
    let mut stores = vec![first];
    for _ in 1..count {
        let mut store = Store::in_memory(schema()).unwrap();
        store.merge(id, &snapshot).unwrap().unwrap();
        stores.push(store);
    }
    (stores, id)
}

/// Edits for three replicas, and for each replica the order it merges the others' documents in
fn case() -> impl Strategy<Value = (Vec<Vec<Edit>>, Vec<Vec<usize>>)> {
    let edits = prop::collection::vec(prop::collection::vec(edit(), 0..8), 3);
    let orders = prop::collection::vec(Just(vec![0, 1, 2]).prop_shuffle(), 3);
    (edits, orders)
}

/// 64 cases in the unit suite, which stays within its second; `PROPTEST_CASES` asks for more
/// (`cargo make proptest` runs 4,096).
fn config() -> ProptestConfig {
    let config = ProptestConfig::default();
    if std::env::var_os("PROPTEST_CASES").is_some() {
        config
    } else {
        ProptestConfig::with_cases(64)
    }
}

proptest! {
    #![proptest_config(config())]

    #[test]
    fn replicas_converge_whatever_order_they_merge_in((edits, orders) in case()) {
        let targets = [ItemId::generate(), ItemId::generate()];
        let (mut stores, id) = replicas(3);
        for (store, edits) in stores.iter_mut().zip(&edits) {
            for edit in edits {
                apply(store, id, &targets, edit);
            }
            assert_index_agrees(store, id, &targets);
        }
        let documents: Vec<Vec<u8>> = stores.iter().map(|s| s.snapshot(id)).collect();
        for (n, (store, order)) in stores.iter_mut().zip(&orders).enumerate() {
            for &from in order.iter().filter(|&&from| from != n) {
                store.merge(id, &documents[from]).unwrap().unwrap();
                assert_index_agrees(store, id, &targets);
            }
        }
        let first = stores[0].get(id).unwrap();
        for store in &stores[1..] {
            prop_assert_eq!(&store.get(id).unwrap(), &first);
        }

        // A document merged again changes nothing
        let store = &mut stores[0];
        for document in &documents {
            store.merge(id, document).unwrap().unwrap();
            prop_assert_eq!(&store.get(id).unwrap(), &first);
            assert_index_agrees(store, id, &targets);
        }
    }

    #[test]
    fn merging_in_steps_ends_where_merging_at_once_does(edits in prop::collection::vec(prop::collection::vec(edit(), 0..8), 3)) {
        // Replica 0 takes 1's document, then passes the result on to 2, which also has its own
        let targets = [ItemId::generate(), ItemId::generate()];
        let (mut stores, id) = replicas(3);
        for (store, edits) in stores.iter_mut().zip(&edits) {
            for edit in edits {
                apply(store, id, &targets, edit);
            }
        }
        let (one, two) = (stores[1].snapshot(id), stores[2].snapshot(id));
        stores[0].merge(id, &one).unwrap().unwrap();
        let relayed = stores[0].snapshot(id);
        stores[2].merge(id, &relayed).unwrap().unwrap();
        stores[1].merge(id, &relayed).unwrap().unwrap();
        stores[0].merge(id, &two).unwrap().unwrap();
        stores[1].merge(id, &two).unwrap().unwrap();
        let first = stores[0].get(id).unwrap();
        for store in &stores {
            prop_assert_eq!(&store.get(id).unwrap(), &first);
            assert_index_agrees(store, id, &targets);
        }
    }

    #[test]
    fn replicas_at_two_versions_converge_and_lose_no_edit((actions, writable) in versions_case()) {
        replicas_at_two_versions(&actions, writable)?;
    }

    #[test]
    fn a_revert_with_concurrent_edits_converges((before, at, after, whole) in revert_case()) {
        reverted_while_others_edit(&before, at, &after, whole)?;
    }
}

// Going back in time (design §4.5): replicas edit and share an item; replica 0 sets it back to one of its commits
// (alone, or as part of a past state) while the others go on editing; then they exchange documents.

/// Edits before, the commit to go back to, the others' edits during the revert, and whether through a past state
fn revert_case()
-> impl Strategy<Value = (Vec<Vec<Edit>>, prop::sample::Index, Vec<Vec<Edit>>, bool)> {
    (
        prop::collection::vec(prop::collection::vec(edit(), 0..4), 3),
        any::<prop::sample::Index>(),
        prop::collection::vec(prop::collection::vec(edit(), 0..3), 2),
        any::<bool>(),
    )
}

/// The fields that read as something: an empty text, list or zero counter reads as one never written, since a
/// revert can empty a container but not remove it
fn present(item: &Item) -> Vec<(String, Value)> {
    item.fields()
        .filter(|(_, value)| match value {
            Value::Text(text) => !text.is_empty(),
            Value::List(list) => !list.is_empty(),
            Value::Counter(n) => *n != 0.0,
            Value::Scalar(_) => true,
        })
        .map(|(field, value)| (field.to_owned(), value.clone()))
        .collect()
}

fn reverted_while_others_edit(
    before: &[Vec<Edit>],
    at: prop::sample::Index,
    after: &[Vec<Edit>],
    whole: bool,
) -> Result<(), TestCaseError> {
    let targets = [ItemId::generate(), ItemId::generate()];
    let (mut stores, id) = replicas(3);
    for (store, edits) in stores.iter_mut().zip(before) {
        for edit in edits {
            apply(store, id, &targets, edit);
        }
    }
    exchange(&mut stores, id);

    let commits = stores[0].history(id).unwrap().unwrap().commits;
    let commit = at.get(&commits).id;
    let doc = loro::LoroDoc::new();
    doc.import(&stores[0].snapshot(id)).unwrap();
    let past_doc = super::revert::past_of(&doc, id, commit).unwrap();
    let past = Item::read(id, &past_doc).unwrap();

    for (store, edits) in stores[1..].iter_mut().zip(after) {
        for edit in edits {
            apply(store, id, &targets, edit);
        }
    }
    if whole {
        let state = crate::PastState::of("c", vec![(id, past_doc, past.clone())], vec![]);
        stores[0].revert_to(&state, Some(&[id])).unwrap();
    } else {
        stores[0].revert_item(id, commit).unwrap();
    }
    if after.iter().all(Vec::is_empty) {
        let now = stores[0].get(id).unwrap().unwrap();
        prop_assert_eq!(present(&now), present(&past));
        prop_assert_eq!(now.is_deleted(), past.is_deleted());
        prop_assert_eq!(
            now.links().collect::<Vec<_>>(),
            past.links().collect::<Vec<_>>()
        );
    }

    exchange(&mut stores, id);
    let first = stores[0].get(id).unwrap();
    for store in &stores {
        prop_assert_eq!(&store.get(id).unwrap(), &first);
        assert_index_agrees(store, id, &targets);
    }
    Ok(())
}

/// Every replica merges every other's document as it is now, so all hold the same changes after
fn exchange(stores: &mut [Store], id: ItemId) {
    let documents: Vec<Vec<u8>> = stores.iter().map(|s| s.snapshot(id)).collect();
    for (n, store) in stores.iter_mut().enumerate() {
        for (from, document) in documents.iter().enumerate() {
            if from != n {
                store.merge(id, document).unwrap().unwrap();
            }
        }
    }
}

// Migrations (design §2.6): one replica keeps version 1 of the application, where a task has an `owner`; two run
// version 2, which adds `assignee` (its step copies `owner` into it: expand, the old field kept) and `priority`. They
// edit and merge in any order, then go on exchanging documents until no merge changes anything.

const OWNERS: [&str; 3] = ["ada", "bob", "cy"];

fn task_at(version: u32) -> KindSchema {
    let kind = KindSchema::new()
        .field("title", FieldType::Scalar)
        .field("owner", FieldType::Scalar)
        .field("description", FieldType::Text)
        .index("owner")
        .version(version);
    if version < 2 {
        return kind;
    }
    kind.field("assignee", FieldType::Scalar)
        .field("priority", FieldType::Scalar)
        .index("assignee")
}

/// Version 2's step: `assignee` follows `owner`. It copies, never unsets `owner`: an old replica's concurrent write to
/// `owner` could lose to the unset by Lamport time, and the step would never see it
#[derive(Debug)]
struct OwnerToAssignee;

impl crate::Hook for OwnerToAssignee {
    fn version(&self) -> &'static str {
        "1"
    }

    fn derive(&self, _: &Item, _: &[crate::derive::Neighbor]) -> crate::DerivedData {
        crate::DerivedData::new()
    }

    fn migrate(&self, item: &Item, to: u32) -> Option<Change> {
        let Some(Value::Scalar(owner)) = item.field("owner") else {
            return None;
        };
        let current = item.field("assignee");
        (to == 2 && current != item.field("owner"))
            .then(|| Change::update(item.id()).set("assignee", owner.clone()))
    }
}

fn old_schema() -> Schema {
    Schema::new().kind("task", task_at(1))
}

fn new_schema(writable_from_old: bool) -> Schema {
    let kind = task_at(2);
    let kind = if writable_from_old {
        kind.writable_from(1)
    } else {
        kind
    };
    Schema::new().kind("task", kind).hook(OwnerToAssignee)
}

/// An edit at either version: the old replica writes `owner`, the new ones `priority` (replica 1 only, so its last
/// value is known), all of them the title and the text. No edit unsets `owner`: the step copies what `owner` holds when
/// it runs, so an unset after a set it hasn't seen yet would leave `assignee` at an earlier value, as designed
#[derive(Debug, Clone)]
enum VersionedEdit {
    Owner(usize),
    Priority(usize),
    Title(usize),
    Text(String),
}

fn versioned_edit() -> impl Strategy<Value = VersionedEdit> {
    prop_oneof![
        (0..OWNERS.len()).prop_map(VersionedEdit::Owner),
        (0..3_usize).prop_map(VersionedEdit::Priority),
        (0..3_usize).prop_map(VersionedEdit::Title),
        "[a-z]{1,3}".prop_map(VersionedEdit::Text),
    ]
}

/// What one replica does next: edit the item (0 is the old replica), merge another's document into its own, or (for
/// replica 1) let the old application write `owner` in its file, then open it again
#[derive(Debug, Clone)]
enum Action {
    Edit(usize, VersionedEdit),
    Merge { into: usize, from: usize },
    SharedFile(usize),
}

/// Actions in any order, and whether version 2 is writable from 1
fn versions_case() -> impl Strategy<Value = (Vec<Action>, bool)> {
    let action = prop_oneof![
        4 => (0..3_usize, versioned_edit()).prop_map(|(n, edit)| Action::Edit(n, edit)),
        4 => (0..3_usize, 0..3_usize).prop_map(|(into, from)| Action::Merge { into, from }),
        1 => (0..OWNERS.len()).prop_map(Action::SharedFile),
    ];
    (prop::collection::vec(action, 0..16), any::<bool>())
}

/// Applies `edit` as replica `n` may: only an edit its version knows, and `priority` only on replica 1. Whether it was
/// written: the old replica's write to a migrated item is refused unless version 2 is writable from 1.
fn apply_versioned(store: &mut Store, n: usize, id: ItemId, edit: &VersionedEdit) -> bool {
    let change = Change::update(id);
    let change = match (n, edit) {
        (0, VersionedEdit::Owner(owner)) => change.set("owner", OWNERS[*owner]),
        (1, VersionedEdit::Priority(p)) => change.set("priority", i64::try_from(*p).unwrap()),
        (_, VersionedEdit::Title(t)) => change.set("title", STATUSES[*t]),
        (_, VersionedEdit::Text(text)) => change.insert_text("description", 0, text.clone()),
        _ => return false,
    };
    match store.put(change) {
        Ok(_) => true,
        Err(crate::Error::NewerItem { .. }) if n == 0 => false,
        Err(e) => panic!("{e}"),
    }
}

/// The old application writes `owner` in the shared file; then version 2 opens it again, and its steps run on what the
/// old one wrote, before any merge. The store opened again, or `None` when the write was refused.
fn written_in_shared_file(
    shared: &str,
    id: ItemId,
    owner: &str,
    writable: bool,
) -> Result<Option<Store>, TestCaseError> {
    let mut old_app = Store::open_database(shared, old_schema()).unwrap();
    match old_app.put(Change::update(id).set("owner", owner)) {
        Ok(_) => {}
        Err(crate::Error::NewerItem { .. }) if !writable => return Ok(None),
        Err(e) => panic!("{e}"),
    }
    drop(old_app);
    let reopened = Store::open_database(shared, new_schema(writable)).unwrap();
    let item = reopened.get(id).unwrap().unwrap();
    prop_assert_eq!(item.field("assignee"), Some(&Value::Scalar(owner.into())));
    Ok(Some(reopened))
}

fn replicas_at_two_versions(actions: &[Action], writable: bool) -> Result<(), TestCaseError> {
    let mut old = Store::in_memory(old_schema()).unwrap();
    let id = old
        .put(
            Change::create("task")
                .set("owner", OWNERS[0])
                .set_text("description", "d"),
        )
        .unwrap();
    // Replica 1's file is shared with the old application: SQLite's memory, shared by name within the process
    let shared = format!(
        "file:sidedb-props-{}?mode=memory&cache=shared",
        ItemId::generate()
    );
    let mut stores = vec![old];
    for n in 1..3 {
        let mut store = if n == 1 {
            Store::open_database(&shared, new_schema(writable)).unwrap()
        } else {
            Store::in_memory(new_schema(writable)).unwrap()
        };
        store.merge(id, &stores[0].snapshot(id)).unwrap().unwrap();
        stores.push(store);
    }
    // What each property expects: the old replica's last owner, and replica 1's last priority. Once the old
    // application also wrote in replica 1's file, two old writers' owners race by Lamport time: only that `assignee`
    // follows whichever won is expected then
    let mut owner = OWNERS[0];
    let mut shared_writes = false;
    let mut priority = None;
    for action in actions {
        match action {
            Action::SharedFile(o) => {
                if let Some(reopened) = written_in_shared_file(&shared, id, OWNERS[*o], writable)? {
                    stores[1] = reopened;
                    shared_writes = true;
                }
            }
            Action::Edit(n, edit) => {
                if !apply_versioned(&mut stores[*n], *n, id, edit) {
                    continue;
                }
                match (n, edit) {
                    (0, VersionedEdit::Owner(o)) => owner = OWNERS[*o],
                    (1, VersionedEdit::Priority(p)) => priority = Some(i64::try_from(*p).unwrap()),
                    _ => {}
                }
            }
            Action::Merge { into, from } if into != from => {
                let document = stores[*from].snapshot(id);
                stores[*into].merge(id, &document).unwrap().unwrap();
            }
            Action::Merge { .. } => {}
        }
    }
    // Then every replica merges every other's document until nothing changes: a merge may migrate, which is a change
    // the others don't have yet
    for round in 0.. {
        prop_assert!(round < 5, "still changing after {} rounds", round);
        for into in 0..3 {
            for from in (0..3).filter(|from| *from != into) {
                let document = stores[from].snapshot(id);
                stores[into].merge(id, &document).unwrap().unwrap();
            }
        }
        let versions: Vec<_> = stores
            .iter()
            .map(|s| {
                crate::sync::checked_document(id, &s.snapshot(id))
                    .unwrap()
                    .0
                    .oplog_vv()
            })
            .collect();
        // Every replica holds the same changes: merging again brings nothing, so nothing migrates
        if versions.windows(2).all(|pair| pair[0] == pair[1]) {
            break;
        }
    }

    // They converge
    let item = stores[0].get(id).unwrap().unwrap();
    for store in &stores[1..] {
        prop_assert_eq!(&store.get(id).unwrap().unwrap(), &item);
    }
    prop_assert_eq!(
        (item.schema_version(), item.writable_from()),
        (2, if writable { 1 } else { 2 })
    );
    // No edit the old replica made is lost: its last owner is the assignee, in the new shape
    let scalar = |field: &str| match item.field(field) {
        Some(Value::Scalar(scalar)) => Some(scalar.clone()),
        _ => None,
    };
    if shared_writes {
        prop_assert_eq!(scalar("assignee"), scalar("owner"));
    } else {
        prop_assert_eq!(scalar("owner"), Some(Scalar::from(owner)));
        prop_assert_eq!(scalar("assignee"), Some(Scalar::from(owner)));
    }
    // Every field a new replica wrote is still there, whatever the old one did
    prop_assert_eq!(scalar("priority"), priority.map(Scalar::from));
    // The old application writes the migrated item only when version 2 is writable from 1
    let refused = matches!(
        stores[0].put(Change::update(id).set("title", "x")),
        Err(crate::Error::NewerItem { .. })
    );
    prop_assert_eq!(refused, !writable);
    Ok(())
}
