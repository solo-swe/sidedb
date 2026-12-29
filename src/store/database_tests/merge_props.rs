//! The merge's properties (AGENTS.md): replicas that edited one item each in their own way, then exchanged their
//! documents in any order, all end with the same item; merging a document again changes nothing; and each replica's
//! index agrees with its documents after every merge. Changes are generated over every field type, links, delete and
//! restore. In-memory stores, documents passed by hand: no transport.

use proptest::prelude::*;
use proptest::test_runner::RngSeed;

use crate::schema::Schema;
use crate::store::Store;
use crate::store::health::database_tests::assert_index_is_as_rebuilt;
use crate::{
    Aggregate, Change, ClashQuery, Direction, FieldType, HistoryQuery, Item, ItemId, KindSchema,
    LinkId, Query, Scalar, Value,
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
    if let Some(change) = change_of(&item, targets, edit) {
        store.put(change).unwrap();
    }
}

/// The edit as a change to `item`; `None` for the removal of a link it doesn't have.
fn change_of(item: &Item, targets: &[ItemId], edit: &Edit) -> Option<Change> {
    let change = Change::update(item.id());
    Some(match edit {
        Edit::Set(field, value) => change.set(*field, STATUSES[*value]),
        Edit::Unset(field) => change.unset(*field),
        Edit::InsertText { at, text } => {
            change.insert_text("description", position(*at, text_len(item)), text.clone())
        }
        Edit::DeleteText { at, len } => {
            let total = text_len(item);
            let from = position(*at, total);
            change.delete_text("description", from, (*len).min(total - from))
        }
        Edit::Push(n) => change.push("notes", *n),
        Edit::Increment(by) => change.increment("votes", f64::from(*by)),
        Edit::Link(target) => change.link("depends_on", targets[*target]),
        Edit::Unlink(n) => {
            let links: Vec<LinkId> = item.links().map(|(link, _)| link).collect();
            change.unlink(*links.get(*n)?)
        }
        Edit::Delete => change.delete(),
        Edit::Restore => change.restore(),
    })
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

/// The scalar fields the replicas' edits, each made apart from the others', leave clashing: worked out from the edits
/// alone. A replica's side is its last write, and a field set to the value it has isn't written.
fn clashing_fields(edits: &[Vec<Edit>]) -> Vec<&'static str> {
    [("status", Some(0)), ("title", None)]
        .into_iter()
        .filter(|(field, start)| {
            let sides: Vec<Option<usize>> = edits
                .iter()
                .filter_map(|edits| {
                    let mut value = *start;
                    let mut wrote = false;
                    for edit in edits {
                        let written = match edit {
                            Edit::Set(f, v) if f == field => Some(*v),
                            Edit::Unset(f) if f == field => None,
                            _ => continue,
                        };
                        wrote |= written.is_none() || written != value;
                        value = written;
                    }
                    wrote.then_some(value)
                })
                .collect();
            sides.windows(2).any(|pair| pair[0] != pair[1])
        })
        .map(|(field, _)| field)
        .collect()
}

/// Edits for three replicas, and for each replica the order it merges the others' documents in
fn case() -> impl Strategy<Value = (Vec<Vec<Edit>>, Vec<Vec<usize>>)> {
    let edits = prop::collection::vec(prop::collection::vec(edit(), 0..8), 3);
    let orders = prop::collection::vec(Just(vec![0, 1, 2]).prop_shuffle(), 3);
    (edits, orders)
}

