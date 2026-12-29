mod aggregate_tests;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use super::{ChangedItems, ItemChange, targets};
use crate::clock::FakeClock;
use crate::query::Direction;
use crate::schema::Schema;
use crate::store::Store;
use crate::store::fake_storage::FakeStorage;
use crate::store::memory_transport_tests::SharedTransport;
use crate::{
    Change, DerivedData, Error, Event, EventQuery, EventRule, FieldType, HistoryQuery, Item,
    ItemId, KindSchema, Lens, Query, Scalar, SchemaChange, Value,
};

/// How many revisions the item has.
fn revisions(store: &Store, id: ItemId) -> usize {
    let history = store.history(id, &HistoryQuery::new()).unwrap().unwrap();
    history.revisions.entries.len()
}

/// The tasks a task depends on that aren't done and aren't deleted.
const WAITING: &str = "neighbors.filter(n, n.edge.from == item.id && n.edge.rel == 'depends_on' \
    && !n.item.deleted && !(has(n.item.fields.status) && n.item.fields.status == 'done'))";

/// A test kind's rules: a task is ready when every task it depends on is done; it counts the tasks depending on it; a
/// task done is an event. A concurrent write to `status` settles on the status later in the alphabet, as a stand-in
/// for an application's rule.
fn kind() -> KindSchema {
    KindSchema::new()
        .field("status", FieldType::Scalar)
        .link("depends_on", ["task"])
        .derived("ready", format!("size({WAITING}) == 0"))
        .derived("waiting_on", format!("size({WAITING})"))
        .derived(
            "dependents",
            "size(neighbors.filter(n, n.edge.to == item.id && n.edge.rel == 'depends_on'))",
        )
        .event(
            "finished",
            EventRule::new(
                "has(item.fields.status) && item.fields.status == 'done'",
                "1",
            )
            .subject("'status'"),
        )
        .resolve(
            "status",
            "size(values) == 2 ? (values[0] > values[1] ? values[0] : values[1]) : null",
        )
}

fn schema() -> Schema {
    Schema::new().kind("task", kind())
}

fn status(item: &Item) -> Option<&str> {
    match item.field("status") {
        Some(Value::Scalar(Scalar::String(s))) => Some(s),
        _ => None,
    }
}

fn store() -> Store {
    Store::on_fake_storage(schema()).unwrap()
}

fn task(store: &mut Store, status: &str) -> ItemId {
    store
        .put(Change::create("task").set("status", status))
        .unwrap()
}

fn derived(store: &Store, id: ItemId) -> BTreeMap<String, Scalar> {
    store.derived(id).unwrap()
}

fn ready(store: &Store, id: ItemId) -> Option<Scalar> {
    derived(store, id).remove("ready")
}

#[test]
fn an_item_is_derived_when_written() {
    let mut store = store();
    let id = task(&mut store, "todo");
    assert_eq!(
        derived(&store, id),
        BTreeMap::from([
            ("dependents".into(), Scalar::Int(0)),
            // A bool reads back as an integer: the index keeps what a query filters on
            ("ready".into(), Scalar::Int(1)),
            ("waiting_on".into(), Scalar::Int(0)),
        ])
    );
    assert_eq!(derived(&store, ItemId::generate()), BTreeMap::new());
}

#[test]
fn a_change_cant_write_a_derived_field() {
    let mut store = store();
    let id = task(&mut store, "todo");
    let refused = store.put(Change::update(id).set("ready", false));
    assert!(
        matches!(refused, Err(Error::UnknownField { .. })),
        "{refused:?}"
    );
}

#[test]
fn a_field_of_the_kind_wins_over_a_derived_one_of_its_name() {
    let schema = Schema::new().kind("task", kind().field("ready", FieldType::Scalar));
    let mut store = Store::on_fake_storage(schema).unwrap();
    let id = store
        .put(Change::create("task").set("ready", "written"))
        .unwrap();
    assert!(!derived(&store, id).contains_key("ready"));
    assert_eq!(
        store.get(id).unwrap().unwrap().field("ready"),
        Some(&Value::Scalar("written".into()))
    );
}

#[test]
fn a_dependency_done_makes_its_dependent_ready() {
    let mut store = store();
    let dependency = task(&mut store, "todo");
    let dependent = store
        .put(
            Change::create("task")
                .set("status", "todo")
                .link("depends_on", dependency),
        )
        .unwrap();
    assert_eq!(ready(&store, dependent), Some(Scalar::Int(0)));
    assert_eq!(derived(&store, dependency)["dependents"], Scalar::Int(1));

    // Only the dependency is written: its dependent, one link away, is derived again
    store
        .put(Change::update(dependency).set("status", "done"))
        .unwrap();
    assert_eq!(ready(&store, dependent), Some(Scalar::Int(1)));
}

#[test]
fn a_deleted_dependency_is_the_rules_to_judge() {
    let mut store = store();
    let dependency = task(&mut store, "todo");
    let dependent = store
        .put(Change::create("task").link("depends_on", dependency))
        .unwrap();
    store.put(Change::update(dependency).delete()).unwrap();
    assert_eq!(ready(&store, dependent), Some(Scalar::Int(1)));
}

#[test]
fn a_link_removed_derives_its_former_target_again() {
    let mut store = store();
    let dependency = task(&mut store, "todo");
    let dependent = store
        .put(Change::create("task").link("depends_on", dependency))
        .unwrap();
    let link = store
        .links_of(dependent, None, Direction::Outgoing)
        .unwrap()[0]
        .link;
    store.put(Change::update(dependent).unlink(link)).unwrap();
    assert_eq!(derived(&store, dependency)["dependents"], Scalar::Int(0));
    assert_eq!(ready(&store, dependent), Some(Scalar::Int(1)));
}

