//! Aggregates (ADR-008): kept from each linking item's part, the same as a rebuild, on every replica.

use std::collections::BTreeMap;

use super::{ChangedItems, targets};
use crate::schema::Schema;
use crate::store::Store;
use crate::{
    Aggregate, Change, Error, FieldType, ItemId, KindSchema, Lens, Query, Scalar, SchemaChange,
    Value,
};

const DONE: &str = "has(item.fields.status) && item.fields.status == 'done'";

/// Tasks in sprints: each sprint counts its tasks, those done and those open, and sums their points.
fn schema() -> Schema {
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
                .field("name", FieldType::Scalar)
                .aggregate("tasks", Aggregate::count("task", "in"))
                .aggregate("done", Aggregate::count("task", "in").when(DONE))
                .aggregate(
                    "open",
                    Aggregate::count("task", "in").when(format!("!({DONE})")),
                )
                .aggregate("points", Aggregate::sum("task", "in", "item.fields.points")),
        )
}

fn store() -> Store {
    Store::in_memory(schema()).unwrap()
}

fn sprint(store: &mut Store) -> ItemId {
    store
        .put(Change::create("sprint").set("name", "4"))
        .unwrap()
}

fn task(store: &mut Store, sprint: ItemId, status: &str, points: i64) -> ItemId {
    store
        .put(
            Change::create("task")
                .set("status", status)
                .set("points", points)
                .link("in", sprint),
        )
        .unwrap()
}

/// The sprint's aggregates: tasks, done, open and points.
fn totals(store: &Store, sprint: ItemId) -> [Option<Scalar>; 4] {
    let derived = store.derived(sprint).unwrap();
    ["tasks", "done", "open", "points"].map(|name| derived.get(name).cloned())
}

fn ints(tasks: i64, done: i64, open: i64, points: i64) -> [Option<Scalar>; 4] {
    [tasks, done, open, points].map(|n| Some(Scalar::Int(n)))
}

/// Every item's derived fields, aggregates included.
fn everything(store: &Store) -> Vec<(ItemId, BTreeMap<String, Scalar>)> {
    store
        .query(&Query::all().with_deleted())
        .unwrap()
        .into_iter()
        .map(|id| (id, store.derived(id).unwrap()))
        .collect()
}

/// What a store built from scratch from `store`'s documents derives: every part and total computed again.
fn rebuilt(store: &Store) -> Vec<(ItemId, BTreeMap<String, Scalar>)> {
    let mut fresh = Store::in_memory(schema()).unwrap();
    for id in store.query(&Query::all().with_deleted()).unwrap() {
        fresh.merge(id, &store.snapshot(id)).unwrap().unwrap();
    }
    everything(&fresh)
}

#[test]
fn a_sprint_with_no_tasks_has_every_total_at_zero() {
    let mut store = store();
    let sprint = sprint(&mut store);
    assert_eq!(totals(&store, sprint), ints(0, 0, 0, 0));
}

#[test]
fn totals_follow_each_tasks_writes() {
    let mut store = store();
    let sprint = sprint(&mut store);
    let first = task(&mut store, sprint, "todo", 3);
    assert_eq!(totals(&store, sprint), ints(1, 0, 1, 3));
    let second = task(&mut store, sprint, "todo", 5);
    assert_eq!(totals(&store, sprint), ints(2, 0, 2, 8));
    store
        .put(Change::update(first).set("status", "done"))
        .unwrap();
    assert_eq!(totals(&store, sprint), ints(2, 1, 1, 8));
    store.put(Change::update(second).set("points", 1)).unwrap();
    assert_eq!(totals(&store, sprint), ints(2, 1, 1, 4));
    // The sprint's own write keeps its totals
    store.put(Change::update(sprint).set("name", "5")).unwrap();
    assert_eq!(totals(&store, sprint), ints(2, 1, 1, 4));
    assert_eq!(everything(&store), rebuilt(&store));
}

