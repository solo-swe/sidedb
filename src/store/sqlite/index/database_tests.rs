mod plan_tests;

use std::collections::BTreeMap;

use crate::schema::Schema;
use crate::store::Store;
use crate::{
    Change, Condition, Direction, Error, FieldType, ItemId, KindSchema, Order, Query, Scalar,
    SchemaChange, SearchQuery,
};

fn task_schema() -> KindSchema {
    KindSchema::new()
        .field("title", FieldType::Scalar)
        .field("status", FieldType::Scalar)
        .field("sprint", FieldType::Scalar)
        .field("estimate", FieldType::Scalar)
        .field("tags", FieldType::Scalar)
        .field("votes", FieldType::Counter)
        .field("description", FieldType::Text)
        .field("secret", FieldType::Text)
        .index("status")
        .index("sprint")
        .index("estimate")
        .index("tags")
        .index("votes")
        .search("title")
        .search("description")
        .link("depends_on", ["task"])
}

fn schema() -> Schema {
    Schema::new().kind("task", task_schema()).kind(
        "review",
        KindSchema::new()
            .field("status", FieldType::Scalar)
            .index("status"),
    )
}

fn store() -> Store {
    Store::in_memory(schema()).unwrap()
}

fn task(store: &mut Store, status: &str, sprint: &str) -> ItemId {
    store
        .put(
            Change::create("task")
                .set("status", status)
                .set("sprint", sprint),
        )
        .unwrap()
}

#[test]
fn a_query_by_kind_lists_that_kind_in_creation_order() {
    let mut store = store();
    let a = task(&mut store, "todo", "S1");
    let review = store
        .put(Change::create("review").set("status", "todo"))
        .unwrap();
    let b = task(&mut store, "done", "S1");
    assert_eq!(store.query(&Query::kind("task")).unwrap(), [a, b]);
    assert_eq!(store.query(&Query::kind("review")).unwrap(), [review]);
    assert_eq!(store.query(&Query::kind("comment")).unwrap(), []);
    assert_eq!(store.query(&Query::all()).unwrap(), [a, review, b]);
}

#[test]
fn an_empty_store_lists_nothing() {
    let store = store();
    assert_eq!(store.query(&Query::all()).unwrap(), []);
    assert_eq!(store.search("anything").unwrap(), []);
}

#[test]
fn conditions_on_indexed_fields_all_apply() {
    let mut store = store();
    let todo_s1 = task(&mut store, "todo", "S1");
    let doing_s1 = task(&mut store, "in_progress", "S1");
    let _todo_s2 = task(&mut store, "todo", "S2");
    let _done_s1 = task(&mut store, "done", "S1");
    let open = || [Scalar::from("todo"), Scalar::from("in_progress")];
    let cases: Vec<(Query, Vec<ItemId>)> = vec![
        (
            Query::kind("task").eq("status", "todo").eq("sprint", "S1"),
            vec![todo_s1],
        ),
        (
            Query::kind("task")
                .is_in("status", open())
                .eq("sprint", "S1"),
            vec![todo_s1, doing_s1],
        ),
        (
            Query::kind("task").is_in("status", [Scalar::from("in_progress")]),
            vec![doing_s1],
        ),
        (Query::kind("task").is_in("status", []), vec![]),
        (Query::kind("task").eq("status", "blocked"), vec![]),
        // The same field and value on another kind
        (Query::kind("review").eq("status", "todo"), vec![]),
    ];
    for (query, expected) in cases {
        assert_eq!(store.query(&query).unwrap(), expected, "{query:?}");
    }
}

#[test]
fn a_text_is_never_indexed_nor_numbers_searched() {
    // A schema that asks for what can't be done: the store indexes and searches what it can, and nothing else
    let schema = Schema::new().kind(
        "note",
        KindSchema::new()
            .field("body", FieldType::Text)
            .field("rank", FieldType::Scalar)
            .field("votes", FieldType::Counter)
            .index("body")
            .search("rank")
            .search("votes"),
    );
    let mut store = Store::in_memory(schema).unwrap();
    store
        .put(
            Change::create("note")
                .set_text("body", "hello")
                .set("rank", 42)
                .increment("votes", 3.0),
        )
        .unwrap();
    assert_eq!(
        store
            .query(&Query::kind("note").eq("body", "hello"))
            .unwrap(),
        []
    );
    assert_eq!(store.query(&Query::kind("note").empty("body")).unwrap(), []);
    assert_eq!(store.search("42").unwrap(), []);
    assert_eq!(store.search("3").unwrap(), []);
}

#[test]
fn a_condition_on_a_field_that_isnt_indexed_matches_nothing() {
    let mut store = store();
    store
        .put(Change::create("task").set("title", "Sign-in page"))
        .unwrap();
    assert_eq!(
        store
            .query(&Query::kind("task").eq("title", "Sign-in page"))
            .unwrap(),
        []
    );
}

#[test]
fn numbers_compare_by_value_and_null_matches_null() {
    let mut store = store();
    let two = store
        .put(Change::create("task").set("estimate", 2))
        .unwrap();
    let half = store
        .put(Change::create("task").set("estimate", 0.5))
        .unwrap();
    let none = store
        .put(Change::create("task").set("estimate", Scalar::Null))
        .unwrap();
    let flagged = store
        .put(Change::create("task").set("estimate", true))
        .unwrap();
    let cases: Vec<(Scalar, Vec<ItemId>)> = vec![
        (Scalar::Float(2.0), vec![two]),
        (Scalar::Int(2), vec![two]),
        (Scalar::Float(0.5), vec![half]),
        (Scalar::Null, vec![none]),
        (Scalar::Bool(true), vec![flagged]),
        (Scalar::from("2"), vec![]),
    ];
    for (value, expected) in cases {
        let query = Query::kind("task").eq("estimate", value.clone());
        assert_eq!(store.query(&query).unwrap(), expected, "{value:?}");
    }
    let either = Query::kind("task").is_in("estimate", [Scalar::Null, Scalar::Int(2)]);
    assert_eq!(store.query(&either).unwrap(), [two, none]);
}