#[test]
fn a_dependency_not_here_yet_is_left_out() {
    let mut store = store();
    let elsewhere = ItemId::generate();
    let dependent = store
        .put(Change::create("task").link("depends_on", elsewhere))
        .unwrap();
    assert_eq!(ready(&store, dependent), Some(Scalar::Int(1)));
}

/// A store whose schema derives nothing, so the events [`transitions`] writes stay as they are
fn events_store() -> Store {
    Store::on_fake_storage(
        Schema::new().kind("task", KindSchema::new().field("status", FieldType::Scalar)),
    )
    .unwrap()
}

/// Writes the item's events into the index, in place of those it had, as deriving it would: one per entry,
/// `"<time> <kind> <actor>"`.
fn transitions(store: &mut Store, id: ItemId, entries: &[&str]) {
    let events = entries
        .iter()
        .map(|entry| {
            let mut parts = entry.split(' ');
            let (Some(time), Some(kind), Some(actor)) = (parts.next(), parts.next(), parts.next())
            else {
                panic!("{entry}")
            };
            Event::new(time.parse().unwrap(), kind)
                .actor(actor)
                .subject("status")
        })
        .collect();
    let derived = DerivedData {
        fields: BTreeMap::new(),
        events,
    };
    let tx = store.storage.begin().unwrap();
    tx.write_derived(id, None, &derived).unwrap();
    tx.commit().unwrap();
}

#[test]
fn an_items_events_are_replaced_when_it_is_derived_again() {
    let mut store = events_store();
    let (id, other) = (task(&mut store, "todo"), task(&mut store, "todo"));
    transitions(&mut store, other, &["500 todo bob"]);
    transitions(&mut store, id, &["1000 todo ann"]);
    transitions(&mut store, id, &["1000 todo ann", "2000 done ann"]);
    let kinds: Vec<(ItemId, String)> = store
        .events(&EventQuery::new())
        .unwrap()
        .into_iter()
        .map(|(item, e)| (item, e.kind))
        .collect();
    assert_eq!(
        kinds,
        [
            (other, "todo".to_owned()),
            (id, "todo".to_owned()),
            (id, "done".to_owned())
        ]
    );
}

#[test]
fn an_items_events_follow_its_rule_as_it_changes() {
    let mut store = store();
    let id = task(&mut store, "todo");
    assert_eq!(store.events(&EventQuery::new()).unwrap(), []);
    store.put(Change::update(id).set("status", "done")).unwrap();
    assert_eq!(
        store.events(&EventQuery::new()).unwrap(),
        [(id, Event::new(1, "finished").subject("status"))]
    );
    store.put(Change::update(id).set("status", "todo")).unwrap();
    assert_eq!(store.events(&EventQuery::new()).unwrap(), []);
}

#[test]
fn without_a_rule_nothing_is_derived() {
    let mut store = events_store();
    let id = task(&mut store, "done");
    assert_eq!(derived(&store, id), BTreeMap::new());
    assert_eq!(store.events(&EventQuery::new()).unwrap(), []);
    assert_eq!(store.derived(ItemId::generate()).unwrap(), BTreeMap::new());
}

/// Everything a store derived: each item's derived fields, then every event
#[derive(Debug, PartialEq)]
struct DerivedState {
    fields: Vec<(ItemId, BTreeMap<String, Scalar>)>,
    events: Vec<(ItemId, Event)>,
}

fn everything(store: &Store) -> DerivedState {
    let ids = store.query(&Query::all().with_deleted()).unwrap();
    DerivedState {
        fields: ids
            .into_iter()
            .map(|id| (id, store.derived(id).unwrap()))
            .collect(),
        events: store.events(&EventQuery::new()).unwrap(),
    }
}

#[test]
fn two_replicas_derive_the_same() {
    let mut a = store();
    let dependency = task(&mut a, "todo");
    let dependent = a
        .put(Change::create("task").link("depends_on", dependency))
        .unwrap();
    let mut b = store();
    for id in [dependent, dependency] {
        b.merge(id, &a.snapshot(id)).unwrap().unwrap();
    }
    // Each side changes something, then they exchange documents
    b.put(Change::update(dependency).set("status", "done"))
        .unwrap();
    a.put(Change::update(dependent).set("status", "doing"))
        .unwrap();
    for id in [dependency, dependent] {
        let (from_a, from_b) = (a.snapshot(id), b.snapshot(id));
        a.merge(id, &from_b).unwrap().unwrap();
        b.merge(id, &from_a).unwrap().unwrap();
    }
    assert_eq!(everything(&a), everything(&b));
    assert_eq!(ready(&a, dependent), Some(Scalar::Int(1)));
    assert_eq!(a.events(&EventQuery::new()).unwrap().len(), 1);
}

#[test]
fn a_rebuilt_index_derives_the_same() {
    let storage = FakeStorage::default();
    let before = {
        let mut store = storage.open(schema()).unwrap();
        let dependency = task(&mut store, "todo");
        store
            .put(Change::create("task").link("depends_on", dependency))
            .unwrap();
        store
            .put(Change::update(dependency).set("status", "done"))
            .unwrap();
        everything(&store)
    };
    // Another index: rebuilt, and everything derived again
    let schema = schema().lens(Lens::new().index("task", "status"));
    let store = storage.open(schema).unwrap();
    assert_eq!(everything(&store), before);
    assert_eq!(before.events.len(), 1);
}