#[test]
fn a_sum_takes_numbers_alone_and_turns_double_with_one() {
    let mut store = store();
    let sprint = sprint(&mut store);
    let task = task(&mut store, sprint, "todo", 2);
    let cases = [
        // (the second task's points, the sum)
        (Scalar::Float(0.5), Scalar::Float(2.5)),
        (Scalar::String("lots".into()), Scalar::Int(2)),
        (Scalar::Bool(true), Scalar::Int(2)),
        (Scalar::Null, Scalar::Int(2)),
        (Scalar::Int(-7), Scalar::Int(-5)),
        // An integer sum past i64 is a double, not a failed write: 2^63 + 1, to a double's precision
        (
            Scalar::Int(i64::MAX),
            Scalar::Float(9.223_372_036_854_776e18),
        ),
    ];
    let other = store
        .put(Change::create("task").link("in", sprint))
        .unwrap();
    for (points, sum) in cases {
        store
            .put(Change::update(other).set("points", points.clone()))
            .unwrap();
        assert_eq!(
            store.derived(sprint).unwrap()["points"],
            sum,
            "points {points:?}"
        );
    }
    // A task without points adds nothing, and still counts
    store.put(Change::update(task).unset("points")).unwrap();
    assert_eq!(store.derived(sprint).unwrap()["tasks"], Scalar::Int(2));
}

#[test]
fn a_task_counts_where_it_links_and_once_however_many_links() {
    let mut store = store();
    let (one, two) = (sprint(&mut store), sprint(&mut store));
    let id = store.put(Change::create("task").set("points", 1)).unwrap();
    assert_eq!(totals(&store, one), ints(0, 0, 0, 0));
    // Starts to link
    store.put(Change::update(id).link("in", one)).unwrap();
    assert_eq!(totals(&store, one), ints(1, 0, 1, 1));
    // A second link to the same sprint, as two replicas linking it apart leave: counted once
    store.put(Change::update(id).link("in", one)).unwrap();
    assert_eq!(store.get(id).unwrap().unwrap().links().count(), 2);
    assert_eq!(totals(&store, one), ints(1, 0, 1, 1));
    // Moves to the other sprint
    let links: Vec<_> = store
        .get(id)
        .unwrap()
        .unwrap()
        .links()
        .map(|(l, _)| l)
        .collect();
    let mut change = Change::update(id).link("in", two);
    for link in links {
        change = change.unlink(link);
    }
    store.put(change).unwrap();
    assert_eq!(totals(&store, one), ints(0, 0, 0, 0));
    assert_eq!(totals(&store, two), ints(1, 0, 1, 1));
    // Stops linking
    let link = store.get(id).unwrap().unwrap().links().next().unwrap().0;
    store.put(Change::update(id).unlink(link)).unwrap();
    assert_eq!(totals(&store, two), ints(0, 0, 0, 0));
    assert_eq!(everything(&store), rebuilt(&store));
}

#[test]
fn a_deleted_task_counts_nothing_until_restored() {
    let mut store = store();
    let sprint = sprint(&mut store);
    let id = task(&mut store, sprint, "done", 4);
    store.put(Change::update(id).delete()).unwrap();
    assert_eq!(totals(&store, sprint), ints(0, 0, 0, 0));
    store.put(Change::update(id).restore()).unwrap();
    assert_eq!(totals(&store, sprint), ints(1, 1, 0, 4));
}

#[test]
fn only_the_relation_and_the_kind_named_count() {
    let schema = Schema::new()
        .kind(
            "task",
            KindSchema::new()
                .link("in", ["sprint"])
                .link("about", ["sprint"]),
        )
        .kind("note", KindSchema::new().link("in", ["sprint"]))
        .kind(
            "sprint",
            KindSchema::new().aggregate("tasks", Aggregate::count("task", "in")),
        );
    let mut store = Store::in_memory(schema).unwrap();
    let sprint = store.put(Change::create("sprint")).unwrap();
    store
        .put(Change::create("task").link("about", sprint))
        .unwrap();
    store
        .put(Change::create("note").link("in", sprint))
        .unwrap();
    // The sprint links to a task of its own: an aggregate is over the items linking to it, never those it links to
    assert_eq!(store.derived(sprint).unwrap()["tasks"], Scalar::Int(0));
    store
        .put(Change::create("task").link("in", sprint))
        .unwrap();
    assert_eq!(store.derived(sprint).unwrap()["tasks"], Scalar::Int(1));
}

