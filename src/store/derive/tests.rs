use std::collections::BTreeMap;
use std::num::NonZeroU64;

use super::DeriveScope;
use crate::query::Direction;
use crate::{
    Change, ConcurrentWrite, DerivedData, Error, Event, EventQuery, EventRule, FieldType,
    FolderTransport, Hook, Item, ItemId, KindSchema, Lens, Neighbor, Query, Scalar, Schema,
    SchemaChange, Store, Value,
};

/// A test kind's rules: a task is ready when every task it depends on is done; it counts the tasks depending on it;
/// each of its transitions (`"<time> <status> <actor>"`) is an event. A concurrent write to `status` resolves to the
/// status later in the alphabet, as a stand-in for an application's rule.
#[derive(Debug)]
struct Rules {
    version: &'static str,
}

impl Hook for Rules {
    fn version(&self) -> &str {
        self.version
    }

    fn derive(&self, item: &Item, neighbors: &[Neighbor]) -> DerivedData {
        let dependencies = neighbors
            .iter()
            .filter(|n| n.edge.from == item.id() && n.edge.rel == "depends_on");
        let waiting = dependencies
            .filter(|n| status(&n.item) != Some("done") && !n.item.is_deleted())
            .count();
        let dependents = neighbors
            .iter()
            .filter(|n| n.edge.to == item.id() && n.edge.rel == "depends_on")
            .count();
        let mut derived = DerivedData::new()
            .field("ready", waiting == 0)
            .field("waiting_on", i64::try_from(waiting).unwrap())
            .field("dependents", i64::try_from(dependents).unwrap())
            .field("undeclared", "dropped");
        if let Some(Value::List(transitions)) = item.field("transitions") {
            for transition in transitions {
                let Scalar::String(transition) = transition else {
                    continue;
                };
                let mut parts = transition.split(' ');
                let (Some(time), Some(status), Some(actor)) =
                    (parts.next(), parts.next(), parts.next())
                else {
                    continue;
                };
                // A fourth part, when there is one, is the event's group
                let mut event = Event::new(time.parse().unwrap(), status)
                    .actor(actor)
                    .subject("status");
                if let Some(group) = parts.next() {
                    event = event.group(group);
                }
                derived = derived.event(event);
            }
        }
        derived
    }

    fn resolve(&self, writes: &[ConcurrentWrite]) -> Vec<Change> {
        writes
            .iter()
            .filter(|w| w.field == "status")
            .filter_map(|w| {
                let (Some(Scalar::String(ours)), Some(Scalar::String(theirs))) =
                    (&w.ours, &w.theirs)
                else {
                    return None;
                };
                Some(Change::update(w.item).set("status", ours.max(theirs).as_str()))
            })
            .collect()
    }
}

fn status(item: &Item) -> Option<&str> {
    match item.field("status") {
        Some(Value::Scalar(Scalar::String(s))) => Some(s),
        _ => None,
    }
}

fn kind() -> KindSchema {
    KindSchema::new()
        .field("status", FieldType::Scalar)
        .field("transitions", FieldType::List)
        .link("depends_on", ["task"])
        .derived("ready")
        .derived("waiting_on")
        .derived("dependents")
}

fn schema() -> Schema {
    Schema::new()
        .kind("task", kind())
        .hook(Rules { version: "1" })
}