/// Derives a field of each scalar type for every item, and settles no concurrent write.
fn every_type_schema() -> Schema {
    Schema::new().kind(
        "task",
        KindSchema::new()
            .field("status", FieldType::Scalar)
            .derived("score", "2.5")
            .derived("count", "size(item.fields)")
            .derived("label", "item.kind")
            .derived("nothing", "null")
            .derived("flag", "true"),
    )
}

#[test]
fn derived_fields_of_every_scalar_type_read_back() {
    let mut store = Store::on_fake_storage(every_type_schema()).unwrap();
    let id = task(&mut store, "todo");
    assert_eq!(
        derived(&store, id),
        BTreeMap::from([
            ("score".to_owned(), Scalar::Float(2.5)),
            ("count".to_owned(), Scalar::Int(1)),
            ("label".to_owned(), Scalar::String("task".into())),
            // Null is no value: nothing kept
            // SQLite keeps a boolean as an integer
            ("flag".to_owned(), Scalar::Int(1)),
        ])
    );
}

#[test]
fn a_kind_without_a_rule_leaves_concurrent_writes_unsettled() {
    let transport = SharedTransport::default();
    let clock = reading_clock();
    let store = || {
        let store = Store::on_fake_storage(every_type_schema()).unwrap();
        store.with_clock(clock.clone())
    };
    let (mut a, mut b) = (store(), store());
    let id = task(&mut a, "todo");
    a.sync(&mut transport.clone()).unwrap();
    b.sync(&mut transport.clone()).unwrap();
    // A millisecond on: two of a replica's writes in one are one revision (ADR-007)
    clock.advance(Duration::from_millis(1));
    a.put(Change::update(id).set("status", "done")).unwrap();
    b.put(Change::update(id).set("status", "blocked")).unwrap();
    a.sync(&mut transport.clone()).unwrap();
    let before = revisions(&b, id);
    let report = b.sync(&mut transport.clone()).unwrap();
    assert_eq!(report.clashes.len(), 1);
    // Nothing written of its own: the history holds the two replicas' writes only
    assert_eq!(revisions(&b, id), before + 1);
}

#[test]
fn an_item_of_a_kind_the_schema_lacks_has_no_derived_fields() {
    // Another application's kind, merged in from a replica that knows it
    let mut other = Store::on_fake_storage(
        Schema::new().kind("note", KindSchema::new().field("body", FieldType::Scalar)),
    )
    .unwrap();
    let note = other.put(Change::create("note").set("body", "b")).unwrap();
    let mut store = Store::on_fake_storage(every_type_schema()).unwrap();
    store.merge(note, &other.snapshot(note)).unwrap().unwrap();
    assert_eq!(derived(&store, note), BTreeMap::new());
}

/// The tasks example's rules as the schema's expressions (ADR-005): open subtasks, and a `completed` event.
const OPEN_SUBTASKS: &str = "size(neighbors.filter(n, n.edge.rel == 'subtask_of' && n.edge.to == item.id \
    && !n.item.deleted && !(has(n.item.fields.done) && n.item.fields.done)))";

fn completed() -> EventRule {
    EventRule::new(
        "!item.deleted && has(item.fields.done) && item.fields.done && has(item.fields.completed_at)",
        "item.fields.completed_at",
    )
    .subject("item.fields.title")
}

fn expression_kind() -> KindSchema {
    KindSchema::new()
        .field("title", FieldType::Scalar)
        .field("done", FieldType::Scalar)
        .field("completed_at", FieldType::Scalar)
        .link("subtask_of", ["task"])
        .derived("open_subtasks", OPEN_SUBTASKS)
        .event("completed", completed())
}

fn expression_schema() -> Schema {
    Schema::new().kind("task", expression_kind())
}

fn subtask(store: &mut Store, parent: ItemId) -> ItemId {
    store
        .put(
            Change::create("task")
                .set("title", "sub")
                .set("done", false)
                .link("subtask_of", parent),
        )
        .unwrap()
}

fn open_subtasks(store: &Store, id: ItemId) -> Option<Scalar> {
    derived(store, id).remove("open_subtasks")
}

#[test]
fn the_schemas_expressions_derive_after_writes_to_the_item_and_its_neighbors() {
    let mut store = Store::on_fake_storage(expression_schema()).unwrap();
    let parent = store
        .put(Change::create("task").set("title", "Trip"))
        .unwrap();
    assert_eq!(open_subtasks(&store, parent), Some(Scalar::Int(0)));
    let (a, b) = (subtask(&mut store, parent), subtask(&mut store, parent));
    assert_eq!(open_subtasks(&store, parent), Some(Scalar::Int(2)));
    // A subtask's own write derives its parent, one link away, again
    store.put(Change::update(a).set("done", true)).unwrap();
    assert_eq!(open_subtasks(&store, parent), Some(Scalar::Int(1)));
    store.put(Change::update(b).delete()).unwrap();
    assert_eq!(open_subtasks(&store, parent), Some(Scalar::Int(0)));

    // An event when its condition holds, at the time the item gives
    assert_eq!(store.events(&EventQuery::new()).unwrap(), []);
    store
        .put(
            Change::update(parent)
                .set("done", true)
                .set("completed_at", 1_797_460_644_000_i64),
        )
        .unwrap();
    assert_eq!(
        store.events(&EventQuery::new()).unwrap(),
        [(
            parent,
            Event::new(1_797_460_644_000, "completed").subject("Trip")
        )]
    );
    store.put(Change::update(parent).delete()).unwrap();
    assert_eq!(store.events(&EventQuery::new()).unwrap(), []);
}