#[test]
fn a_scalars_list_is_found_by_its_elements_and_a_map_by_nothing() {
    let mut store = store();
    let tags = |value: Scalar| Query::kind("task").eq("tags", value);
    let empty = Query::kind("task").empty("tags");
    let list = Scalar::List(vec!["a".into(), "b".into()]);
    let id = store
        .put(Change::create("task").set("tags", list.clone()))
        .unwrap();
    assert_eq!(store.query(&tags("a".into())).unwrap(), [id]);
    assert_eq!(store.query(&tags("b".into())).unwrap(), [id]);
    assert_eq!(store.query(&tags(list)).unwrap(), [], "a whole list");
    assert_eq!(store.query(&empty).unwrap(), []);

    let map = Scalar::Map(BTreeMap::from([("a".to_owned(), "a".into())]));
    store
        .put(Change::update(id).set("tags", map.clone()))
        .unwrap();
    for value in [map, "a".into()] {
        assert_eq!(store.query(&tags(value)).unwrap(), []);
    }
    assert_eq!(store.query(&empty).unwrap(), [], "a map is something");

    store
        .put(Change::update(id).set("tags", Scalar::List(Vec::new())))
        .unwrap();
    assert_eq!(store.query(&empty).unwrap(), [id]);

    store.put(Change::update(id).set("tags", "a")).unwrap();
    assert_eq!(store.query(&tags("a".into())).unwrap(), [id]);
    assert_eq!(store.query(&tags("b".into())).unwrap(), []);
}

fn labeled_schema() -> Schema {
    Schema::new()
        .kind(
            "task",
            KindSchema::new()
                .field("labels", FieldType::List)
                .field("status", FieldType::Scalar)
                .index("labels")
                .index("status"),
        )
        .kind(
            "note",
            KindSchema::new()
                .field("labels", FieldType::List)
                .index("labels"),
        )
}

fn labeled(store: &mut Store, kind: &str, labels: &[Scalar]) -> ItemId {
    let mut change = Change::create(kind);
    for label in labels {
        change = change.push("labels", label.clone());
    }
    store.put(change).unwrap()
}

#[test]
fn a_list_is_found_by_each_of_its_elements_whole() {
    let mut store = Store::in_memory(labeled_schema()).unwrap();
    let ui = labeled(&mut store, "task", &["ui".into()]);
    let kit = labeled(&mut store, "task", &["ui-kit".into(), "spike-2".into()]);
    let both = labeled(
        &mut store,
        "task",
        &["ui".into(), "spike-2".into(), "ui".into()],
    );
    let odd = labeled(
        &mut store,
        "task",
        &[
            Scalar::Null,
            Scalar::Int(2),
            Scalar::Bool(true),
            Scalar::Float(f64::NAN),
            Scalar::List(vec!["nested".into()]),
            Scalar::Map(BTreeMap::from([("text".to_owned(), "inner".into())])),
        ],
    );
    let maps = labeled(&mut store, "task", &[Scalar::Map(BTreeMap::new())]);
    let none = labeled(&mut store, "task", &[]);
    let other_kind = labeled(&mut store, "note", &["ui".into()]);
    let tasks = || Query::kind("task");
    let any = |values: &[&str]| tasks().is_in("labels", values.iter().map(|v| Scalar::from(*v)));
    let cases: Vec<(Query, Vec<ItemId>)> = vec![
        (tasks().eq("labels", "ui"), vec![ui, both]),
        (tasks().eq("labels", "ui-kit"), vec![kit]),
        (tasks().eq("labels", "spike"), vec![]),
        (tasks().eq("labels", "UI"), vec![]),
        // In two of the values: listed once
        (any(&["ui", "spike-2"]), vec![ui, kit, both]),
        (any(&[]), vec![]),
        // Every condition applies: the items with both elements
        (
            tasks().eq("labels", "ui").eq("labels", "spike-2"),
            vec![both],
        ),
        (tasks().eq("labels", 2.0), vec![odd]),
        (tasks().eq("labels", true), vec![odd]),
        (tasks().eq("labels", "nested"), vec![]),
        (tasks().eq("labels", "inner"), vec![]),
        // How many entries a list has isn't a value of it
        (tasks().eq("labels", 1), vec![odd]),
        (tasks().empty("labels"), vec![none]),
        (tasks().eq("labels", Scalar::Null), vec![none]),
        (
            tasks().is_in("labels", [Scalar::Null, "ui-kit".into()]),
            vec![kit, none],
        ),
        (tasks().with_deleted().empty("labels"), vec![none]),
        (Query::all().eq("labels", "ui"), vec![ui, both, other_kind]),
        (Query::all().empty("labels"), vec![none]),
        // Only tasks have a status; nothing has an owner
        (
            Query::all().empty("status"),
            vec![ui, kit, both, odd, maps, none],
        ),
        (Query::all().empty("owner"), vec![]),
        (Query::kind("note").empty("status"), vec![]),
    ];
    for (query, expected) in cases {
        assert_eq!(store.query(&query).unwrap(), expected, "{query:?}");
        assert_eq!(store.count(&query).unwrap(), expected.len(), "{query:?}");
        let paged = store.query(&query.clone().limit(1)).unwrap();
        assert_eq!(paged, expected[..expected.len().min(1)], "{query:?}");
    }
}