/// 16 cases in the integration suite, to stay within its budget, and the same ones each run: a check that fails, fails for
/// what changed. `PROPTEST_CASES` asks for more, drawn anew each run (`cargo make proptest` runs 4,096).
fn config() -> ProptestConfig {
    let config = ProptestConfig::default();
    if std::env::var_os("PROPTEST_CASES").is_some() {
        config
    } else {
        ProptestConfig {
            cases: 16,
            rng_seed: RngSeed::Fixed(16),
            ..config
        }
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
        let clashes = clashing_fields(&edits);
        let documents: Vec<Vec<u8>> = stores.iter().map(|s| s.snapshot(id)).collect();
        for (n, (store, order)) in stores.iter_mut().zip(&orders).enumerate() {
            for &from in order.iter().filter(|&&from| from != n) {
                store.merge(id, &documents[from]).unwrap().unwrap();
                assert_index_agrees(store, id, &targets);
            }
        }
        let first = stores[0].get(id).unwrap();
        // The same clashes, whatever order they came in: those the edits made
        let listed = stores[0].clashes(&ClashQuery::new()).unwrap().entries;
        let fields: Vec<&str> = listed.iter().map(|clash| clash.field.as_str()).collect();
        let deleted = first.as_ref().is_some_and(Item::is_deleted);
        prop_assert_eq!(fields, if deleted { vec![] } else { clashes });
        for store in &stores[1..] {
            prop_assert_eq!(&store.get(id).unwrap(), &first);
            prop_assert_eq!(&store.clashes(&ClashQuery::new()).unwrap().entries, &listed);
        }
        stores.iter().for_each(assert_index_is_as_rebuilt);

        // A document merged again changes nothing
        let store = &mut stores[0];
        for document in &documents {
            store.merge(id, document).unwrap().unwrap();
            prop_assert_eq!(&store.get(id).unwrap(), &first);
            prop_assert_eq!(&store.clashes(&ClashQuery::new()).unwrap().entries, &listed);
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
    fn replicas_at_two_versions_converge_and_lose_no_edit(actions in versions_case()) {
        replicas_at_two_versions(&actions)?;
    }

    #[test]
    fn a_revert_with_concurrent_edits_converges((before, at, after, whole) in revert_case()) {
        reverted_while_others_edit(&before, at, &after, whole)?;
    }

    #[test]
    fn a_late_update_gives_what_the_same_write_on_another_replica_would(
        before in prop::collection::vec(edit(), 0..4),
        meanwhile in prop::collection::vec(edit(), 0..6),
        late in edit(),
    ) {
        written_late_and_apart(&before, &meanwhile, &late)?;
    }

    #[test]
    fn aggregates_converge_and_equal_a_rebuild((edits, order) in aggregates_case()) {
        aggregates_after_edits_apart(&edits, &order)?;
    }
}

// Aggregates (ADR-008): two replicas share two sprints and three tasks, change the tasks apart (their status, points
// and links, a delete, a restore), then exchange documents in any order. Both end with the same totals, and those are
// what a store built from the documents alone sums: a change made on both sides counts once.

fn aggregates_schema() -> Schema {
    Schema::new()
        .kind(
            "task",
            KindSchema::new()
                .field("status", FieldType::Scalar)
                .field("points", FieldType::Scalar)
                .link("in", ["sprint"]),
        )
        .kind(
            "sprint",
            KindSchema::new()
                .aggregate("tasks", Aggregate::count("task", "in"))
                .aggregate(
                    "done",
                    Aggregate::count("task", "in")
                        .when("has(item.fields.status) && item.fields.status == 'done'"),
                )
                .aggregate("points", Aggregate::sum("task", "in", "item.fields.points")),
        )
}

/// One edit of a task: which task, and what
#[derive(Debug, Clone)]
enum TaskEdit {
    Status(usize, usize),
    Points(usize, i64),
    Link(usize, usize),
    /// Removes the task's n-th link, as the replica sees them, when it has one
    Unlink(usize, usize),
    Delete(usize),
    Restore(usize),
}

fn task_edit() -> impl Strategy<Value = TaskEdit> {
    prop_oneof![
        (0..3_usize, 0..STATUSES.len()).prop_map(|(t, s)| TaskEdit::Status(t, s)),
        (0..3_usize, -5..5_i64).prop_map(|(t, p)| TaskEdit::Points(t, p)),
        (0..3_usize, 0..2_usize).prop_map(|(t, s)| TaskEdit::Link(t, s)),
        (0..3_usize, 0..3_usize).prop_map(|(t, n)| TaskEdit::Unlink(t, n)),
        (0..3_usize).prop_map(TaskEdit::Delete),
        (0..3_usize).prop_map(TaskEdit::Restore),
    ]
}

/// Each replica's edits, and the order the tasks' documents are exchanged in. Few edits each, for the unit suite's
/// second: `cargo make proptest`'s 4,096 cases make up the variety
fn aggregates_case() -> impl Strategy<Value = (Vec<Vec<TaskEdit>>, Vec<usize>)> {
    (
        prop::collection::vec(prop::collection::vec(task_edit(), 0..5), 2),
        Just(vec![0, 1, 2]).prop_shuffle(),
    )
}

/// Every item's derived fields, the sprints' totals among them
fn aggregates_of(store: &Store) -> Vec<(ItemId, std::collections::BTreeMap<String, Scalar>)> {
    store
        .query(&Query::all().with_deleted())
        .unwrap()
        .into_iter()
        .map(|id| (id, store.derived(id).unwrap()))
        .collect()
}

fn aggregates_after_edits_apart(
    edits: &[Vec<TaskEdit>],
    order: &[usize],
) -> Result<(), TestCaseError> {
    let mut first = Store::in_memory(aggregates_schema()).unwrap();
    let sprints = [(); 2].map(|()| first.put(Change::create("sprint")).unwrap());
    let tasks = [(); 3].map(|()| {
        first
            .put(
                Change::create("task")
                    .set("points", 1)
                    .link("in", sprints[0]),
            )
            .unwrap()
    });
    let mut second = Store::in_memory(aggregates_schema()).unwrap();
    for id in sprints.iter().chain(&tasks) {
        second.merge(*id, &first.snapshot(*id)).unwrap().unwrap();
    }
    let mut stores = [first, second];
    for (store, edits) in stores.iter_mut().zip(edits) {
        for edit in edits {
            let change = match edit {
                TaskEdit::Status(t, s) => Change::update(tasks[*t]).set("status", STATUSES[*s]),
                TaskEdit::Points(t, p) => Change::update(tasks[*t]).set("points", *p),
                TaskEdit::Link(t, s) => Change::update(tasks[*t]).link("in", sprints[*s]),
                TaskEdit::Unlink(t, n) => {
                    let item = store.get(tasks[*t]).unwrap().unwrap();
                    let Some((link, _)) = item.links().nth(*n) else {
                        continue;
                    };
                    Change::update(tasks[*t]).unlink(link)
                }
                TaskEdit::Delete(t) => Change::update(tasks[*t]).delete(),
                TaskEdit::Restore(t) => Change::update(tasks[*t]).restore(),
            };
            store.put(change).unwrap();
        }
    }
    for &t in order {
        exchange(&mut stores, tasks[t]);
    }
    let kept = aggregates_of(&stores[0]);
    prop_assert_eq!(&aggregates_of(&stores[1]), &kept);
    stores.iter().for_each(assert_index_is_as_rebuilt);
    // What a store built from the documents alone derives
    let mut rebuilt = Store::in_memory(aggregates_schema()).unwrap();
    for id in sprints.iter().chain(&tasks) {
        rebuilt
            .merge(*id, &stores[0].snapshot(*id))
            .unwrap()
            .unwrap();
    }
    prop_assert_eq!(&aggregates_of(&rebuilt), &kept);
    Ok(())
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

    let history = stores[0].history(id, &HistoryQuery::new());
    let commits = history.unwrap().unwrap().revisions.entries;
    let commit = at.get(&commits).id;
    let doc = loro::LoroDoc::new();
    doc.import(&stores[0].snapshot(id)).unwrap();
    let past_doc = super::revert::past_of(doc, id, commit).unwrap();
    let past = Item::read(id, &past_doc).unwrap();

    for (store, edits) in stores[1..].iter_mut().zip(after) {
        for edit in edits {
            apply(store, id, &targets, edit);
        }
    }
    if whole {
        let state =
            crate::sync::PastState::from_documents("c", vec![(id, past_doc, past.clone())], vec![]);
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
        assert_index_is_as_rebuilt(store);
    }
    Ok(())
}

// A late update (ADR-016): made from the version the item had before other writes, on the replica that has them all.
// Beside it, the same change on a replica that has none of them, whose document the first then merges.

/// What the item holds, whatever peers wrote it: characters and entries put in one place apart come in their peers'
/// order, which are drawn at random, so a text and a list are here without theirs; and each link by its target.
fn content(item: &Item) -> (Vec<(String, String)>, Vec<ItemId>) {
    let fields = item.fields().map(|(field, value)| {
        let mut parts: Vec<String> = match value {
            Value::Text(text) => text.chars().map(String::from).collect(),
            Value::List(entries) => entries.iter().map(|e| format!("{e:?}")).collect(),
            Value::Scalar(_) | Value::Counter(_) => vec![format!("{value:?}")],
        };
        parts.sort();
        (field.to_owned(), parts.join(" "))
    });
    let mut targets: Vec<ItemId> = item.links().map(|(_, link)| link.target).collect();
    targets.sort();
    (fields.collect(), targets)
}

fn written_late_and_apart(
    before: &[Edit],
    meanwhile: &[Edit],
    late: &Edit,
) -> Result<(), TestCaseError> {
    let targets = [ItemId::generate(), ItemId::generate()];
    let (mut stores, id) = replicas(1);
    let store = &mut stores[0];
    for edit in before {
        apply(store, id, &targets, edit);
    }
    let read = store.get(id).unwrap().unwrap();
    let mut apart = Store::in_memory(schema()).unwrap();
    apart.merge(id, &store.snapshot(id)).unwrap().unwrap();
    for edit in meanwhile {
        apply(store, id, &targets, edit);
    }
    let mut merged = Store::in_memory(schema()).unwrap();
    merged.merge(id, &store.snapshot(id)).unwrap().unwrap();

    let Some(change) = change_of(&read, &targets, late) else {
        return Ok(());
    };
    apart.put(change.clone()).unwrap();
    merged.merge(id, &apart.snapshot(id)).unwrap().unwrap();
    let there = merged.get(id).unwrap().unwrap();
    let doc = loro::LoroDoc::new();
    doc.import(&merged.snapshot(id)).unwrap();
    let kind = schema();
    let clashes = crate::clash::unsettled(&doc, &there, kind.get(there.kind())).unwrap();

    let was = store.snapshot(id);
    match store.update(id, read.version(), &change) {
        Ok(_) => {
            prop_assert_eq!(&clashes, &[]);
            let here = store.get(id).unwrap().unwrap();
            prop_assert_eq!(content(&here), content(&there));
            assert_index_agrees(store, id, &targets);
            assert_index_is_as_rebuilt(store);
        }
        Err(crate::Error::Conflict {
            clashes: refused, ..
        }) => {
            let fields = |clashes: &[crate::Clash]| -> Vec<String> {
                clashes.iter().map(|clash| clash.field.clone()).collect()
            };
            prop_assert_eq!(fields(&refused), fields(&clashes));
            prop_assert_eq!(store.snapshot(id), was);
        }
        Err(other) => return Err(TestCaseError::fail(other.to_string())),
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

// Schema versions (ADR-004): one replica keeps version 1 of the application, where a task has one `owner`; two run
// version 2, whose lens makes `owner` a list and adds `priority`. They edit and merge in any order, then exchange
// documents; each reads the item at its own version, and nothing is ever rewritten.

const OWNERS: [&str; 3] = ["ada", "bob", "cy"];

fn old_schema() -> Schema {
    Schema::new().kind(
        "task",
        KindSchema::new()
            .field("title", FieldType::Scalar)
            .field("owner", FieldType::Scalar)
            .field("description", FieldType::Text)
            .index("owner"),
    )
}

fn new_schema() -> Schema {
    old_schema().lens(
        crate::Lens::new()
            .convert_field(
                "task",
                "owner",
                FieldType::List,
                crate::Mapping::Wrap,
                crate::Mapping::Head,
            )
            .add_field("task", "priority", FieldType::Scalar, None),
    )
}

/// An edit at either version: an owner (one at version 1, a list of one at version 2), `priority` (replica 1 only, so
/// its last value is known), the title and the text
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

fn versions_case() -> impl Strategy<Value = Vec<Action>> {
    let action = prop_oneof![
        4 => (0..3_usize, versioned_edit()).prop_map(|(n, edit)| Action::Edit(n, edit)),
        4 => (0..3_usize, 0..3_usize).prop_map(|(into, from)| Action::Merge { into, from }),
        1 => (0..OWNERS.len()).prop_map(Action::SharedFile),
    ];
    prop::collection::vec(action, 0..16)
}

/// Applies `edit` as replica `n` may: only an edit its version knows, and `priority` only on replica 1. Whether it was
/// written: every item is writable at every version.
fn apply_versioned(store: &mut Store, n: usize, id: ItemId, edit: &VersionedEdit) -> bool {
    let change = Change::update(id);
    let change = match (n, edit) {
        (0, VersionedEdit::Owner(owner)) => change.set("owner", OWNERS[*owner]),
        (_, VersionedEdit::Owner(owner)) => change.push("owner", OWNERS[*owner]),
        (1, VersionedEdit::Priority(p)) => change.set("priority", i64::try_from(*p).unwrap()),
        (_, VersionedEdit::Title(t)) => change.set("title", STATUSES[*t]),
        (_, VersionedEdit::Text(text)) => change.insert_text("description", 0, text.clone()),
        _ => return false,
    };
    store.put(change).unwrap();
    true
}

/// The old application writes `owner` in the shared file; then version 2 opens it again and reads it at its own
/// version, before any merge: the store opened again.
fn written_in_shared_file(shared: &str, id: ItemId, owner: &str) -> Result<Store, TestCaseError> {
    let mut old_app = Store::open_database(shared, old_schema()).unwrap();
    old_app.put(Change::update(id).set("owner", owner)).unwrap();
    drop(old_app);
    let reopened = Store::open_database(shared, new_schema()).unwrap();
    let item = reopened.get(id).unwrap().unwrap();
    // Its list starts with that owner: the list as it was, when it started with it already (an old write of the same
    // owner changes nothing the old version sees), or that owner alone
    let Some(Value::List(owners)) = item.field("owner") else {
        return Err(TestCaseError::fail("owner is no list"));
    };
    prop_assert_eq!(owners.first(), Some(&Scalar::from(owner)));
    Ok(reopened)
}

fn replicas_at_two_versions(actions: &[Action]) -> Result<(), TestCaseError> {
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
            Store::open_database(&shared, new_schema()).unwrap()
        } else {
            Store::in_memory(new_schema()).unwrap()
        };
        store.merge(id, &stores[0].snapshot(id)).unwrap().unwrap();
        stores.push(store);
    }
    // What each property expects: the old replica's last owner while it alone writes one, and replica 1's last
    // priority. Once another replica writes an owner too, they race by Lamport time: either may win
    let mut owner = Some(OWNERS[0]);
    let mut priority = None;
    for action in actions {
        match action {
            Action::SharedFile(o) => {
                stores[1] = written_in_shared_file(&shared, id, OWNERS[*o])?;
                owner = None;
            }
            Action::Edit(n, edit) => {
                if !apply_versioned(&mut stores[*n], *n, id, edit) {
                    continue;
                }
                match (n, edit) {
                    (0, VersionedEdit::Owner(o)) if owner.is_some() => owner = Some(OWNERS[*o]),
                    (_, VersionedEdit::Owner(_)) => owner = None,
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
    // Then every replica merges every other's document: a merge writes nothing, so one round brings them level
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
    prop_assert!(versions.windows(2).all(|pair| pair[0] == pair[1]));

    // The two new replicas read the same item; the old one the same at its version: its owner is the list's first
    let old = stores[0].get(id).unwrap().unwrap();
    let new = stores[1].get(id).unwrap().unwrap();
    prop_assert_eq!(&stores[2].get(id).unwrap().unwrap(), &new);
    for field in ["title", "description"] {
        prop_assert_eq!(old.field(field), new.field(field));
    }
    let held = match old.field("owner") {
        Some(Value::Scalar(scalar)) => Some(scalar.clone()),
        _ => None,
    };
    let first = match new.field("owner") {
        Some(Value::List(list)) => list.first().cloned(),
        _ => None,
    };
    prop_assert_eq!(&first, &held);
    // No edit is lost: the old replica's last owner while it alone wrote one; replica 1's last priority, which the old
    // version carries as a field it doesn't know
    if let Some(owner) = owner {
        prop_assert_eq!(held, Some(Scalar::from(owner)));
    }
    let priority = priority.map(|p| Value::Scalar(Scalar::from(p)));
    prop_assert_eq!(new.field("priority"), priority.as_ref());
    prop_assert_eq!(old.field("priority"), priority.as_ref());
    // Every replica writes the item, at its own version
    prop_assert!(stores[0].put(Change::update(id).set("title", "x")).is_ok());
    stores.iter().for_each(assert_index_is_as_rebuilt);
    Ok(())
}