#[test]
fn a_lens_changes_an_expression_and_drops_an_event_and_the_index_follows() {
    let storage = FakeStorage::default();
    let parent = {
        let mut store = storage.open(expression_schema()).unwrap();
        let parent = store
            .put(
                Change::create("task")
                    .set("title", "Trip")
                    .set("done", true)
                    .set("completed_at", 10_i64),
            )
            .unwrap();
        subtask(&mut store, parent);
        assert_eq!(open_subtasks(&store, parent), Some(Scalar::Int(1)));
        assert_eq!(store.events(&EventQuery::new()).unwrap().len(), 1);
        parent
    };
    let changed = expression_schema().lens(
        Lens::new()
            .underive("task", "open_subtasks")
            .derive("task", "open_subtasks", "size(neighbors) * 10")
            .drop_event("task", "completed")
            .add_event(
                "task",
                "touched",
                EventRule::new("true", "1").actor("item.fields.title"),
            ),
    );
    let mut store = storage.open(changed).unwrap();
    assert_eq!(open_subtasks(&store, parent), Some(Scalar::Int(10)));
    // Its first write publishes its version: the database's head from then on
    store
        .put(Change::update(parent).set("title", "Trip"))
        .unwrap();
    let events = store.events(&EventQuery::new()).unwrap();
    assert_eq!(events.len(), 2);
    assert!(
        events
            .iter()
            .any(|(id, e)| *id == parent && *e == Event::new(1, "touched").actor("Trip"))
    );
    drop(store);
    // A store at the database's head, as the sidedb command opens one, derives the same
    let stored = storage.open(Schema::stored()).unwrap();
    assert_eq!(open_subtasks(&stored, parent), Some(Scalar::Int(10)));
    assert_eq!(stored.events(&EventQuery::new()).unwrap(), events);
}

#[test]
fn a_store_at_the_databases_head_derives_what_the_application_does_without_its_code() {
    let storage = FakeStorage::default();
    let (before, parent) = {
        let mut store = storage.open(expression_schema()).unwrap();
        let parent = store
            .put(
                Change::create("task")
                    .set("title", "Trip")
                    .set("done", true)
                    .set("completed_at", 10_i64),
            )
            .unwrap();
        subtask(&mut store, parent);
        (everything(&store), parent)
    };
    let stored = storage.open(Schema::stored()).unwrap();
    assert_eq!(everything(&stored), before);
    assert_eq!(open_subtasks(&stored, parent), Some(Scalar::Int(1)));
}

#[test]
fn two_replicas_derive_the_same_from_expressions() {
    let (mut a, mut b) = (
        Store::on_fake_storage(expression_schema()).unwrap(),
        Store::on_fake_storage(expression_schema()).unwrap(),
    );
    let parent = a.put(Change::create("task").set("title", "Trip")).unwrap();
    let sub = subtask(&mut a, parent);
    for id in [parent, sub] {
        b.merge(id, &a.snapshot(id)).unwrap().unwrap();
    }
    a.put(Change::update(sub).set("done", true)).unwrap();
    b.put(
        Change::update(parent)
            .set("done", true)
            .set("completed_at", 99_i64),
    )
    .unwrap();
    for id in [parent, sub] {
        let (from_a, from_b) = (a.snapshot(id), b.snapshot(id));
        a.merge(id, &from_b).unwrap().unwrap();
        b.merge(id, &from_a).unwrap().unwrap();
    }
    assert_eq!(everything(&a), everything(&b));
    assert_eq!(open_subtasks(&a, parent), Some(Scalar::Int(0)));
    assert_eq!(a.events(&EventQuery::new()).unwrap().len(), 1);
}

#[test]
fn an_application_schema_with_a_refused_expression_doesnt_open() {
    let bad_field = Schema::new().kind("task", KindSchema::new().derived("n", "now()"));
    let refused = Store::on_fake_storage(bad_field.clone()).unwrap_err();
    assert!(
        matches!(&refused, Error::ExpressionRefused { kind, name, reason } if kind == "task" && name == "n" && reason.contains("now")),
        "{refused}"
    );
    // A refused first version is the refusal, whatever its lenses would say
    let refused =
        Store::on_fake_storage(bad_field.lens(Lens::new().drop_field("task", "nothing", None)))
            .unwrap_err();
    assert!(
        matches!(&refused, Error::ExpressionRefused { name, .. } if name == "n"),
        "{refused}"
    );
    let bad_event = Schema::new().kind(
        "task",
        KindSchema::new().event(
            "e",
            EventRule::new("true", "1").subject("((((((((((1))))))))))"),
        ),
    );
    let refused = Store::on_fake_storage(bad_event).unwrap_err();
    assert!(
        matches!(&refused, Error::ExpressionRefused { name, reason, .. } if name == "e" && reason.starts_with("subject: ")),
        "{refused}"
    );
    let bad_group = Schema::new().kind(
        "task",
        KindSchema::new().event("g", EventRule::new("true", "1").group("(")),
    );
    let refused = Store::on_fake_storage(bad_group).unwrap_err();
    assert!(
        matches!(&refused, Error::ExpressionRefused { name, reason, .. } if name == "g" && reason.starts_with("group: ")),
        "{refused}"
    );
    // In a lens, by the operation's position; the lenses after it aren't applied
    for (lens, reason) in [
        (
            Lens::new().index("task", "title").derive("task", "n", "("),
            "n: ",
        ),
        (
            Lens::new()
                .index("task", "title")
                .resolve("task", "title", "values["),
            "title: ",
        ),
        (
            Lens::new().index("task", "title").add_event(
                "task",
                "e",
                EventRule::new("true", "later"),
            ),
            "e: time: later isn't known",
        ),
    ] {
        let schema = expression_schema()
            .lens(lens)
            .lens(Lens::new().drop_kind("nowhere"));
        let refused = Store::on_fake_storage(schema).unwrap_err();
        assert!(
            matches!(&refused, Error::LensRefused { op: 1, reason: r, .. } if r.starts_with(reason)),
            "{refused}"
        );
    }
}

