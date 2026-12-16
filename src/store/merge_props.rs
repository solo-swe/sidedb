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
}