#[test]
fn a_sprint_arriving_after_its_tasks_has_their_totals() {
    let mut writer = store();
    let sprint = sprint(&mut writer);
    let tasks = [
        task(&mut writer, sprint, "done", 2),
        task(&mut writer, sprint, "todo", 3),
    ];
    // The tasks first, linking to a sprint the reader doesn't have yet, then the sprint
    let mut reader = store();
    for id in tasks {
        reader.merge(id, &writer.snapshot(id)).unwrap().unwrap();
    }
    assert!(reader.derived(sprint).unwrap().is_empty());
    reader
        .merge(sprint, &writer.snapshot(sprint))
        .unwrap()
        .unwrap();
    assert_eq!(totals(&reader, sprint), ints(2, 1, 1, 5));
}

#[test]
fn two_replicas_changing_one_task_apart_count_it_once() {
    let mut a = store();
    let sprint = sprint(&mut a);
    let id = task(&mut a, sprint, "todo", 1);
    let mut b = store();
    for item in [sprint, id] {
        b.merge(item, &a.snapshot(item)).unwrap().unwrap();
    }
    // A sets it done, B starts it: both read it as open
    a.put(Change::update(id).set("status", "done")).unwrap();
    b.put(Change::update(id).set("status", "doing")).unwrap();
    for item in [sprint, id] {
        let (from_a, from_b) = (a.snapshot(item), b.snapshot(item));
        a.merge(item, &from_b).unwrap().unwrap();
        b.merge(item, &from_a).unwrap().unwrap();
    }
    assert_eq!(everything(&a), everything(&b));
    // One status was kept, whichever: the task counts once, done or open by it
    let kept_done =
        a.get(id).unwrap().unwrap().field("status") == Some(&Value::Scalar("done".into()));
    let (done, open) = if kept_done { (1, 0) } else { (0, 1) };
    assert_eq!(totals(&a, sprint), ints(1, done, open, 1));
    assert_eq!(everything(&a), rebuilt(&a));
}

#[test]
fn aggregates_are_queried_like_derived_fields() {
    let mut store = store();
    let (finished, busy, empty) = (sprint(&mut store), sprint(&mut store), sprint(&mut store));
    task(&mut store, finished, "done", 1);
    task(&mut store, busy, "todo", 1);
    let mut found = store.query(&Query::kind("sprint").eq("open", 0)).unwrap();
    found.sort();
    let mut expected = vec![finished, empty];
    expected.sort();
    assert_eq!(found, expected);
    assert_eq!(
        store.query(&Query::kind("sprint").eq("open", 1)).unwrap(),
        [busy]
    );
}

#[test]
fn a_tasks_write_never_derives_its_sprint_for_an_aggregate() {
    let mut store = store();
    let sprint = sprint(&mut store);
    let id = task(&mut store, sprint, "todo", 1);
    let before = store.get(id).unwrap();
    store.put(Change::update(id).set("status", "done")).unwrap();
    let mut changed = ChangedItems::default();
    changed.wrote(id, before);
    // The sprint holds aggregates and nothing else: it isn't read, only its totals summed
    assert_eq!(
        targets(&store.conn, &schema(), &changed).unwrap(),
        [id].into()
    );
    assert_eq!(totals(&store, sprint), ints(1, 1, 0, 1));
}

#[test]
fn a_kinds_rename_follows_into_the_aggregates_over_it() {
    let renamed = schema().lens(Lens::new().rename_kind("task", "story"));
    let mut store = Store::in_memory(renamed).unwrap();
    let sprint = store.put(Change::create("sprint")).unwrap();
    store
        .put(
            Change::create("story")
                .set("status", "done")
                .link("in", sprint),
        )
        .unwrap();
    assert_eq!(store.derived(sprint).unwrap()["done"], Scalar::Int(1));
}