#[test]
fn any_of_several_conditions_lists_once_each_item_that_one_of_them_lists() {
    let mut store = Store::in_memory(labeled_schema()).unwrap();
    let mut task = |status: Option<&str>, labels: &[&str]| {
        let labels: Vec<Scalar> = labels.iter().map(|label| Scalar::from(*label)).collect();
        let id = labeled(&mut store, "task", &labels);
        if let Some(status) = status {
            store.put(Change::update(id).set("status", status)).unwrap();
        }
        id
    };
    let todo = task(Some("todo"), &[]);
    let doing_ui = task(Some("doing"), &["ui"]);
    let bare = task(None, &[]);
    let done_both = task(Some("done"), &["ui", "api"]);
    let deleted = task(Some("todo"), &["ui"]);
    store.put(Change::update(deleted).delete()).unwrap();
    let note = labeled(&mut store, "note", &["ui".into()]);

    let is = Condition::eq;
    let empty = Condition::empty;
    let unindexed = || is("owner", "ada");
    let cases: Vec<(Vec<Condition>, Vec<ItemId>)> = vec![
        (vec![], vec![]),
        (vec![is("status", "todo")], vec![todo]),
        (
            vec![is("status", "todo"), empty("status")],
            vec![todo, bare],
        ),
        (
            vec![is("status", "todo"), is("status", "done")],
            vec![todo, done_both],
        ),
        // One item in both, by a scalar and by a list, and by two elements
        (
            vec![is("status", "doing"), is("labels", "ui")],
            vec![doing_ui, done_both],
        ),
        (
            vec![is("labels", "ui"), is("labels", "api")],
            vec![doing_ui, done_both],
        ),
        (
            vec![is("labels", "api"), empty("labels")],
            vec![todo, bare, done_both],
        ),
        (vec![empty("status"), empty("labels")], vec![todo, bare]),
        // What can match nothing adds nothing
        (
            vec![
                unindexed(),
                Condition::is_in("status", []),
                is("status", "todo"),
            ],
            vec![todo],
        ),
        (vec![unindexed(), empty("owner")], vec![]),
        (vec![Condition::eq("status", Scalar::List(vec![]))], vec![]),
    ];
    let orders = [
        Order::Id,
        Order::Creation,
        Order::CreationNewestFirst,
        Order::LastUpdateNewestFirst,
    ];
    for (conditions, expected) in cases {
        let query = Query::kind("task").any_of(conditions.clone());
        assert_eq!(store.query(&query).unwrap(), expected, "{query:?}");
        for base in [
            Query::kind("task"),
            Query::kind("task").with_deleted(),
            Query::all(),
            Query::all().with_deleted(),
        ] {
            for order in orders.clone() {
                let query = base.clone().order(order).any_of(conditions.clone());
                let mut each: Vec<ItemId> = conditions
                    .iter()
                    .flat_map(|one| store.query(&base.clone().any_of([one.clone()])).unwrap())
                    .collect();
                each.sort();
                each.dedup();
                let mut listed = store.query(&query).unwrap();
                assert_eq!(store.count(&query).unwrap(), listed.len(), "{query:?}");
                listed.sort();
                assert_eq!(listed, each, "{query:?}");
            }
        }
    }

    let ui_or_api = [is("labels", "ui"), is("labels", "api")];
    let anything = Query::all().with_deleted().any_of(ui_or_api.clone());
    assert_eq!(
        store.query(&anything).unwrap(),
        [doing_ui, done_both, deleted, note]
    );
    // Beside other conditions, and another any_of: all are required
    let tasks = Query::kind("task").any_of(ui_or_api);
    assert_eq!(
        store.query(&tasks.clone().eq("status", "done")).unwrap(),
        [done_both]
    );
    let two = tasks.any_of([is("status", "todo"), is("status", "doing")]);
    assert_eq!(store.query(&two).unwrap(), [doing_ui]);
}

#[test]
fn any_of_may_have_more_conditions_than_sqlite_joins_selects() {
    let mut store = Store::in_memory(labeled_schema()).unwrap();
    let id = labeled(&mut store, "task", &["label-999".into()]);
    let conditions = (0..1_000).map(|n| Condition::eq("labels", format!("label-{n}")));
    let conditions: Vec<Condition> = conditions.collect();
    for base in [Query::kind("task"), Query::all()] {
        let query = base.any_of(conditions.clone());
        assert_eq!(store.query(&query).unwrap(), [id]);
    }
}

#[test]
fn a_lists_elements_follow_its_changes_and_its_items_tombstone() {
    let mut store = Store::in_memory(labeled_schema()).unwrap();
    let id = labeled(&mut store, "task", &["ui".into()]);
    let ui = Query::kind("task").eq("labels", "ui");
    let empty = Query::kind("task").empty("labels");

    store.put(Change::update(id).delete()).unwrap();
    assert_eq!(store.query(&ui).unwrap(), []);
    assert_eq!(store.query(&ui.clone().with_deleted()).unwrap(), [id]);
    store.put(Change::update(id).restore()).unwrap();
    assert_eq!(store.query(&ui).unwrap(), [id]);

    store.put(Change::update(id).push("labels", "api")).unwrap();
    let api = Query::kind("task").eq("labels", "api");
    for query in [&ui, &api] {
        assert_eq!(store.query(query).unwrap(), [id], "{query:?}");
    }
    assert_eq!(store.query(&empty).unwrap(), []);

    // Set aside, as a deletion of the database does: no row stays
    let bare = labeled(&mut store, "task", &[]);
    assert_eq!(store.query(&empty).unwrap(), [bare]);
    let tx = store.conn().unchecked_transaction().unwrap();
    for id in [id, bare] {
        super::remove(&tx, id).unwrap();
    }
    for table in ["fields_1", "element_index"] {
        let rows: i64 = tx
            .query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))
            .unwrap();
        assert_eq!(rows, 0, "{table}");
    }
}