#[test]
fn a_schema_update_refuses_an_expression_and_writes_nothing() {
    let storage = FakeStorage::default();
    let mut store = storage.open(Schema::stored()).unwrap();
    let first = SchemaChange::from_json(
        r#"{"kinds":{"task":{"fields":{"title":"scalar"},"derive":{"n":"size("}}}}"#,
    )
    .unwrap();
    let refused = store.set_schema(&first).unwrap_err();
    assert!(
        matches!(&refused, Error::ExpressionRefused { kind, name, .. } if kind == "task" && name == "n"),
        "{refused}"
    );
    let first = SchemaChange::from_json(
        r#"{"kinds":{"task":{"fields":{"title":"scalar"},"derive":{"n":"size(item.fields.title)"},"events":{"made":{"when":"true","time":"1","subject":"item.fields.title"}}}}}"#,
    )
    .unwrap();
    store.set_schema(&first).unwrap();
    let lens = SchemaChange::from_json(
        r#"{"lens":[{"op":"index","kind":"task","field":"title"},{"op":"add_event","kind":"task","event":"e","when":"item.deleted","time":"clock()"}]}"#,
    )
    .unwrap();
    let refused = store.set_schema(&lens).unwrap_err();
    assert!(
        matches!(&refused, Error::LensRefused { op: 1, reason, .. } if reason.contains("clock() isn't a function")),
        "{refused}"
    );
    // Nothing of the refused lens was written: the head is the first version, and a store opened at it derives by it
    drop(store);
    let mut store = storage.open(Schema::stored()).unwrap();
    let id = store
        .put(Change::create("task").set("title", "four"))
        .unwrap();
    assert_eq!(
        derived(&store, id),
        BTreeMap::from([("n".to_owned(), Scalar::Int(4))])
    );
    assert_eq!(
        store.events(&EventQuery::new()).unwrap(),
        [(id, Event::new(1, "made").subject("four"))]
    );
}

#[test]
fn a_concurrent_write_is_settled_by_the_rule_and_pushed() {
    let transport = SharedTransport::default();
    let (mut a, mut b) = (store(), store());
    let id = task(&mut a, "todo");
    a.sync(&mut transport.clone()).unwrap();
    b.sync(&mut transport.clone()).unwrap();
    a.put(Change::update(id).set("status", "done")).unwrap();
    b.put(Change::update(id).set("status", "blocked")).unwrap();
    a.sync(&mut transport.clone()).unwrap();
    // Settled where it is found: nothing to report
    let report = b.sync(&mut transport.clone()).unwrap();
    assert_eq!(report.clashes, []);
    // Nor by the other, which gets the settlement with the clash
    assert_eq!(a.sync(&mut transport.clone()).unwrap().clashes, []);
    for store in [&a, &b] {
        let item = store.get(id).unwrap().unwrap();
        assert_eq!(status(&item), Some("done"));
    }
}

#[test]
fn the_expressions_derive_fields_and_events_from_an_items_neighbors() {
    let blocked = "neighbors.exists(n, n.edge.from == item.id && n.edge.rel == 'depends_on' \
        && !(has(n.item.fields.status) && n.item.fields.status == 'done'))";
    let schema = Schema::new().kind(
        "task",
        kind().derived("blocked", blocked).event(
            "doing",
            EventRule::new("item.fields.status == 'doing'", "5")
                .subject("'status'")
                .actor("'ada'"),
        ),
    );
    let mut store = Store::on_fake_storage(schema).unwrap();
    let a = task(&mut store, "done");
    let b = store
        .put(
            Change::create("task")
                .set("status", "doing")
                .link("depends_on", a),
        )
        .unwrap();
    let c = store
        .put(
            Change::create("task")
                .set("status", "todo")
                .link("depends_on", b),
        )
        .unwrap();
    // The expressions' fields (a boolean as the index keeps one), and the events with their actor
    let fields = |pairs: [(&str, i64); 4]| {
        pairs
            .into_iter()
            .map(|(field, value)| (field.to_owned(), Scalar::Int(value)))
            .collect::<BTreeMap<_, _>>()
    };
    assert_eq!(
        derived(&store, b),
        fields([
            ("blocked", 0),
            ("dependents", 1),
            ("ready", 1),
            ("waiting_on", 0)
        ])
    );
    assert_eq!(
        derived(&store, c),
        fields([
            ("blocked", 1),
            ("dependents", 0),
            ("ready", 0),
            ("waiting_on", 1)
        ])
    );
    assert_eq!(derived(&store, a)["dependents"], Scalar::Int(1));
    let mut events = store.events(&EventQuery::new()).unwrap();
    events.retain(|(_, event)| event.kind == "doing");
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].0, b);
    assert_eq!(
        (
            events[0].1.time,
            events[0].1.subject.as_str(),
            events[0].1.actor.as_deref()
        ),
        (5, "status", Some("ada"))
    );
}

