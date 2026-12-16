use std::collections::BTreeMap;
use std::num::NonZeroU64;

use crate::query::Direction;
use crate::{
    Change, ConcurrentWrite, DerivedData, Error, Event, EventQuery, FieldType, FolderTransport,
    Hook, Item, ItemId, KindSchema, Neighbor, Query, Scalar, Schema, Store, Value,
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
                derived = derived.event(
                    Event::new(time.parse().unwrap(), status)
                        .actor(actor)
                        .what("status"),
                );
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
        Event::new(9000, "done").actor("bob").what("status")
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
    let path = dir.join("items.sqlite");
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