#[test]
fn a_field_never_set_is_empty_as_null_is() {
    let mut store = store();
    let unset = store.put(Change::create("task")).unwrap();
    let null = store
        .put(Change::create("task").set("status", Scalar::Null))
        .unwrap();
    task(&mut store, "todo", "S1");
    let review = store.put(Change::create("review")).unwrap();
    for query in [
        Query::kind("task").empty("status"),
        Query::kind("task").eq("status", Scalar::Null),
    ] {
        assert_eq!(store.query(&query).unwrap(), [unset, null], "{query:?}");
    }
    let any_kind = Query::all().empty("status");
    assert_eq!(store.query(&any_kind).unwrap(), [unset, null, review]);
}

#[test]
fn a_schema_has_at_most_500_indexed_and_derived_fields_a_kind() {
    let kind = |indexed: usize| {
        (0..indexed).fold(KindSchema::new().derived("one", "1"), |schema, n| {
            let field = format!("f{n}");
            schema.field(&field, FieldType::Scalar).index(field)
        })
    };
    let refused = |result: crate::Result<crate::VersionId>| {
        let error = result.unwrap_err();
        assert!(
            matches!(&error, Error::SchemaChangeRefused(reason) if reason.contains("501 indexed and derived")),
            "{error}"
        );
    };
    let mut store = Store::in_memory(Schema::stored()).unwrap();
    refused(store.set_schema(&SchemaChange::first().kind("task", kind(500))));
    store
        .set_schema(&SchemaChange::first().kind("task", kind(499)))
        .unwrap();
    let id = store.put(Change::create("task").set("f498", "v")).unwrap();
    let last = Query::kind("task").eq("f498", "v");
    assert_eq!(store.query(&last).unwrap(), [id]);
    refused(store.set_schema(&SchemaChange::new(
        crate::Lens::new().derive("task", "two", "2"),
    )));
}

#[test]
fn a_schemas_names_are_never_sql() {
    let (kind, field) = ("a kind'); --", "x\" ANY); DROP TABLE items; --");
    let schema = Schema::new().kind(
        kind,
        KindSchema::new()
            .field(field, FieldType::Scalar)
            .index(field)
            .derived("d' OR 1", "'derived'"),
    );
    let mut store = Store::in_memory(schema).unwrap();
    let id = store.put(Change::create(kind).set(field, "v")).unwrap();
    for query in [
        Query::kind(kind).eq(field, "v"),
        Query::all().eq("d' OR 1", "derived"),
    ] {
        assert_eq!(store.query(&query).unwrap(), [id], "{query:?}");
    }
}