#[test]
fn a_store_at_the_databases_head_derives_what_its_sync_merged() {
    // A store at the database's head, as a database opens one, syncs: it indexes and derives what it merged
    let remote = SharedTransport::default();
    let mut writer = Store::on_fake_storage(expression_schema()).unwrap();
    let parent = writer
        .put(Change::create("task").set("title", "Trip"))
        .unwrap();
    subtask(&mut writer, parent);
    writer.sync(&mut remote.clone()).unwrap();
    let storage = FakeStorage::default();
    storage
        .open(Schema::stored())
        .unwrap()
        .sync(&mut remote.clone())
        .unwrap();
    let reader = storage.open_read_only().unwrap();
    assert_eq!(reader.query(&Query::kind("task")).unwrap().len(), 2);
    assert_eq!(open_subtasks(&reader, parent), Some(Scalar::Int(1)));
}

/// Tasks in sprints: a task counts its neighbors; a sprint, when `sprint_derives`, counts its tasks done, and is an
/// event once one is.
fn sprint_schema(sprint_derives: bool) -> Schema {
    let done =
        "size(neighbors.filter(n, has(n.item.fields.status) && n.item.fields.status == 'done'))";
    let sprint = if sprint_derives {
        KindSchema::new()
            .derived("done", done)
            .event("progress", EventRule::new(format!("{done} > 0"), "1"))
    } else {
        KindSchema::new()
    };
    Schema::new()
        .kind(
            "task",
            KindSchema::new()
                .field("status", FieldType::Scalar)
                .link("in", ["sprint"])
                .derived("neighbors", "size(neighbors)"),
        )
        .kind("sprint", sprint)
}

/// A sprint, and `tasks` tasks in it.
fn sprint(store: &mut Store, tasks: usize) -> (ItemId, Vec<ItemId>) {
    let sprint = store.put(Change::create("sprint")).unwrap();
    let tasks = (0..tasks)
        .map(|_| {
            store
                .put(
                    Change::create("task")
                        .set("status", "todo")
                        .link("in", sprint),
                )
                .unwrap()
        })
        .collect();
    (sprint, tasks)
}

#[test]
fn a_neighbor_of_a_kind_without_rules_has_nothing_derived() {
    let mut store = Store::on_fake_storage(sprint_schema(false)).unwrap();
    let (sprint, tasks) = sprint(&mut store, 3);
    store
        .put(Change::update(tasks[0]).set("status", "done"))
        .unwrap();
    assert_eq!(derived(&store, sprint), BTreeMap::new());
    assert_eq!(store.events(&EventQuery::new()).unwrap(), []);
    assert_eq!(derived(&store, tasks[0])["neighbors"], Scalar::Int(1));
}

#[test]
fn a_write_derives_its_neighbors_with_rules_again() {
    let mut store = Store::on_fake_storage(sprint_schema(true)).unwrap();
    let (sprint, tasks) = sprint(&mut store, 3);
    assert_eq!(derived(&store, sprint)["done"], Scalar::Int(0));
    store
        .put(Change::update(tasks[0]).set("status", "done"))
        .unwrap();
    assert_eq!(derived(&store, sprint)["done"], Scalar::Int(1));
    assert_eq!(
        store.events(&EventQuery::new()).unwrap(),
        [(sprint, Event::new(1, "progress"))]
    );
}

#[test]
fn a_merged_change_derives_the_item_and_its_neighbors_again() {
    let remote = SharedTransport::default();
    let mut writer = Store::on_fake_storage(sprint_schema(true)).unwrap();
    let (sprint, tasks) = sprint(&mut writer, 3);
    writer.sync(&mut remote.clone()).unwrap();
    let mut reader = Store::on_fake_storage(sprint_schema(true)).unwrap();
    reader.sync(&mut remote.clone()).unwrap();
    assert_eq!(derived(&reader, sprint)["done"], Scalar::Int(0));
    writer
        .put(Change::update(tasks[0]).set("status", "done"))
        .unwrap();
    writer.sync(&mut remote.clone()).unwrap();
    reader.sync(&mut remote.clone()).unwrap();
    // The sprint, one link away from the task merged, is derived again
    assert_eq!(derived(&reader, sprint)["done"], Scalar::Int(1));
    assert_eq!(everything(&reader), everything(&writer));
}

#[test]
fn a_kind_whose_expressions_dont_read_neighbors_derives_the_same_without_them() {
    // The sprint's expressions read only the sprint, and its tasks' only the task: a task's write derives both
    // without reading any neighbor, and what they derive is what reading them would give
    let schema = Schema::new()
        .kind(
            "task",
            KindSchema::new()
                .field("status", FieldType::Scalar)
                .link("in", ["sprint"])
                .derived(
                    "done",
                    "has(item.fields.status) && item.fields.status == 'done'",
                ),
        )
        .kind(
            "sprint",
            KindSchema::new()
                .field("name", FieldType::Scalar)
                .derived("label", "'Sprint ' + item.fields.name")
                .event("named", EventRule::new("has(item.fields.name)", "1")),
        );
    let mut store = Store::on_fake_storage(schema).unwrap();
    let sprint = store
        .put(Change::create("sprint").set("name", "4"))
        .unwrap();
    let task = store
        .put(
            Change::create("task")
                .set("status", "todo")
                .link("in", sprint),
        )
        .unwrap();
    store
        .put(Change::update(task).set("status", "done"))
        .unwrap();
    assert_eq!(derived(&store, task)["done"], Scalar::Int(1));
    assert_eq!(
        derived(&store, sprint)["label"],
        Scalar::String("Sprint 4".into())
    );
    assert_eq!(
        store.events(&EventQuery::new()).unwrap(),
        [(sprint, Event::new(1, "named"))]
    );
}