#[test]
fn a_lens_adds_and_drops_an_aggregate_and_the_index_follows() {
    let dir = std::env::temp_dir().join(format!("sidedb-aggregate-{}", ItemId::generate()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("store");
    let (sprint, id) = {
        let mut store = Store::open(&path, schema()).unwrap();
        let sprint = sprint(&mut store);
        let id = task(&mut store, sprint, "done", 2);
        (sprint, id)
    };
    let lens = Lens::new()
        .drop_aggregate("sprint", "points")
        .add_aggregate(
            "sprint",
            "big",
            Aggregate::count("task", "in").when("item.fields.points > 1"),
        )
        .add_aggregate(
            "sprint",
            "doubled",
            Aggregate::sum("task", "in", "item.fields.points * 2"),
        );
    let store = Store::open(&path, schema().lens(lens)).unwrap();
    let derived = store.derived(sprint).unwrap();
    assert!(!derived.contains_key("points"));
    assert_eq!(derived["big"], Scalar::Int(1));
    assert_eq!(derived["doubled"], Scalar::Int(4));
    assert!(store.derived(id).unwrap().is_empty());
    drop(store);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn an_application_schema_with_a_refused_aggregate_doesnt_open() {
    let sprint = |aggregate: Aggregate| {
        Schema::new()
            .kind(
                "task",
                KindSchema::new()
                    .field("status", FieldType::Scalar)
                    .link("in", ["sprint"])
                    .link("about", ["epic"]),
            )
            .kind("epic", KindSchema::new())
            .kind(
                "sprint",
                KindSchema::new()
                    .field("name", FieldType::Scalar)
                    .derived("label", "'x'")
                    .aggregate("n", aggregate),
            )
    };
    let named = |name: &str| {
        Schema::new()
            .kind("task", KindSchema::new().link("in", ["sprint"]))
            .kind(
                "sprint",
                KindSchema::new()
                    .field("name", FieldType::Scalar)
                    .derived("label", "'x'")
                    .aggregate(name, Aggregate::count("task", "in")),
            )
    };
    let cases = [
        // (the schema, what the refusal says)
        (
            sprint(Aggregate::count("task", "in").when("size(neighbors) > 0")),
            "when: neighbors isn't known",
        ),
        (
            sprint(Aggregate::sum(
                "task",
                "in",
                "has(item.fields.x) ? size(neighbors) : 1",
            )),
            "value: neighbors isn't known",
        ),
        (
            sprint(Aggregate::count("task", "in").when("now() > 0")),
            "when: now() isn't a function",
        ),
        (
            sprint(Aggregate::sum("task", "in", "points")),
            "value: points isn't known",
        ),
        (sprint(Aggregate::count("task", "in").when("(")), "when: "),
        (
            sprint(Aggregate::count("bug", "in")),
            "there is no kind bug",
        ),
        (
            sprint(Aggregate::count("task", "blocks")),
            "kind task has no link relation blocks",
        ),
        (
            sprint(Aggregate::count("task", "about")),
            "a link of task's about can't point to a sprint",
        ),
        (named("name"), "sprint has a field or a derived field name"),
        (
            named("label"),
            "sprint has a field or a derived field label",
        ),
    ];
    for (schema, says) in cases {
        let refused = Store::in_memory(schema).unwrap_err();
        assert!(
            matches!(&refused, Error::ExpressionRefused { kind, name, reason } if kind == "sprint" && (name == "n" || name == "name" || name == "label") && reason.contains(says)),
            "{says}: {refused}"
        );
    }
    // A relation that may point to any kind may point to the sprint
    let any = Schema::new()
        .kind("task", KindSchema::new().link("in", Vec::<&str>::new()))
        .kind(
            "sprint",
            KindSchema::new().aggregate("n", Aggregate::count("task", "in")),
        );
    Store::in_memory(any).unwrap();
}

#[test]
fn a_lens_leaving_an_aggregate_without_its_kind_or_relation_is_refused() {
    let cases = [
        (Lens::new().drop_kind("task"), "there is no kind task"),
        (
            Lens::new().drop_link("task", "in"),
            "kind task has no link relation in",
        ),
        (
            Lens::new().add_aggregate(
                "sprint",
                "x",
                Aggregate::count("task", "in").when("neighbors"),
            ),
            "neighbors isn't known",
        ),
        (
            Lens::new().add_aggregate("sprint", "done", Aggregate::count("task", "in")),
            "kind sprint has an aggregate done",
        ),
        (
            Lens::new().drop_aggregate("sprint", "nothing"),
            "kind sprint has no aggregate nothing",
        ),
    ];
    for (lens, says) in cases {
        let refused = Store::in_memory(schema().lens(lens)).unwrap_err();
        assert!(refused.to_string().contains(says), "{says}: {refused}");
    }
}

#[test]
fn a_schema_update_checks_aggregates_and_keeps_them_in_json() {
    let mut store = Store::in_memory(Schema::stored()).unwrap();
    let refused = SchemaChange::from_json(
        r#"{"kinds":{"task":{"links":{"in":["sprint"]}},"sprint":{"aggregates":{"n":{"count":{"kind":"bug","rel":"in"}}}}}}"#,
    )
    .unwrap();
    let error = store.set_schema(&refused).unwrap_err();
    assert!(
        matches!(&error, Error::ExpressionRefused { kind, name, reason } if kind == "sprint" && name == "n" && reason.contains("no kind bug")),
        "{error}"
    );
    let first = SchemaChange::from_json(
        r#"{"kinds":{"task":{"fields":{"points":"scalar"},"links":{"in":["sprint"]}},"sprint":{"aggregates":{"tasks":{"count":{"kind":"task","rel":"in"}},"points":{"sum":{"kind":"task","rel":"in","value":"item.fields.points"}}}}}}"#,
    )
    .unwrap();
    store.set_schema(&first).unwrap();
    // A count with a value, or both a count and a sum, isn't an aggregate
    for json in [
        r#"{"lens":[{"op":"add_aggregate","kind":"sprint","aggregate":"x","count":{"kind":"task","rel":"in","value":"1"}}]}"#,
        r#"{"lens":[{"op":"add_aggregate","kind":"sprint","aggregate":"x"}]}"#,
        r#"{"lens":[{"op":"add_aggregate","kind":"sprint","aggregate":"x","count":{"kind":"task","rel":"in"},"sum":{"kind":"task","rel":"in","value":"1"}}]}"#,
    ] {
        let refused = SchemaChange::from_json(json).and_then(|change| store.set_schema(&change));
        assert!(refused.is_err(), "{json}");
    }
    let lens = SchemaChange::from_json(
        r#"{"lens":[{"op":"drop_aggregate","kind":"sprint","aggregate":"tasks"},{"op":"add_aggregate","kind":"sprint","aggregate":"big","count":{"kind":"task","rel":"in","when":"item.fields.points > 1"}},{"op":"add_aggregate","kind":"sprint","aggregate":"tripled","sum":{"kind":"task","rel":"in","value":"item.fields.points * 3"}}]}"#,
    )
    .unwrap();
    let error = store.set_schema(
        &SchemaChange::from_json(r#"{"lens":[{"op":"drop_link","kind":"task","rel":"in"}]}"#)
            .unwrap(),
    );
    assert!(
        matches!(&error, Err(Error::ExpressionRefused { reason, .. }) if reason.contains("no link relation in")),
        "{error:?}"
    );
    store.set_schema(&lens).unwrap();
    let sprint = store.put(Change::create("sprint")).unwrap();
    store
        .put(Change::create("task").set("points", 3).link("in", sprint))
        .unwrap();
    assert_eq!(
        store.derived(sprint).unwrap(),
        BTreeMap::from([
            ("big".to_owned(), Scalar::Int(1)),
            ("points".to_owned(), Scalar::Int(3)),
            ("tripled".to_owned(), Scalar::Int(9)),
        ])
    );
}

#[test]
fn an_aggregate_reads_and_writes_as_json() {
    let cases = [
        (
            Aggregate::count("task", "in"),
            r#"{"count":{"kind":"task","rel":"in"}}"#,
        ),
        (
            Aggregate::count("task", "in").when("true"),
            r#"{"count":{"kind":"task","rel":"in","when":"true"}}"#,
        ),
        (
            Aggregate::sum("task", "in", "1").when("true"),
            r#"{"sum":{"kind":"task","rel":"in","value":"1","when":"true"}}"#,
        ),
    ];
    for (aggregate, json) in cases {
        assert_eq!(serde_json::to_string(&aggregate).unwrap(), json);
        assert_eq!(serde_json::from_str::<Aggregate>(json).unwrap(), aggregate);
    }
    for refused in [
        r#"{"count":{"kind":"task","rel":"in","value":"1"}}"#,
        r#"{"sum":{"kind":"task","rel":"in"}}"#,
        r#"{"max":{"kind":"task","rel":"in"}}"#,
    ] {
        assert!(
            serde_json::from_str::<Aggregate>(refused).is_err(),
            "{refused}"
        );
    }
}