#[test]
fn a_handle_reads_the_right_fields_of_an_index_another_built_at_another_version() {
    let dir = tempdir();
    let path = dir.join("store");
    let mut store = Store::open(&path, labeled_schema()).unwrap();
    let id = labeled(&mut store, "task", &["ui".into()]);
    store.put(Change::update(id).set("status", "todo")).unwrap();
    // A kind and a field that sort first: every table and column moves along by one
    let newer = labeled_schema().lens(
        crate::Lens::new()
            .add_kind("area")
            .add_field("area", "name", FieldType::Scalar, None)
            .index("area", "name")
            .add_field("task", "area", FieldType::Scalar, None)
            .index("task", "area"),
    );
    let other = Store::open(&path, newer).unwrap();
    for (query, expected) in [
        (Query::kind("task").eq("labels", "ui"), vec![id]),
        (Query::kind("task").eq("status", "todo"), vec![id]),
        (Query::kind("task").eq("status", "ui"), vec![]),
        (Query::kind("task").empty("status"), vec![]),
    ] {
        assert_eq!(store.query(&query).unwrap(), expected, "{query:?}");
        assert_eq!(other.query(&query).unwrap(), expected, "{query:?}");
    }
    // A write through the older handle lands in the columns there are
    store.put(Change::update(id).set("status", "done")).unwrap();
    let done = Query::kind("task").eq("status", "done");
    assert_eq!(other.query(&done).unwrap(), [id]);
    drop((store, other));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_counter_is_indexed_by_its_value() {
    let mut store = store();
    let id = store
        .put(Change::create("task").increment("votes", 3.0))
        .unwrap();
    assert_eq!(
        store.query(&Query::kind("task").eq("votes", 3)).unwrap(),
        [id]
    );
    store
        .put(Change::update(id).increment("votes", 1.0))
        .unwrap();
    assert_eq!(
        store.query(&Query::kind("task").eq("votes", 3)).unwrap(),
        []
    );
    assert_eq!(
        store.query(&Query::kind("task").eq("votes", 4)).unwrap(),
        [id]
    );
}

#[test]
fn an_update_moves_the_item_between_queries() {
    let mut store = store();
    let id = task(&mut store, "todo", "S1");
    store.put(Change::update(id).set("status", "done")).unwrap();
    assert_eq!(
        store
            .query(&Query::kind("task").eq("status", "todo"))
            .unwrap(),
        []
    );
    assert_eq!(
        store
            .query(&Query::kind("task").eq("status", "done"))
            .unwrap(),
        [id]
    );
    store.put(Change::update(id).unset("status")).unwrap();
    assert_eq!(
        store
            .query(&Query::kind("task").eq("status", "done"))
            .unwrap(),
        []
    );
    assert_eq!(
        store
            .query(&Query::kind("task").eq("status", Scalar::Null))
            .unwrap(),
        [id]
    );
}

#[test]
fn deleted_items_are_left_out_unless_asked_for() {
    let mut store = store();
    let kept = task(&mut store, "todo", "S1");
    let deleted = task(&mut store, "todo", "S1");
    store.put(Change::update(deleted).delete()).unwrap();
    assert_eq!(store.query(&Query::kind("task")).unwrap(), [kept]);
    assert_eq!(
        store.query(&Query::kind("task").with_deleted()).unwrap(),
        [kept, deleted]
    );
}

#[test]
fn a_limit_keeps_the_first_items() {
    let mut store = store();
    let ids: Vec<_> = (0..5).map(|_| task(&mut store, "todo", "S1")).collect();
    assert_eq!(
        store.query(&Query::kind("task").limit(2)).unwrap(),
        ids[..2]
    );
    assert_eq!(store.query(&Query::kind("task").limit(9)).unwrap(), ids);
}

#[test]
fn a_count_is_of_what_the_query_lists_in_each_form() {
    let mut store = store();
    assert_eq!(store.count(&Query::all()).unwrap(), 0, "an empty store");
    let todo = task(&mut store, "todo", "S1");
    for (status, sprint) in [("todo", "S2"), ("done", "S1"), ("in_progress", "S1")] {
        task(&mut store, status, sprint);
    }
    store
        .put(Change::create("review").set("status", "todo"))
        .unwrap();
    store.put(Change::update(todo).delete()).unwrap();
    let cases = [
        Query::all(),
        Query::kind("task"),
        Query::kind("comment"),
        Query::kind("task").eq("status", "done"),
        Query::kind("task").eq("status", "blocked"),
        Query::kind("task").is_in("status", [Scalar::from("todo"), Scalar::from("done")]),
        Query::kind("task").is_in("status", []),
        Query::kind("task").eq("title", "not indexed"),
        Query::kind("task").eq("status", "todo").eq("sprint", "S2"),
        Query::kind("task").eq("status", Scalar::Null),
        Query::kind("task").with_deleted(),
        Query::kind("task").eq("status", "todo").with_deleted(),
        Query::kind("task").limit(2),
        Query::kind("task").limit(9),
        Query::kind("task")
            .order(crate::Order::LastUpdateNewestFirst)
            .limit(1),
        Query::all().created_between(0, i64::MAX),
        Query::all().created_between(0, 1),
        Query::all().last_updated_by("nobody"),
    ];
    for query in cases {
        let listed = store.query(&query).unwrap().len();
        assert_eq!(store.count(&query).unwrap(), listed, "{query:?}");
    }
    assert_eq!(store.count(&Query::kind("task")).unwrap(), 3);
}

#[test]
fn links_are_found_from_both_ends() {
    let mut store = store();
    let a = task(&mut store, "todo", "S1");
    let b = task(&mut store, "todo", "S1");
    let c = store
        .put(
            Change::create("task")
                .link("depends_on", a)
                .link("depends_on", b),
        )
        .unwrap();
    let outgoing = store.links_of(c, None, Direction::Outgoing).unwrap();
    let mut targets: Vec<_> = outgoing.iter().map(|e| e.to).collect();
    targets.sort();
    assert_eq!(targets, [a, b]);
    assert!(
        outgoing
            .iter()
            .all(|e| e.from == c && e.rel == "depends_on")
    );

    let incoming = store
        .links_of(a, Some("depends_on"), Direction::Incoming)
        .unwrap();
    assert_eq!(incoming.len(), 1);
    assert_eq!((incoming[0].from, incoming[0].to), (c, a));
    assert_eq!(
        store
            .links_of(a, Some("blocks"), Direction::Incoming)
            .unwrap(),
        []
    );
    assert_eq!(store.links_of(a, None, Direction::Outgoing).unwrap(), []);

    store
        .put(Change::update(c).unlink(incoming[0].link))
        .unwrap();
    assert_eq!(store.links_of(a, None, Direction::Incoming).unwrap(), []);
    assert_eq!(
        store.links_of(c, None, Direction::Outgoing).unwrap().len(),
        1
    );

    // Both ends: what an item holds and what is held to it; a link of an item to itself once
    let d = store
        .put(Change::create("task").link("depends_on", c))
        .unwrap();
    store.put(Change::update(c).link("depends_on", c)).unwrap();
    let both: Vec<(ItemId, ItemId)> = store
        .links_of(c, Some("depends_on"), Direction::Both)
        .unwrap()
        .iter()
        .map(|e| (e.from, e.to))
        .collect();
    assert_eq!(both.len(), 3, "{both:?}");
    for edge in [(c, b), (c, c), (d, c)] {
        assert!(both.contains(&edge), "{edge:?} in {both:?}");
    }
}

#[test]
fn search_finds_words_in_searched_fields_only() {
    let mut store = store();
    let by_title = store
        .put(Change::create("task").set("title", "Sign-in page"))
        .unwrap();
    let by_text = store
        .put(
            Change::create("task")
                .set_text("description", "The page signs people in with a password."),
        )
        .unwrap();
    let hidden = store
        .put(Change::create("task").set_text("secret", "password page"))
        .unwrap();
    let mut found = store.search("page").unwrap();
    found.sort();
    assert_eq!(found, [by_title, by_text]);
    assert_eq!(store.search("password").unwrap(), [by_text]);
    assert_eq!(store.search("pass*").unwrap(), [by_text]);
    assert_eq!(store.search("\"with a password\"").unwrap(), [by_text]);
    assert_eq!(store.search("page NOT password").unwrap(), [by_title]);
    assert!(!store.search("password page").unwrap().contains(&hidden));
}

#[test]
fn an_item_matching_in_two_fields_is_found_once() {
    let mut store = store();
    let id = store
        .put(
            Change::create("task")
                .set("title", "loro")
                .set_text("description", "loro and more loro"),
        )
        .unwrap();
    assert_eq!(store.search("loro").unwrap(), [id]);
}

#[test]
fn search_follows_changes_and_the_tombstone() {
    let mut store = store();
    let id = store
        .put(Change::create("task").set_text("description", "old words"))
        .unwrap();
    store
        .put(Change::update(id).set_text("description", "new words"))
        .unwrap();
    assert_eq!(store.search("old").unwrap(), []);
    assert_eq!(store.search("new").unwrap(), [id]);
    store
        .put(Change::update(id).set_text("description", ""))
        .unwrap();
    assert_eq!(store.search("new").unwrap(), []);
    store
        .put(Change::update(id).set_text("description", "back"))
        .unwrap();
    store.put(Change::update(id).delete()).unwrap();
    assert_eq!(store.search("back").unwrap(), []);
}

fn entry(values: &[(&str, Scalar)]) -> Scalar {
    let values = values.iter().map(|(key, v)| ((*key).to_owned(), v.clone()));
    Scalar::Map(values.collect())
}

/// Tasks with labels in a list field, topics in a scalar holding a list, and notes with a text each
fn lists_schema() -> Schema {
    Schema::new().kind(
        "task",
        KindSchema::new()
            .field("labels", FieldType::List)
            .field("topics", FieldType::Scalar)
            .field("notes", FieldType::List)
            .search("labels")
            .search("topics")
            .search_entries("notes", "text"),
    )
}

#[test]
fn a_search_finds_a_lists_strings_and_its_entries_named_text_alone() {
    let mut store = Store::in_memory(lists_schema()).unwrap();
    let topics = Scalar::List(vec!["billing".into(), Scalar::Int(7), "".into()]);
    let id = store
        .put(
            Change::create("task")
                .push("labels", "bug report")
                .push("labels", 42)
                .push("labels", Scalar::Null)
                .push("labels", entry(&[("text", "unnamed".into())]))
                .push("labels", Scalar::List(vec!["nested".into()]))
                .push("labels", "urgent")
                .set("topics", topics)
                .push(
                    "notes",
                    entry(&[("text", "looks good".into()), ("author", "ada".into())]),
                )
                .push("notes", entry(&[("author", "grace".into())]))
                .push("notes", entry(&[("text", 99.into())]))
                .push("notes", "a plain one")
                .push("notes", entry(&[("text", "ship it".into())])),
        )
        .unwrap();
    store.put(Change::create("task")).unwrap();
    for found in [
        "bug",
        "urgent",
        "billing",
        "good",
        "plain",
        "ship",
        // Words of several entries of one list, and a phrase in one
        "bug urgent",
        "ship good",
        "\"bug report\"",
        "\"looks good\"",
    ] {
        assert_eq!(store.search(found).unwrap(), [id], "{found}");
    }
    for absent in [
        // Not strings, not under the key, or in a list with no key
        "42",
        "7",
        "99",
        "ada",
        "grace",
        "unnamed",
        "nested",
        // A phrase across two entries, whether or not others are between them
        "\"report urgent\"",
        "\"good a\"",
        "\"one ship\"",
        // Of two fields
        "bug billing",
    ] {
        assert_eq!(store.search(absent).unwrap(), [], "{absent}");
    }
}

#[test]
fn a_search_follows_a_lists_entries_as_they_come_and_go() {
    let mut store = Store::in_memory(lists_schema()).unwrap();
    let id = store.put(Change::create("task")).unwrap();
    for (word, change) in [
        ("urgent", Change::update(id).push("labels", "urgent")),
        (
            "good",
            Change::update(id).push("notes", entry(&[("text", "good".into())])),
        ),
        (
            "billing",
            Change::update(id).set("topics", Scalar::List(vec!["billing".into()])),
        ),
    ] {
        assert_eq!(store.search(word).unwrap(), [], "{word}");
        store.put(change).unwrap();
        assert_eq!(store.search(word).unwrap(), [id], "{word}");
    }
    let other = Scalar::List(vec!["taxes".into()]);
    store.put(Change::update(id).set("topics", other)).unwrap();
    assert_eq!(store.search("billing").unwrap(), []);
    assert_eq!(store.search("taxes").unwrap(), [id]);
    let empty = Scalar::List(vec![]);
    store.put(Change::update(id).set("topics", empty)).unwrap();
    assert_eq!(store.search("taxes").unwrap(), []);
}

#[test]
fn an_index_from_before_lists_were_searched_is_rebuilt_with_them() {
    let dir = tempdir();
    let path = dir.join("store");
    let id = {
        let mut store = Store::open(&path, lists_schema()).unwrap();
        store
            .put(Change::create("task").push("labels", "urgent"))
            .unwrap()
    };
    // As format 9 left it: the same tables, with no text of the list's
    rusqlite::Connection::open(crate::store::database_in(&path))
        .unwrap()
        .execute_batch(
            "INSERT INTO search (search) VALUES ('delete-all');
             DELETE FROM search_rows;
             UPDATE index_meta SET value = '9' || substr(value, instr(value, char(10)));",
        )
        .unwrap();
    let store = Store::open(&path, lists_schema()).unwrap();
    assert_eq!(store.search("urgent").unwrap(), [id]);
    drop(store);
    std::fs::remove_dir_all(dir).unwrap();
}

/// Every page of the search, `size` matches each
fn match_pages(store: &Store, text: &str, size: u32) -> Vec<Vec<ItemId>> {
    let query = SearchQuery::new(text).limit(size);
    let mut page = store.matches(&query).unwrap();
    let mut pages = Vec::new();
    loop {
        pages.push(page.entries);
        let Some(next) = page.next else {
            return pages;
        };
        page = store.matches(&query.clone().after(next)).unwrap();
    }
}

#[test]
fn the_pages_of_a_search_are_every_match_best_first_at_every_size() {
    let mut store = store();
    // Equal ranks, two of each: the more words around it, the worse the match
    let ids = store
        .put_all((0..6).map(|n| {
            Change::create("task").set("title", format!("loro{}", " and more".repeat(n / 2)))
        }))
        .unwrap();
    let all = store.search("loro").unwrap();
    assert_eq!(all, ids);
    for size in 1..=7 {
        let pages = match_pages(&store, "loro", size);
        assert_eq!(pages.concat(), all, "{size}");
        let (last, full) = pages.split_last().unwrap();
        assert!(!last.is_empty() && last.len() <= size as usize, "{size}");
        assert!(full.iter().all(|page| page.len() == size as usize));
    }
    assert_eq!(match_pages(&store, "absent", 2), [Vec::<ItemId>::new()]);
}

#[test]
fn a_search_gives_a_thousand_matches_unless_told_and_goes_on_past_them() {
    let mut store = store();
    let ids = store
        .put_all((0..1_003).map(|_| Change::create("task").set("title", "loro")))
        .unwrap();
    let first = store.matches(&SearchQuery::new("loro")).unwrap();
    assert_eq!(first.entries, ids[..1_000]);
    let rest = SearchQuery::new("loro").after(first.next.unwrap());
    let last = store.matches(&rest).unwrap();
    assert_eq!((last.entries, last.next), (ids[1_000..].to_vec(), None));
    let more = store
        .matches(&SearchQuery::new("loro").limit(2_000))
        .unwrap();
    assert_eq!((more.entries, more.next), (ids, None));
}

#[test]
fn a_match_deleted_between_two_pages_moves_those_after_it_by_one() {
    let mut store = store();
    let ids = store
        .put_all((0..5).map(|_| Change::create("task").set("title", "loro")))
        .unwrap();
    let query = SearchQuery::new("loro").limit(2);
    let next = store.matches(&query).unwrap().next.unwrap();
    let rest = query.after(next);
    // One not read yet is left out
    store.put(Change::update(ids[2]).delete()).unwrap();
    assert_eq!(store.matches(&rest).unwrap().entries, ids[3..]);
    // One read already: the next to read takes its place, and is missed
    store.put(Change::update(ids[0]).delete()).unwrap();
    assert_eq!(store.matches(&rest).unwrap().entries, ids[4..]);
    // Fewer than were read
    for id in &ids[3..] {
        store.put(Change::update(*id).delete()).unwrap();
    }
    let page = store.matches(&rest).unwrap();
    assert_eq!((page.entries, page.next), (vec![], None));
}

#[test]
fn a_search_refuses_a_limit_of_0_and_a_position_that_isnt_its_own() {
    let mut store = store();
    for _ in 0..2 {
        store
            .put(Change::create("task").set("title", "loro page"))
            .unwrap();
    }
    let next = |text| {
        let one = SearchQuery::new(text).limit(1);
        store.matches(&one).unwrap().next.unwrap()
    };
    let of_items = store.list(&Query::all().limit(1)).unwrap().next.unwrap();
    for query in [
        SearchQuery::new("loro").limit(0),
        SearchQuery::new("loro").after(next("page")),
        SearchQuery::new("loro").after(of_items),
    ] {
        assert!(
            matches!(store.matches(&query), Err(Error::InvalidArgument(_))),
            "{query:?}"
        );
    }
    assert!(matches!(
        store.list(&Query::all().after(next("loro"))),
        Err(Error::InvalidArgument(_))
    ));
}

#[test]
fn a_search_of_a_kind_fills_its_pages_with_that_kind_alone() {
    let note = KindSchema::new()
        .field("title", FieldType::Scalar)
        .search("title");
    let mut store = Store::in_memory(schema().kind("note", note)).unwrap();
    // Every other one a note: a page filtered after the search would be half empty
    let ids =
        store
            .put_all((0..8).map(|n| {
                Change::create(if n % 2 == 0 { "task" } else { "note" }).set("title", "loro")
            }))
            .unwrap();
    let (tasks, notes): (Vec<_>, Vec<_>) = ids.chunks(2).map(|pair| (pair[0], pair[1])).unzip();
    let of = |kind: &str| SearchQuery::new("loro").kind(kind);
    let entries = |query: SearchQuery| store.matches(&query).unwrap().entries;
    assert_eq!(entries(SearchQuery::new("loro")), ids);
    assert_eq!(entries(of("task")), tasks);
    assert_eq!(entries(of("note")), notes);
    for absent in ["review", "nothing", ""] {
        assert_eq!(entries(of(absent)), [], "{absent}");
    }

    let first = store.matches(&of("note").limit(3)).unwrap();
    assert_eq!(first.entries, notes[..3]);
    let next = first.next.unwrap();
    let rest = store.matches(&of("note").after(next.clone())).unwrap();
    assert_eq!((rest.entries, rest.next), (notes[3..].to_vec(), None));
    for other in [of("task"), SearchQuery::new("loro")] {
        assert!(matches!(
            store.matches(&other.after(next.clone())),
            Err(Error::InvalidArgument(_))
        ));
    }

    store.put(Change::update(notes[0]).delete()).unwrap();
    assert_eq!(store.matches(&of("note")).unwrap().entries, notes[1..]);
}

#[test]
fn a_text_fts5_cant_parse_is_the_callers_and_a_table_it_cant_read_is_the_storages() {
    let mut store = store();
    store.put(Change::create("task").set("title", "x")).unwrap();
    for bad in ["\"unclosed", "AND", "(", "title:", "nope:x"] {
        let refused = store.search(bad);
        assert!(
            matches!(&refused, Err(Error::InvalidArgument(why)) if why.starts_with("the search text can't be parsed: ")),
            "{bad:?}: {refused:?}"
        );
    }
    store.conn().execute_batch("DROP TABLE search").unwrap();
    assert!(matches!(store.search("x"), Err(Error::Storage(_))));
}

#[test]
fn put_all_writes_every_change_or_none() {
    let mut store = store();
    let refused = store.put_all([
        Change::create("task").set("status", "todo"),
        Change::create("task").set("nope", 1),
    ]);
    assert!(matches!(refused, Err(Error::UnknownField { .. })));
    assert_eq!(store.query(&Query::all()).unwrap(), []);

    let ids = store
        .put_all([Change::create("task"), Change::create("review")])
        .unwrap();
    assert_eq!(store.query(&Query::all()).unwrap(), ids);
    assert_eq!(store.put_all([]).unwrap(), []);
}

fn tempdir() -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("sidedb-test-{}", ItemId::generate()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn the_index_is_rebuilt_for_a_schema_with_other_indexed_fields() {
    let dir = tempdir();
    let path = dir.join("store");
    let id = {
        let mut store = Store::open(&path, schema()).unwrap();
        store
            .put(
                Change::create("task")
                    .set("title", "Sign-in page")
                    .set_text("secret", "hidden words"),
            )
            .unwrap()
    };
    let more = schema().lens(
        crate::Lens::new()
            .index("task", "title")
            .search("task", "secret"),
    );
    let store = Store::open(&path, more).unwrap();
    assert_eq!(
        store
            .query(&Query::kind("task").eq("title", "Sign-in page"))
            .unwrap(),
        [id]
    );
    assert_eq!(store.search("hidden").unwrap(), [id]);
    drop(store);

    // And back: what the first schema doesn't index or search is gone from the index
    let store = Store::open(&path, schema()).unwrap();
    assert_eq!(
        store
            .query(&Query::kind("task").eq("title", "Sign-in page"))
            .unwrap(),
        []
    );
    assert_eq!(store.search("hidden").unwrap(), []);
    drop(store);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_missing_index_is_rebuilt_from_the_documents() {
    let dir = tempdir();
    let path = dir.join("store");
    let (a, b) = {
        let mut store = Store::open(&path, schema()).unwrap();
        let a = task(&mut store, "todo", "S1");
        let b = store
            .put(
                Change::create("task")
                    .set("title", "loro")
                    .link("depends_on", a),
            )
            .unwrap();
        (a, b)
    };
    rusqlite::Connection::open(crate::store::database_in(&path))
        .unwrap()
        .execute_batch(super::DROP)
        .unwrap();
    let store = Store::open(&path, schema()).unwrap();
    assert_eq!(
        store
            .query(&Query::kind("task").eq("status", "todo"))
            .unwrap(),
        [a]
    );
    assert_eq!(store.search("loro").unwrap(), [b]);
    assert_eq!(
        store.links_of(a, None, Direction::Incoming).unwrap().len(),
        1
    );
    drop(store);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn items_of_a_kind_the_schema_lacks_are_indexed_by_kind_and_links() {
    let dir = tempdir();
    let path = dir.join("store");
    let newer = schema().lens(
        crate::Lens::new()
            .add_kind("comment")
            .add_field("comment", "body", FieldType::Text, None)
            .search("comment", "body")
            .add_link("comment", "on", &[]),
    );
    let (task_id, comment) = {
        let mut store = Store::open(&path, newer).unwrap();
        let task_id = task(&mut store, "todo", "S1");
        let comment = store
            .put(
                Change::create("comment")
                    .set_text("body", "looks good")
                    .link("on", task_id),
            )
            .unwrap();
        (task_id, comment)
    };
    let store = Store::open(&path, schema()).unwrap();
    assert_eq!(store.query(&Query::kind("comment")).unwrap(), [comment]);
    assert_eq!(store.search("good").unwrap(), []);
    let incoming = store
        .links_of(task_id, Some("on"), Direction::Incoming)
        .unwrap();
    assert_eq!(
        incoming.iter().map(|e| e.from).collect::<Vec<_>>(),
        [comment]
    );
    drop(store);
    std::fs::remove_dir_all(dir).unwrap();
}