#[test]
fn a_kind_without_rules_derives_nothing() {
    let mut store = Store::on_fake_storage(sprint_schema(false)).unwrap();
    let (sprint, tasks) = sprint(&mut store, 2);
    assert_eq!(derived(&store, sprint), BTreeMap::new());
    assert_eq!(
        derived(&store, tasks[0]),
        BTreeMap::from([("neighbors".to_owned(), Scalar::Int(1))])
    );
}

#[test]
fn a_neighbors_derived_field_that_no_longer_has_a_value_is_gone() {
    // A neighbor isn't written, only derived again: what it no longer derives must go from the index too
    let schema = Schema::new().kind(
        "task",
        KindSchema::new()
            .link("depends_on", ["task"])
            .derived("depended_on", "size(neighbors) > 0 ? 'yes' : null"),
    );
    let mut store = Store::on_fake_storage(schema).unwrap();
    let target = store.put(Change::create("task")).unwrap();
    let source = store
        .put(Change::create("task").link("depends_on", target))
        .unwrap();
    assert_eq!(
        derived(&store, target).remove("depended_on"),
        Some(Scalar::String("yes".into()))
    );
    let link = store.links_of(source, None, Direction::Outgoing).unwrap()[0].link;
    store.put(Change::update(source).unlink(link)).unwrap();
    assert_eq!(derived(&store, target), BTreeMap::new());
}

/// Tasks in a sprint, watched by a board and labeled alone: the sprint counts its tasks done (it reads `status`), the
/// board its tasks written lately (it reads when they were last written), and a label reads only its own item.
fn reading_schema() -> Schema {
    Schema::new()
        .kind(
            "task",
            KindSchema::new()
                .field("status", FieldType::Scalar)
                .field("title", FieldType::Scalar)
                .link("in", ["sprint", "board", "label", "note"])
                .derived("neighbors", "size(neighbors)"),
        )
        .kind(
            "sprint",
            KindSchema::new().derived(
                "done",
                "size(neighbors.filter(n, has(n.item.fields.status) && n.item.fields.status == 'done'))",
            ),
        )
        .kind(
            "board",
            KindSchema::new().derived(
                "latest",
                "neighbors.map(n, n.item.last_updated_at).exists(t, t > 0)",
            ),
        )
        .kind(
            "label",
            KindSchema::new()
                .field("name", FieldType::Scalar)
                .derived("named", "has(item.fields.name)"),
        )
        .kind("note", KindSchema::new())
}

/// The clock `reading_store` writes by: it stands still until a test moves it, so whether a write changed when an item
/// was last written is the test's to say, never the machine's speed (two writes in one millisecond change nothing).
fn reading_clock() -> Arc<FakeClock> {
    Arc::new(FakeClock::at_millis(1_700_000_000_000))
}

/// A task in a new sprint, board, label and note, and those four, written at `clock`'s time.
fn reading_store_at(clock: &Arc<FakeClock>) -> (Store, ItemId, [ItemId; 4]) {
    let mut store = Store::on_fake_storage(reading_schema())
        .unwrap()
        .with_clock(clock.clone());
    let others =
        ["sprint", "board", "label", "note"].map(|kind| store.put(Change::create(kind)).unwrap());
    let task = store
        .put(
            others.iter().fold(
                Change::create("task")
                    .set("status", "todo")
                    .set("title", "T"),
                |change, other| change.link("in", *other),
            ),
        )
        .unwrap();
    (store, task, others)
}

/// [`reading_store_at`] a clock of its own.
fn reading_store() -> (Store, ItemId, [ItemId; 4]) {
    reading_store_at(&reading_clock())
}

/// The items `change` derives again, written as a write writes it: what it was before, and the items it no longer
/// links to, recorded by the write itself.
fn targets_of(store: &mut Store, change: Change) -> BTreeSet<ItemId> {
    let tx = store.storage.begin().unwrap();
    let mut changed = ChangedItems::default();
    crate::store::put_in(
        &*tx,
        &store.schema,
        (store.committer(), crate::ChangeSource::Write),
        change,
        &mut changed,
    )
    .unwrap();
    let found = targets(&*tx, &store.schema, &changed).unwrap();
    tx.commit().unwrap();
    found
}

#[test]
fn a_write_derives_again_only_the_neighbors_that_read_what_it_changed() {
    let clock = reading_clock();
    let (mut store, task, [sprint, board, _label, _note]) = reading_store_at(&clock);
    let later = || clock.advance(Duration::from_millis(1));
    // The title: only the board, which reads when the task was last written, sees it. The sprint, which the task
    // still links to, isn't derived again as a target it lost would be
    later();
    assert_eq!(
        targets_of(&mut store, Change::update(task).set("title", "U")),
        BTreeSet::from([task, board])
    );
    // In the same millisecond, when it was last written doesn't change: the board doesn't see the title
    assert_eq!(
        targets_of(&mut store, Change::update(task).set("title", "V")),
        BTreeSet::from([task])
    );
    // The status: the sprint reads it too
    later();
    assert_eq!(
        targets_of(&mut store, Change::update(task).set("status", "done")),
        BTreeSet::from([task, sprint, board])
    );
    // A field removed is a change of it
    later();
    assert_eq!(
        targets_of(&mut store, Change::update(task).unset("status")),
        BTreeSet::from([task, sprint, board])
    );
    // Neither the label, which reads only itself, nor the note, which derives nothing, is ever derived again
}