fn store() -> Store {
    Store::in_memory(schema()).unwrap()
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

fn tempdir() -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("sidedb-derive-{}", ItemId::generate()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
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
}

#[test]
fn a_field_the_kind_doesnt_declare_isnt_kept() {
    let mut store = store();
    let id = task(&mut store, "todo");
    assert!(!derived(&store, id).contains_key("undeclared"));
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
    let schema = Schema::new()
        .kind(
            "task",
            kind().field("ready", FieldType::Scalar).index("ready"),
        )
        .hook(Rules { version: "1" });
    let mut store = Store::in_memory(schema).unwrap();
    let id = store
        .put(Change::create("task").set("ready", "written"))
        .unwrap();
    assert!(!derived(&store, id).contains_key("ready"));
    assert_eq!(
        store
            .query(&Query::kind("task").eq("ready", "written"))
            .unwrap(),
        [id]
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
fn a_deleted_dependency_is_the_hooks_to_judge() {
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

#[test]
fn a_derived_field_is_queried_like_an_indexed_one() {
    let mut store = store();
    let dependency = task(&mut store, "todo");
    let dependent = store
        .put(Change::create("task").link("depends_on", dependency))
        .unwrap();
    assert_eq!(
        store.query(&Query::kind("task").eq("ready", true)).unwrap(),
        [dependency]
    );
    assert_eq!(
        store
            .query(&Query::kind("task").eq("ready", false))
            .unwrap(),
        [dependent]
    );
    assert_eq!(
        store
            .query(&Query::kind("task").eq("waiting_on", 1))
            .unwrap(),
        [dependent]
    );
}

fn transitions(store: &mut Store, id: ItemId, entries: &[&str]) {
    let mut change = Change::update(id);
    for entry in entries {
        change = change.push("transitions", *entry);
    }
    store.put(change).unwrap();
}

#[test]
fn events_come_from_the_items_data_and_are_queried() {
    let mut store = store();
    let (a, b) = (task(&mut store, "todo"), task(&mut store, "todo"));
    transitions(
        &mut store,
        a,
        &["1000 todo ann", "5000 started ann", "9000 done bob"],
    );
    transitions(&mut store, b, &["2000 todo bob", "6000 started bob"]);

    let all = store.events(&EventQuery::new()).unwrap();
    let order: Vec<(ItemId, i64)> = all.iter().map(|(item, e)| (*item, e.time)).collect();
    assert_eq!(
        order,
        [(a, 1000), (b, 2000), (a, 5000), (b, 6000), (a, 9000)]
    );
    assert_eq!(
        all[4].1,
        Event::new(9000, "done").actor("bob").subject("status")
    );

    let cases: [(EventQuery, usize); 8] = [
        (EventQuery::new().from(5000), 3),
        (EventQuery::new().until(5000), 2),
        (EventQuery::new().from(2000).until(6000), 2),
        (EventQuery::new().kind("started"), 2),
        (EventQuery::new().kind("started").kind("done"), 3),
        (EventQuery::new().item(b), 2),
        (EventQuery::new().actor("bob"), 3),
        (EventQuery::new().actor("bob").kind("todo").from(0), 1),
    ];
    for (query, count) in cases {
        assert_eq!(store.events(&query).unwrap().len(), count, "{query:?}");
    }
    assert_eq!(store.events(&EventQuery::new().kind("none")).unwrap(), []);
    // None of them has a group
    assert!(all.iter().all(|(_, event)| event.group.is_none()));
    assert_eq!(store.events(&EventQuery::new().group("")).unwrap(), []);
}

#[test]
fn events_of_a_group_are_queried_alone_and_with_every_other_condition() {
    let mut store = store();
    let (a, b) = (task(&mut store, "todo"), task(&mut store, "todo"));
    transitions(
        &mut store,
        a,
        &[
            "1000 todo ann S1",
            "5000 started ann S1",
            "9000 done bob S2",
            "9500 note bob",
        ],
    );
    transitions(&mut store, b, &["2000 todo bob S1", "6000 started bob S2"]);
    let all = store.events(&EventQuery::new()).unwrap();
    assert_eq!(
        all[0].1,
        Event::new(1000, "todo")
            .actor("ann")
            .subject("status")
            .group("S1")
    );
    assert_eq!(all[5].1.group, None);

    let at = |query: EventQuery| -> Vec<(ItemId, i64)> {
        store
            .events(&query)
            .unwrap()
            .into_iter()
            .map(|(item, event)| (item, event.time))
            .collect()
    };
    let s1 = || EventQuery::new().group("S1");
    let cases: [(EventQuery, Vec<(ItemId, i64)>); 9] = [
        (s1(), vec![(a, 1000), (b, 2000), (a, 5000)]),
        (EventQuery::new().group("S2"), vec![(b, 6000), (a, 9000)]),
        // With each other condition
        (s1().kind("started"), vec![(a, 5000)]),
        (s1().item(b), vec![(b, 2000)]),
        (s1().actor("ann"), vec![(a, 1000), (a, 5000)]),
        (s1().from(2000), vec![(b, 2000), (a, 5000)]),
        (s1().until(2000), vec![(a, 1000)]),
        // None matches: another group, a group's name in another case, and a condition the group's events miss
        (EventQuery::new().group("S3"), vec![]),
        (EventQuery::new().group("s1"), vec![]),
    ];
    for (query, want) in cases {
        assert_eq!(at(query.clone()), want, "{query:?}");
    }
    assert_eq!(at(s1().kind("done")), []);
}

#[test]
fn events_are_replaced_when_the_item_changes() {
    let mut store = store();
    let id = task(&mut store, "todo");
    transitions(&mut store, id, &["1000 todo ann"]);
    transitions(&mut store, id, &["2000 done ann"]);
    assert_eq!(store.events(&EventQuery::new()).unwrap().len(), 2);
}

#[test]
fn events_are_counted_in_buckets() {
    let mut store = store();
    let id = task(&mut store, "todo");
    transitions(
        &mut store,
        id,
        &[
            "-1 a x", "0 a x", "999 a x", "1000 a x", "3500 a x", "3999 b x",
        ],
    );
    let width = NonZeroU64::new(1000).unwrap();
    assert_eq!(
        store.event_counts(&EventQuery::new(), width).unwrap(),
        [(-1000, 1), (0, 2), (1000, 1), (3000, 2)]
    );
    assert_eq!(
        store
            .event_counts(&EventQuery::new().kind("a").from(0), width)
            .unwrap(),
        [(0, 2), (1000, 1), (3000, 1)]
    );
    assert_eq!(
        store
            .event_counts(&EventQuery::new().kind("none"), width)
            .unwrap(),
        []
    );
    // No group: none counted by group
    assert_eq!(
        store
            .event_counts_by_group(&EventQuery::new(), width)
            .unwrap(),
        []
    );
}

#[test]
fn a_bucket_is_counted_at_each_end_of_time_and_at_the_widest_width() {
    let mut store = store();
    let id = task(&mut store, "todo");
    let (min, max) = (i64::MIN, i64::MAX);
    let times = [min, min + 1, -1, 0, max];
    let entries: Vec<String> = times.iter().map(|t| format!("{t} a x S")).collect();
    let entries: Vec<&str> = entries.iter().map(String::as_str).collect();
    transitions(&mut store, id, &entries);
    let counts = |width: u64| {
        let width = NonZeroU64::new(width).unwrap();
        let counts = store.event_counts(&EventQuery::new(), width).unwrap();
        // By group, the same buckets
        let by_group: Vec<(i64, u64)> = store
            .event_counts_by_group(&EventQuery::new(), width)
            .unwrap()
            .into_iter()
            .map(|(group, bucket, count)| {
                assert_eq!(group, "S");
                (bucket, count)
            })
            .collect();
        assert_eq!(by_group, counts, "{width}");
        counts
    };
    // A bucket that would start before the earliest time starts there: min + 1 is one too
    assert_eq!(
        counts(1000),
        [(min, 2), (-1000, 1), (0, 1), (max - max % 1000, 1)]
    );
    // As wide as a time can be, i64::MAX (a wider u64 counts as it): min would start below the range; -1 and min + 1
    // start at -max, min + 1
    for width in [u64::MAX, max.unsigned_abs()] {
        assert_eq!(
            counts(width),
            [(min, 1), (min + 1, 2), (0, 1), (max, 1)],
            "{width}"
        );
    }
    // 2^62, just past half the range: min is a multiple, and min + 1 is in its bucket
    let half = 1_i64 << 62;
    assert_eq!(
        counts(half.unsigned_abs()),
        [(min, 2), (-half, 1), (0, 1), (half, 1)]
    );
    // One, the narrowest: a bucket per time
    assert_eq!(counts(1), times.iter().map(|t| (*t, 1)).collect::<Vec<_>>());
}

#[test]
fn events_are_counted_by_group_in_buckets() {
    let mut store = store();
    let (a, b) = (task(&mut store, "todo"), task(&mut store, "todo"));
    transitions(
        &mut store,
        a,
        &[
            "-1 a x S2",
            "0 a x S2",
            "999 b x S2",
            "1000 a x S1",
            "1500 a y",
            "3500 a x S10",
        ],
    );
    transitions(&mut store, b, &["1200 a y S1", "1999 b y S1"]);
    let width = NonZeroU64::new(1000).unwrap();
    let counts = |query: EventQuery| store.event_counts_by_group(&query, width).unwrap();
    let rows = |rows: &[(&str, i64, u64)]| -> Vec<(String, i64, u64)> {
        rows.iter()
            .map(|(group, bucket, count)| ((*group).to_owned(), *bucket, *count))
            .collect()
    };
    // Every group, in its name's order, its buckets in time order; the event without a group isn't counted
    assert_eq!(
        counts(EventQuery::new()),
        rows(&[
            ("S1", 1000, 3),
            ("S10", 3000, 1),
            ("S2", -1000, 1),
            ("S2", 0, 2)
        ])
    );
    // Narrowed by the query's conditions, the group's own too
    assert_eq!(
        counts(EventQuery::new().kind("a")),
        rows(&[
            ("S1", 1000, 2),
            ("S10", 3000, 1),
            ("S2", -1000, 1),
            ("S2", 0, 1)
        ])
    );
    assert_eq!(
        counts(EventQuery::new().actor("y").from(0)),
        rows(&[("S1", 1000, 2)])
    );
    assert_eq!(
        counts(EventQuery::new().group("S2").item(a)),
        rows(&[("S2", -1000, 1), ("S2", 0, 2)])
    );
    assert_eq!(counts(EventQuery::new().group("S3")), rows(&[]));
    // One group, one bucket
    assert_eq!(
        counts(EventQuery::new().group("S10")),
        rows(&[("S10", 3000, 1)])
    );
    // One bucket as wide as can be: every group's events in the bucket at 0 or below it
    assert_eq!(
        store
            .event_counts_by_group(&EventQuery::new().group("S1"), NonZeroU64::MAX)
            .unwrap(),
        rows(&[("S1", 0, 3)])
    );
}

#[test]
fn without_a_hook_nothing_is_derived() {
    let mut store = Store::in_memory(Schema::new().kind("task", kind())).unwrap();
    let id = task(&mut store, "todo");
    transitions(&mut store, id, &["1000 todo ann"]);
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
    transitions(&mut a, dependency, &["1000 todo ann"]);
    let mut b = store();
    for id in [dependent, dependency] {
        b.merge(id, &a.snapshot(id)).unwrap().unwrap();
    }
    // Each side changes something, then they exchange documents
    transitions(&mut b, dependency, &["4000 done bob"]);
    b.put(Change::update(dependency).set("status", "done"))
        .unwrap();
    transitions(&mut a, dependent, &["3000 started ann"]);
    for id in [dependency, dependent] {
        let (from_a, from_b) = (a.snapshot(id), b.snapshot(id));
        a.merge(id, &from_b).unwrap().unwrap();
        b.merge(id, &from_a).unwrap().unwrap();
    }
    assert_eq!(everything(&a), everything(&b));
    assert_eq!(ready(&a, dependent), Some(Scalar::Int(1)));
    assert_eq!(a.events(&EventQuery::new()).unwrap().len(), 3);
}

#[test]
fn a_rebuilt_index_derives_the_same() {
    let dir = tempdir();
    let path = dir.join("store");
    let before = {
        let mut store = Store::open(&path, schema()).unwrap();
        let dependency = task(&mut store, "todo");
        store
            .put(Change::create("task").link("depends_on", dependency))
            .unwrap();
        transitions(&mut store, dependency, &["1000 todo ann", "2000 done ann"]);
        store
            .put(Change::update(dependency).set("status", "done"))
            .unwrap();
        everything(&store)
    };
    // Another version of the rules: the index is rebuilt and everything derived again
    let schema = Schema::new()
        .kind("task", kind())
        .hook(Rules { version: "2" });
    let store = Store::open(&path, schema).unwrap();
    assert_eq!(everything(&store), before);
    drop(store);
    std::fs::remove_dir_all(dir).unwrap();
}

/// A hook that derives a field of each scalar type for every item, and leaves concurrent writes to the application.
#[derive(Debug)]
struct EveryType;

impl Hook for EveryType {
    fn version(&self) -> &'static str {
        "every-type-1"
    }

    fn derive(&self, item: &Item, _neighbors: &[Neighbor]) -> DerivedData {
        DerivedData::new()
            .field("score", 2.5)
            .field("label", item.kind().as_str())
            .field("nothing", Scalar::Null)
            .field("flag", true)
    }
}

fn every_type_schema() -> Schema {
    Schema::new()
        .kind(
            "task",
            KindSchema::new()
                .field("status", FieldType::Scalar)
                .derived("score")
                .derived("label")
                .derived("nothing")
                .derived("flag"),
        )
        .hook(EveryType)
}

#[test]
fn derived_fields_of_every_scalar_type_read_back() {
    let mut store = Store::in_memory(every_type_schema()).unwrap();
    let id = task(&mut store, "todo");
    assert_eq!(
        derived(&store, id),
        BTreeMap::from([
            ("score".to_owned(), Scalar::Float(2.5)),
            ("label".to_owned(), Scalar::String("task".into())),
            ("nothing".to_owned(), Scalar::Null),
            // SQLite keeps a boolean as an integer
            ("flag".to_owned(), Scalar::Int(1)),
        ])
    );
}

#[test]
fn a_hook_without_a_resolve_leaves_concurrent_writes_to_the_application() {
    let dir = tempdir();
    let mut transport = FolderTransport::new(dir.join("shared"));
    let schema = || every_type_schema();
    let (mut a, mut b) = (
        Store::in_memory(schema()).unwrap(),
        Store::in_memory(schema()).unwrap(),
    );
    let id = task(&mut a, "todo");
    a.sync(&mut transport).unwrap();
    b.sync(&mut transport).unwrap();
    a.put(Change::update(id).set("status", "done")).unwrap();
    b.put(Change::update(id).set("status", "blocked")).unwrap();
    a.sync(&mut transport).unwrap();
    let before = b.history(id).unwrap().unwrap().commits.len();
    let report = b.sync(&mut transport).unwrap();
    assert_eq!(report.concurrent_writes.len(), 1);
    // Nothing written of its own: the history holds the two replicas' writes only
    assert_eq!(b.history(id).unwrap().unwrap().commits.len(), before + 1);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn an_item_of_a_kind_the_schema_lacks_has_no_derived_fields() {
    // Another application's kind, merged in from a replica that knows it
    let mut other = Store::in_memory(
        Schema::new().kind("note", KindSchema::new().field("body", FieldType::Scalar)),
    )
    .unwrap();
    let note = other.put(Change::create("note").set("body", "b")).unwrap();
    let mut store = Store::in_memory(every_type_schema()).unwrap();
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
        .derived_as("open_subtasks", OPEN_SUBTASKS)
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
fn the_schemas_expressions_derive_without_a_hook_after_writes_to_the_item_and_its_neighbors() {
    let mut store = Store::in_memory(expression_schema()).unwrap();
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
    assert_eq!(
        store
            .query(&Query::kind("task").eq("open_subtasks", 0))
            .unwrap()
            .len(),
        2
    );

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
        store.events(&EventQuery::new().kind("completed")).unwrap(),
        [(
            parent,
            Event::new(1_797_460_644_000, "completed").subject("Trip")
        )]
    );
    store.put(Change::update(parent).delete()).unwrap();
    assert_eq!(store.events(&EventQuery::new()).unwrap(), []);
}

#[test]
fn an_expressions_field_takes_the_place_of_the_hooks_and_the_hooks_others_stay() {
    // The hook derives ready, waiting_on and dependents; the schema says how ready is derived
    let schema = Schema::new()
        .kind(
            "task",
            kind()
                .derived_as("ready", "item.fields.status == 'todo'")
                .event(
                    "seen",
                    EventRule::new("true", "5").subject("'by the schema'"),
                ),
        )
        .hook(Rules { version: "1" });
    let mut store = Store::in_memory(schema).unwrap();
    let id = task(&mut store, "doing");
    transitions(&mut store, id, &["1000 todo ann"]);
    let fields = derived(&store, id);
    assert_eq!(fields["ready"], Scalar::Int(0));
    assert_eq!(fields["waiting_on"], Scalar::Int(0));
    let kinds: Vec<String> = store
        .events(&EventQuery::new())
        .unwrap()
        .into_iter()
        .map(|(_, e)| e.kind)
        .collect();
    assert_eq!(kinds, ["seen", "todo"]);
}

#[test]
fn a_lens_changes_an_expression_and_drops_an_event_and_the_index_follows() {
    let path_dir = tempdir();
    let path = path_dir.join("store");
    let parent = {
        let mut store = Store::open(&path, expression_schema()).unwrap();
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
            .derive_as("task", "open_subtasks", "size(neighbors) * 10")
            .drop_event("task", "completed")
            .add_event(
                "task",
                "touched",
                EventRule::new("true", "1").actor("item.fields.title"),
            ),
    );
    let mut store = Store::open(&path, changed).unwrap();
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
    let stored = Store::open(&path, Schema::stored()).unwrap();
    assert_eq!(open_subtasks(&stored, parent), Some(Scalar::Int(10)));
    assert_eq!(stored.events(&EventQuery::new()).unwrap(), events);
    drop(stored);
    std::fs::remove_dir_all(path_dir).unwrap();
}

#[test]
fn a_store_at_the_databases_head_derives_what_the_application_does_without_its_code() {
    let dir = tempdir();
    let path = dir.join("store");
    let (before, parent) = {
        let mut store = Store::open(&path, expression_schema()).unwrap();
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
    let stored = Store::open(&path, Schema::stored()).unwrap();
    assert_eq!(everything(&stored), before);
    assert_eq!(open_subtasks(&stored, parent), Some(Scalar::Int(1)));
    drop(stored);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn two_replicas_derive_the_same_from_expressions() {
    let (mut a, mut b) = (
        Store::in_memory(expression_schema()).unwrap(),
        Store::in_memory(expression_schema()).unwrap(),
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
    let bad_field = Schema::new().kind("task", KindSchema::new().derived_as("n", "now()"));
    let refused = Store::in_memory(bad_field.clone()).unwrap_err();
    assert!(
        matches!(&refused, Error::ExpressionRefused { kind, name, reason } if kind == "task" && name == "n" && reason.contains("now")),
        "{refused}"
    );
    // A refused first version is the refusal, whatever its lenses would say
    let refused = Store::in_memory(bad_field.lens(Lens::new().drop_field("task", "nothing", None)))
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
    let refused = Store::in_memory(bad_event).unwrap_err();
    assert!(
        matches!(&refused, Error::ExpressionRefused { name, reason, .. } if name == "e" && reason.starts_with("subject: ")),
        "{refused}"
    );
    let bad_group = Schema::new().kind(
        "task",
        KindSchema::new().event("g", EventRule::new("true", "1").group("(")),
    );
    let refused = Store::in_memory(bad_group).unwrap_err();
    assert!(
        matches!(&refused, Error::ExpressionRefused { name, reason, .. } if name == "g" && reason.starts_with("group: ")),
        "{refused}"
    );
    // In a lens, by the operation's position; the lenses after it aren't applied
    for (lens, reason) in [
        (
            Lens::new()
                .index("task", "title")
                .derive_as("task", "n", "("),
            "n: ",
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
        let refused = Store::in_memory(schema).unwrap_err();
        assert!(
            matches!(&refused, Error::LensRefused { op: 1, reason: r, .. } if r.starts_with(reason)),
            "{refused}"
        );
    }
}

#[test]
fn setschema_refuses_an_expression_and_writes_nothing() {
    let dir = tempdir();
    let mut store = Store::open(dir.join("store"), Schema::stored()).unwrap();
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
    let mut store = Store::open(dir.join("store"), Schema::stored()).unwrap();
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
    drop(store);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_concurrent_write_is_resolved_by_the_hook_and_pushed() {
    let dir = tempdir();
    let mut transport = FolderTransport::new(dir.join("shared"));
    let (mut a, mut b) = (store(), store());
    let id = task(&mut a, "todo");
    a.sync(&mut transport).unwrap();
    b.sync(&mut transport).unwrap();
    a.put(Change::update(id).set("status", "done")).unwrap();
    b.put(Change::update(id).set("status", "blocked")).unwrap();
    a.sync(&mut transport).unwrap();
    let report = b.sync(&mut transport).unwrap();
    assert_eq!(report.concurrent_writes.len(), 1);
    a.sync(&mut transport).unwrap();
    for store in [&a, &b] {
        let item = store.get(id).unwrap().unwrap();
        assert_eq!(status(&item), Some("done"));
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn the_readmes_derived_data_example_derives_what_it_says() {
    // As README.md's "Derived data" has it, on a store in memory
    let schema = Schema::new().kind(
        "task",
        KindSchema::new()
            .field("title", FieldType::Scalar)
            .field("done", FieldType::Scalar)
            .field("completed_at", FieldType::Scalar)
            .link("subtask_of", ["task"])
            .derived_as(
                "open_subtasks",
                "size(neighbors.filter(n, n.edge.rel == 'subtask_of' && n.edge.to == item.id \
                 && !n.item.deleted && !(has(n.item.fields.done) && n.item.fields.done)))",
            )
            .event(
                "completed",
                EventRule::new(
                    "has(item.fields.done) && item.fields.done",
                    "item.fields.completed_at",
                )
                .subject("item.fields.title"),
            ),
    );
    let mut store = Store::in_memory(schema).unwrap();
    let parent = store
        .put(Change::create("task").set("title", "Move house"))
        .unwrap();
    let van = subtask(&mut store, parent);
    subtask(&mut store, parent);
    store
        .put(
            Change::update(van)
                .set("done", true)
                .set("completed_at", 1_797_465_600_i64),
        )
        .unwrap();

    let open = store.derived(parent).unwrap();
    assert_eq!(
        open,
        BTreeMap::from([("open_subtasks".to_owned(), Scalar::Int(1))])
    );
    let finished = store
        .query(&Query::kind("task").eq("open_subtasks", 0))
        .unwrap();
    assert_eq!(finished.len(), 2, "the two subtasks have none");
    assert!(!finished.contains(&parent));
    let timeline = store.events(&EventQuery::new().kind("completed")).unwrap();
    assert_eq!(timeline.len(), 1);
    assert_eq!(timeline[0].0, van);
    assert_eq!(
        (timeline[0].1.time, timeline[0].1.subject.as_str()),
        (1_797_465_600, "sub")
    );
}

/// The export's line for the item `id`.
fn export_line(json: &str, id: ItemId) -> &str {
    json.lines()
        .find(|line| line.starts_with(&format!("{{\"id\":\"{id}\"")))
        .unwrap()
}

#[test]
fn a_derived_export_gives_what_the_hook_and_the_expressions_derive_from_the_documents() {
    let blocked = "neighbors.exists(n, n.edge.from == item.id && n.edge.rel == 'depends_on' \
        && !(has(n.item.fields.status) && n.item.fields.status == 'done'))";
    let schema = Schema::new()
        .kind("task", kind().derived_as("blocked", blocked))
        .hook(Rules { version: "1" });
    let mut store = Store::in_memory(schema).unwrap();
    let a = task(&mut store, "done");
    let b = store
        .put(
            Change::create("task")
                .set("status", "doing")
                .link("depends_on", a),
        )
        .unwrap();
    transitions(&mut store, b, &["5 doing ada"]);
    let c = store
        .put(
            Change::create("task")
                .set("status", "todo")
                .link("depends_on", b),
        )
        .unwrap();
    let mut out = Vec::new();
    store.export_items_derived(&[], &mut out).unwrap();
    let json = String::from_utf8(out).unwrap();
    // The hook's declared fields (not its undeclared one), the expression's, and the hook's events with their actor
    assert!(
        export_line(&json, b).ends_with(
            r#""derived":{"fields":{"blocked":false,"dependents":1,"ready":true,"waiting_on":0},"events":[{"event":"doing","time":5,"subject":"status","group":null,"actor":"ada"}]}},"#
        ),
        "{json}"
    );
    assert!(
        export_line(&json, c).ends_with(
            r#""derived":{"fields":{"blocked":true,"dependents":0,"ready":false,"waiting_on":1},"events":[]}}"#
        ),
        "{json}"
    );
    // Only the items asked for; and nothing derived without asking
    let mut out = Vec::new();
    store.export_items_derived(&[a], &mut out).unwrap();
    let json = String::from_utf8(out).unwrap();
    assert_eq!(json.matches("\"derived\"").count(), 1);
    assert!(
        export_line(&json, a).contains(r#""dependents":1"#),
        "{json}"
    );
    let mut out = Vec::new();
    store.export_items(&[], &mut out).unwrap();
    assert!(!String::from_utf8(out).unwrap().contains("derived"));
}

#[test]
fn a_derived_export_reads_what_a_sync_with_no_application_open_merged() {
    // A store that merges without indexing leaves the index behind: the export derives from the documents
    let remote = crate::store::memory_transport_tests::SharedTransport::default();
    let mut writer = Store::in_memory(expression_schema()).unwrap();
    let parent = writer
        .put(Change::create("task").set("title", "Trip"))
        .unwrap();
    subtask(&mut writer, parent);
    writer.sync(&mut remote.clone()).unwrap();
    let folder = tempdir();
    Store::open(&folder, Schema::merging_only())
        .unwrap()
        .sync(&mut remote.clone())
        .unwrap();
    // Read at the database's head, as `sidedb` reads it: its index has nothing, its documents everything
    let reader = Store::open_read_only(&folder).unwrap();
    assert_eq!(reader.query(&Query::kind("task")).unwrap(), []);
    let mut out = Vec::new();
    reader.export_items_derived(&[parent], &mut out).unwrap();
    let json = String::from_utf8(out).unwrap();
    assert!(
        json.contains(r#""derived":{"fields":{"open_subtasks":1},"events":[]}"#),
        "{json}"
    );
}

/// A hook that derives only for the kinds it names, and records each item it is asked to derive, by kind, with how
/// many neighbors it is given.
#[derive(Debug, Default)]
struct Recording {
    kinds: Option<&'static [&'static str]>,
    calls: std::sync::Arc<std::sync::Mutex<Vec<(String, usize)>>>,
}

impl Hook for Recording {
    fn version(&self) -> &'static str {
        "recording-1"
    }

    fn derive(&self, item: &Item, neighbors: &[Neighbor]) -> DerivedData {
        self.calls
            .lock()
            .unwrap()
            .push((item.kind().as_str().to_owned(), neighbors.len()));
        DerivedData::new()
            .field("neighbors", i64::try_from(neighbors.len()).unwrap())
            .event(Event::new(1, "derived"))
    }

    fn derives(&self, kind: &crate::Kind) -> bool {
        self.kinds
            .is_none_or(|kinds| kinds.contains(&kind.as_str()))
    }
}

fn sprint_schema(hook: Recording) -> Schema {
    Schema::new()
        .kind(
            "task",
            KindSchema::new()
                .field("status", FieldType::Scalar)
                .link("in", ["sprint"])
                .derived("neighbors"),
        )
        .kind("sprint", KindSchema::new().derived("neighbors"))
        .hook(hook)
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
fn a_neighbor_of_a_kind_the_hook_doesnt_derive_for_isnt_derived() {
    let hook = Recording {
        kinds: Some(&["task"]),
        ..Recording::default()
    };
    let calls = std::sync::Arc::clone(&hook.calls);
    let mut store = Store::in_memory(sprint_schema(hook)).unwrap();
    let (sprint, tasks) = sprint(&mut store, 3);
    calls.lock().unwrap().clear();

    store
        .put(Change::update(tasks[0]).set("status", "done"))
        .unwrap();
    // The task alone, with its one neighbor: the sprint and its other tasks are never derived nor read
    assert_eq!(*calls.lock().unwrap(), [("task".to_owned(), 1)]);
    assert_eq!(derived(&store, sprint), BTreeMap::new());
    assert_eq!(store.events(&EventQuery::new().item(sprint)).unwrap(), []);
    assert_eq!(derived(&store, tasks[0])["neighbors"], Scalar::Int(1));
}

#[test]
fn a_hook_that_names_no_kinds_derives_for_every_kind_as_before() {
    let hook = Recording::default();
    let calls = std::sync::Arc::clone(&hook.calls);
    let mut store = Store::in_memory(sprint_schema(hook)).unwrap();
    let (sprint, tasks) = sprint(&mut store, 3);
    calls.lock().unwrap().clear();

    store
        .put(Change::update(tasks[0]).set("status", "done"))
        .unwrap();
    let mut calls = calls.lock().unwrap().clone();
    calls.sort();
    assert_eq!(calls, [("sprint".to_owned(), 3), ("task".to_owned(), 1)]);
    assert_eq!(derived(&store, sprint)["neighbors"], Scalar::Int(3));
}

#[test]
fn a_merged_change_derives_the_item_and_its_neighbors_and_no_further() {
    let remote = crate::store::memory_transport_tests::SharedTransport::default();
    let mut writer = Store::in_memory(sprint_schema(Recording::default())).unwrap();
    let (sprint, tasks) = sprint(&mut writer, 3);
    writer.sync(&mut remote.clone()).unwrap();
    let hook = Recording::default();
    let calls = std::sync::Arc::clone(&hook.calls);
    let mut reader = Store::in_memory(sprint_schema(hook)).unwrap();
    reader.sync(&mut remote.clone()).unwrap();
    calls.lock().unwrap().clear();

    writer
        .put(Change::update(tasks[0]).set("status", "done"))
        .unwrap();
    writer.sync(&mut remote.clone()).unwrap();
    reader.sync(&mut remote.clone()).unwrap();
    // The task, and the sprint one link away with its tasks as neighbors: the other tasks, two links away, aren't
    let mut calls = calls.lock().unwrap().clone();
    calls.sort();
    assert_eq!(calls, [("sprint".to_owned(), 3), ("task".to_owned(), 1)]);
    assert_eq!(derived(&reader, sprint)["neighbors"], Scalar::Int(3));
}

#[test]
fn what_deriving_a_kind_reads_follows_the_hook_and_the_expressions() {
    let by_neighbors = "size(neighbors)";
    let by_item = "size(item.fields)";
    let hook_for = |kinds: &'static [&'static str]| Recording {
        kinds: Some(kinds),
        ..Recording::default()
    };
    let cases = [
        // (the kind's expressions, the hook, what deriving it reads)
        (KindSchema::new(), None, DeriveScope::Nothing),
        (
            KindSchema::new().derived("by_hook"),
            None,
            DeriveScope::Nothing,
        ),
        (KindSchema::new(), Some(hook_for(&[])), DeriveScope::Nothing),
        (
            KindSchema::new(),
            Some(hook_for(&["sprint"])),
            DeriveScope::Neighbors,
        ),
        (
            KindSchema::new(),
            Some(Recording::default()),
            DeriveScope::Neighbors,
        ),
        (
            KindSchema::new().derived_as("n", by_item),
            None,
            DeriveScope::Item,
        ),
        (
            KindSchema::new().event("e", EventRule::new("true", "1")),
            None,
            DeriveScope::Item,
        ),
        (
            KindSchema::new().derived_as("n", by_item),
            Some(hook_for(&[])),
            DeriveScope::Item,
        ),
        (
            KindSchema::new().derived_as("n", by_neighbors),
            None,
            DeriveScope::Neighbors,
        ),
        (
            KindSchema::new()
                .derived_as("n", by_item)
                .event("e", EventRule::new("size(neighbors) > 0", "1")),
            Some(hook_for(&[])),
            DeriveScope::Neighbors,
        ),
        (
            KindSchema::new().derived_as("n", by_item),
            Some(hook_for(&["sprint"])),
            DeriveScope::Neighbors,
        ),
        // An expression that doesn't compile derives nothing
        (
            KindSchema::new().derived_as("n", "("),
            None,
            DeriveScope::Nothing,
        ),
    ];
    for (i, (kind, hook, scope)) in cases.into_iter().enumerate() {
        let mut schema = Schema::new().kind("sprint", kind);
        if let Some(hook) = hook {
            schema = schema.hook(hook);
        }
        assert_eq!(
            DeriveScope::of(&schema, &"sprint".into()),
            scope,
            "case {i}"
        );
    }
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
                .derived_as(
                    "done",
                    "has(item.fields.status) && item.fields.status == 'done'",
                ),
        )
        .kind(
            "sprint",
            KindSchema::new()
                .field("name", FieldType::Scalar)
                .derived_as("label", "'Sprint ' + item.fields.name")
                .event("named", EventRule::new("has(item.fields.name)", "1")),
        );
    let mut store = Store::in_memory(schema).unwrap();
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
        store.events(&EventQuery::new().item(sprint)).unwrap(),
        [(sprint, Event::new(1, "named"))]
    );
}

#[test]
fn a_derived_export_leaves_out_a_kind_the_hook_doesnt_derive_for() {
    let hook = Recording {
        kinds: Some(&["task"]),
        ..Recording::default()
    };
    let mut store = Store::in_memory(sprint_schema(hook)).unwrap();
    let (sprint, tasks) = sprint(&mut store, 2);
    let mut out = Vec::new();
    store
        .export_items_derived(&[sprint, tasks[0]], &mut out)
        .unwrap();
    let json = String::from_utf8(out).unwrap();
    assert!(
        export_line(&json, sprint).contains(r#""derived":{"fields":{},"events":[]}"#),
        "{json}"
    );
    assert!(
        export_line(&json, tasks[0]).contains(r#""fields":{"neighbors":1}"#),
        "{json}"
    );
}

#[test]
fn a_neighbors_derived_field_that_no_longer_has_a_value_is_gone() {
    // A neighbor isn't written, only derived again: what it no longer derives must go from the index too
    let schema = Schema::new().kind(
        "task",
        KindSchema::new()
            .link("depends_on", ["task"])
            .derived_as("depended_on", "size(neighbors) > 0 ? 'yes' : null"),
    );
    let mut store = Store::in_memory(schema).unwrap();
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