#[test]
fn a_link_a_tombstone_or_a_new_item_is_seen_by_every_neighbor_reading_neighbors() {
    let (mut store, task, [sprint, board, label, _note]) = reading_store();
    let every = BTreeSet::from([task, sprint, board]);
    assert_eq!(targets_of(&mut store, Change::update(task).delete()), every);
    assert_eq!(
        targets_of(&mut store, Change::update(task).restore()),
        every
    );
    let other = store.put(Change::create("sprint")).unwrap();
    assert_eq!(
        targets_of(&mut store, Change::update(task).link("in", other)),
        BTreeSet::from([task, sprint, board, other])
    );
    // A link removed: the neighbors left see it, and the target it lost derives again, whatever it reads
    let link = store
        .links_of(task, None, Direction::Outgoing)
        .unwrap()
        .into_iter()
        .find(|e| e.to == label)
        .unwrap()
        .link;
    assert_eq!(
        targets_of(&mut store, Change::update(task).unlink(link)),
        BTreeSet::from([task, sprint, board, other, label])
    );
    // New here: there was no item before, and each neighbor reading neighbors sees it
    let new = targets_of(
        &mut store,
        Change::create("task").link("in", sprint).link("in", label),
    );
    assert_eq!(new.len(), 2, "{new:?}");
    assert!(new.contains(&sprint), "{new:?}");
}

#[test]
fn a_neighbor_the_index_doesnt_hold_is_never_derived() {
    let mut store = Store::on_fake_storage(reading_schema()).unwrap();
    let elsewhere = ItemId::generate();
    let task = store
        .put(Change::create("task").link("in", elsewhere))
        .unwrap();
    assert_eq!(
        targets_of(&mut store, Change::update(task).set("status", "done")),
        BTreeSet::from([task])
    );
}

#[test]
fn what_an_item_changed_is_compared_field_by_field() {
    let clock = reading_clock();
    let (mut store, task, [sprint, ..]) = reading_store_at(&clock);
    let before = store.get(task).unwrap().unwrap();
    clock.advance(Duration::from_millis(1));
    store
        .put(Change::update(task).set("title", "T").set("status", "done"))
        .unwrap();
    let after = store.get(task).unwrap().unwrap();
    // The title was written the same: not changed; the status was; and when it was last written changed
    assert_eq!(
        ItemChange::between(Some(&before), Some(&after)),
        ItemChange {
            structure: false,
            fields: BTreeSet::from(["status".to_owned()]),
            stamps: true,
        }
    );
    // A field set that wasn't held before
    let bare = store
        .put(Change::create("task").link("in", sprint))
        .unwrap();
    let before = store.get(bare).unwrap().unwrap();
    store.put(Change::update(bare).set("title", "N")).unwrap();
    let after = store.get(bare).unwrap().unwrap();
    assert_eq!(
        ItemChange::between(Some(&before), Some(&after)).fields,
        BTreeSet::from(["title".to_owned()])
    );
    // Nothing read before, or nothing now: a change of structure
    for (a, b) in [(None, Some(&after)), (Some(&after), None), (None, None)] {
        assert!(ItemChange::between(a, b).structure);
    }
    assert_eq!(
        ItemChange::between(Some(&after), Some(&after)),
        ItemChange::default()
    );
}

#[test]
fn the_first_write_of_a_transaction_keeps_what_the_item_was_before_them_all() {
    let (mut store, task, [sprint, ..]) = reading_store();
    let before = store.get(task).unwrap();
    let mut changed = ChangedItems::default();
    changed.wrote(task, before.clone());
    let later = store
        .put(Change::update(task).set("status", "done"))
        .unwrap();
    changed.wrote(later, store.get(task).unwrap());
    assert_eq!(changed.written[&task], before);
    // Two changes put together: the status set and then set back is no change for the sprint
    let ids = store
        .put_all([
            Change::update(task).set("status", "todo"),
            Change::update(task).set("status", "done"),
        ])
        .unwrap();
    assert_eq!(ids, [task, task]);
    assert_eq!(derived(&store, sprint)["done"], Scalar::Int(1));
}

#[test]
fn replicas_merging_writes_to_fields_read_and_unread_derive_the_same() {
    let remote = SharedTransport::default();
    let (mut a, task, [sprint, ..]) = reading_store();
    a.sync(&mut remote.clone()).unwrap();
    let mut b = Store::on_fake_storage(reading_schema()).unwrap();
    b.sync(&mut remote.clone()).unwrap();
    a.put(Change::update(task).set("title", "from a")).unwrap();
    b.put(Change::update(task).set("status", "done")).unwrap();
    for _ in 0..2 {
        a.sync(&mut remote.clone()).unwrap();
        b.sync(&mut remote.clone()).unwrap();
    }
    assert_eq!(derived(&a, sprint)["done"], Scalar::Int(1));
    assert_eq!(everything(&a), everything(&b));
}
