//! Every query the index runs is answered from an index, never by reading every row (design §2.4): checked on
//! SQLite's query plan, which is fixed by the schema and the SQL, not by the data or the machine's speed. The store
//! never runs `ANALYZE`, so the planner has no statistics to change its mind with.

use rusqlite::params_from_iter;
use rusqlite::types::Value as SqlValue;

use crate::page::{IndexValue, SortPlace};
use crate::schema::Schema;
use crate::store::Store;
use crate::store::index_plan::events::EventStart;
use crate::store::index_plan::list::reads_a_kinds_table;
use crate::store::index_plan::section::{Section, listed_sections};
use crate::store::sqlite::index::{
    self, event_counts_by_group_statement, event_counts_statement, links_statement,
    search_statement,
};
use crate::{
    ClashQuery, Condition, CountQuery, Direction, EventQuery, FieldType, ItemId, KindSchema, Order,
    Position, Query, Scalar, SearchQuery, SortKey,
};

/// The first statement the query runs
fn query_statement(query: &Query) -> Option<Statement> {
    if reads_a_kinds_table(query) {
        let statements = index::table_list::statements(store().conn(), query);
        return statements.unwrap().into_iter().next();
    }
    section_statement(&store(), query, listed_sections(query).unwrap()[0])
}

fn section_statement(store: &Store, query: &Query, section: Section) -> Option<Statement> {
    index::query_statement(store.conn(), query, section, query.limit.map(u64::from)).unwrap()
}

fn events_statement(query: &EventQuery) -> Statement {
    index::events_statement(query, None, None)
}

fn store() -> Store {
    Store::in_memory(
        Schema::new().kind(
            "task",
            KindSchema::new()
                .field("status", FieldType::Scalar)
                .field("sprint", FieldType::Scalar)
                .field("description", FieldType::Text)
                .field("labels", FieldType::List)
                .index("status")
                .index("sprint")
                .index("labels")
                .search("description")
                .link("depends_on", ["task"]),
        ),
    )
    .unwrap()
}

/// SQLite's plan for the statement: one line per step, as `EXPLAIN QUERY PLAN` details it.
fn plan(store: &Store, (sql, args): (String, Vec<SqlValue>)) -> Vec<String> {
    let mut stmt = store
        .conn()
        .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
        .unwrap();
    stmt.query_map(params_from_iter(args), |row| row.get::<_, String>(3))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
}

/// A step that reads a whole table: `SCAN <table>` (or its alias), not the search of an index or a virtual table.
fn full_scans(plan: &[String]) -> Vec<&String> {
    plan.iter()
        .filter(|step| step.starts_with("SCAN ") && !step.contains("VIRTUAL TABLE"))
        .collect()
}

/// A statement the index runs: its SQL and its arguments.
type Statement = (String, Vec<SqlValue>);

/// Each shape's plan reads no table whole, and has a step using the index named.
fn assert_indexed(shapes: Vec<(&str, Statement, &str)>) {
    let store = store();
    for (shape, statement, index) in shapes {
        let plan = plan(&store, statement);
        assert_eq!(
            full_scans(&plan),
            Vec::<&String>::new(),
            "{shape}: {plan:?}"
        );
        assert!(
            plan.iter().any(|step| step.contains(index)),
            "{shape}: no step uses {index}: {plan:?}"
        );
    }
}

fn either() -> Query {
    Query::kind("task").any_of([
        Condition::eq("status", "todo"),
        Condition::eq("sprint", "S3"),
    ])
}

/// A seek in the index of `status`, the third column by name after `labels` and `sprint`
const STATUS: &str = "fields_0_c2 (deleted=? AND c2=?)";

#[test]
fn every_item_query_shape_is_answered_from_an_index() {
    assert_indexed(vec![
        (
            "a kind",
            query_statement(&Query::kind("task")).unwrap(),
            "item_index_kind",
        ),
        (
            "a kind, deleted ones too",
            query_statement(&Query::kind("task").with_deleted()).unwrap(),
            "item_index_kind",
        ),
        (
            "a kind and a field",
            query_statement(&Query::kind("task").eq("status", "todo")).unwrap(),
            STATUS,
        ),
        (
            "a kind and a field, deleted ones too",
            query_statement(&Query::kind("task").eq("status", "todo").with_deleted()).unwrap(),
            STATUS,
        ),
        (
            "a kind, a field in a set, another field (the spike's query)",
            query_statement(
                &Query::kind("task")
                    .is_in("status", [Scalar::from("todo"), Scalar::from("doing")])
                    .eq("sprint", "S3"),
            )
            .unwrap(),
            "fields_0_c1 (deleted=? AND c1=?)",
        ),
        (
            "a kind and a field, by time",
            query_statement(
                &Query::kind("task")
                    .eq("status", "todo")
                    .order(Order::Creation),
            )
            .unwrap(),
            STATUS,
        ),
        (
            "a field alone",
            query_statement(&Query::all().eq("status", "todo")).unwrap(),
            STATUS,
        ),
        (
            "a field that is null",
            query_statement(&Query::kind("task").eq("status", Scalar::Null)).unwrap(),
            STATUS,
        ),
        (
            "a field null or a value",
            query_statement(
                &Query::kind("task").is_in("status", [Scalar::Null, Scalar::from("todo")]),
            )
            .unwrap(),
            STATUS,
        ),
        (
            "either of two fields: the first",
            query_statement(&either()).unwrap(),
            STATUS,
        ),
        (
            "either of two fields: the second",
            query_statement(&either()).unwrap(),
            "fields_0_c1 (deleted=? AND c1=?)",
        ),
        (
            "either of two fields, of any kind and by time",
            query_statement(&Query {
                kind: None,
                ..either().order(Order::LastUpdate)
            })
            .unwrap(),
            STATUS,
        ),
        (
            "a limit",
            query_statement(&Query::kind("task").eq("status", "todo").limit(5)).unwrap(),
            STATUS,
        ),
        (
            "an element of a list",
            query_statement(&Query::kind("task").eq("labels", "ui")).unwrap(),
            "element_index USING PRIMARY KEY (table_number=? AND column_number=? AND deleted=? AND value=?)",
        ),
        (
            "a list with nothing in it",
            query_statement(&Query::kind("task").empty("labels")).unwrap(),
            "fields_0_c0 (deleted=? AND c0=?)",
        ),
    ]);
}

#[test]
fn a_page_of_a_kind_seeks_its_position_in_an_index_and_sorts_nothing() {
    let store = store();
    let id = ItemId::generate();
    for (order, index, time, past) in [
        (Order::Id, "item_index_kind", "", ">"),
        (
            Order::Creation,
            "item_index_kind_created",
            "created_at",
            ">",
        ),
        (
            Order::CreationNewestFirst,
            "item_index_kind_created",
            "created_at",
            "<",
        ),
        (
            Order::LastUpdate,
            "item_index_kind_updated",
            "updated_at",
            ">",
        ),
        (
            Order::LastUpdateNewestFirst,
            "item_index_kind_updated",
            "updated_at",
            "<",
        ),
    ] {
        let first = Query::kind("task").order(order.clone()).limit(50);
        let timeless = Position::new(order.clone(), None, id);
        let mut pages = vec![(first.clone(), String::new())];
        if order == Order::Id {
            pages.push((first.after(timeless), "AND id>?".to_owned()));
        } else {
            pages.push((
                first
                    .clone()
                    .after(Position::new(order.clone(), Some(5), id)),
                format!("({time},id){past}(?,?)"),
            ));
            pages.push((first.after(timeless), format!("AND {time}=? AND id{past}?")));
        }
        for (query, seek) in pages {
            let sections = listed_sections(&query).unwrap();
            for section in &sections {
                let plan = plan(&store, section_statement(&store, &query, *section).unwrap());
                let [step] = &plan[..] else {
                    panic!("{order:?}, {section:?}: more than a search: {plan:?}");
                };
                assert!(
                    step.starts_with("SEARCH i USING")
                        && step.contains(&format!("INDEX {index} (kind=? AND deleted=?")),
                    "{order:?}, {section:?}: {step}"
                );
                if section == &sections[0] {
                    assert!(step.contains(&seek), "{order:?}, {section:?}: {step}");
                }
            }
        }
    }
}

/// Tasks by status, rank and number, with the indexes named, and `rows` of them
fn ordered_store(rows: i64) -> Store {
    let store = Store::in_memory(
        Schema::new().kind(
            "task",
            KindSchema::new()
                .field("number", FieldType::Scalar)
                .field("rank", FieldType::Scalar)
                .field("status", FieldType::Scalar)
                .index("status")
                .index_by([SortKey::descending("rank"), "number".into()])
                .index_by(["status", "rank"]),
        ),
    )
    .unwrap();
    // Rows alone: a plan reads no document
    store
        .conn()
        .execute_batch(&format!(
            "INSERT INTO items WITH RECURSIVE s (n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM s WHERE n < {rows})
                 SELECT printf('%d', n), 'task', x'', x'' FROM s;
             INSERT INTO fields_0 SELECT id, 0, 1, 1, 'todo' FROM items;"
        ))
        .unwrap();
    store
}

#[test]
fn a_page_by_fields_seeks_in_the_index_that_fits_and_sorts_nothing() {
    let store = ordered_store(1_001);
    let id = ItemId::generate();
    let two = Order::by([SortKey::descending("rank"), "number".into()]);
    let place = |values: Vec<IndexValue>| SortPlace::Fields(values);
    let (one, five) = (IndexValue::Integer(1), IndexValue::Integer(5));
    let tasks = Query::kind("task");
    let todo = tasks.clone().eq("status", "todo");
    let todo_or = |other| {
        tasks
            .clone()
            .any_of([Condition::eq("status", "todo"), other])
    };
    let todo_or_first = todo_or(Condition::eq("rank", 1));
    let todo_or_none = todo_or(Condition::empty("status"));
    let cases = [
        // (the query, where its position is, the index, how many statements)
        (&tasks, two.clone(), None, "fields_0_i0", 1),
        (
            &tasks,
            two.clone(),
            Some(vec![one.clone(), five.clone()]),
            "fields_0_i0",
            5,
        ),
        (
            &tasks,
            two.clone(),
            Some(vec![one.clone(), IndexValue::Nothing]),
            "fields_0_i0",
            3,
        ),
        (
            &tasks,
            two.clone(),
            Some(vec![IndexValue::Nothing; 2]),
            "fields_0_i0",
            1,
        ),
        // Over 1,000 match the filter: looked for along the order's index
        (&todo, two.clone(), None, "fields_0_i0", 1),
        // Either of two columns, or nothing in one: told by each row, no set of the items made
        (&todo_or_first, two.clone(), None, "fields_0_i0", 1),
        (&todo_or_none, Order::by(["number"]), None, "fields_0_c0", 2),
        // The index begins with the filtered field
        (&todo, Order::by(["rank"]), None, "fields_0_i1", 1),
        (
            &todo,
            Order::by(["rank"]),
            Some(vec![one.clone()]),
            "fields_0_i1",
            3,
        ),
        // One key, and no index that has it last with a value: its column's
        (&tasks, Order::by(["number"]), None, "fields_0_c0", 2),
        (
            &tasks,
            Order::by(["number"]),
            Some(vec![five]),
            "fields_0_c0",
            3,
        ),
    ];
    for (query, order, after, index, statements) in cases {
        let mut query = query.clone().order(order.clone());
        if let Some(values) = after {
            query = query.after(Position::of_item(&order, &place(values), id));
        }
        let steps = index::table_list::statements(store.conn(), &query).unwrap();
        assert_eq!(steps.len(), statements, "{query:?}");
        for step in steps {
            let plan = plan(&store, step);
            let [step] = &plan[..] else {
                panic!("{query:?}: more than a search: {plan:?}");
            };
            assert!(
                step.starts_with("SEARCH f USING")
                    && step.contains(&format!("INDEX {index} (deleted=?")),
                "{query:?}: {step}"
            );
        }
    }
}

#[test]
fn a_filter_few_items_match_is_read_first_and_a_list_by_id_sorts_nothing() {
    let store = ordered_store(1);
    let todo = Query::kind("task").eq("status", "todo");
    let one = |query: &Query| {
        let mut steps = index::table_list::statements(store.conn(), query).unwrap();
        assert_eq!(steps.len(), 1, "{query:?}");
        plan(&store, steps.remove(0))
    };
    // Rank and number, after a filter no index begins with that order for
    let steps = one(&todo.clone().order(Order::by(["rank", "number"])));
    let sorts = |plan: &[String]| plan.iter().any(|step| step.contains("FOR ORDER BY"));
    assert!(
        steps
            .iter()
            .any(|step| step.contains("fields_0_c2 (deleted=? AND c2=?)"))
            && steps
                .iter()
                .any(|step| step.contains("SEARCH f USING PRIMARY KEY (item=?)"))
            && sorts(&steps),
        "{steps:?}"
    );
    let steps = one(&todo
        .limit(50)
        .after(Position::new(Order::Id, None, ItemId::generate())));
    assert!(
        steps[0].contains("fields_0_c2 (deleted=? AND c2=? AND item>?)") && !sorts(&steps),
        "{steps:?}"
    );
    // A label's items, looked up by ID: not every item of the kind
    let labeled = Query::kind("task").eq("labels", "ui").eq("status", "todo");
    let steps = plan(&self::store(), query_statement(&labeled).unwrap());
    assert!(
        steps[0].contains("SEARCH f USING PRIMARY KEY (item=?)") && !sorts(&steps),
        "{steps:?}"
    );
}

#[test]
fn a_count_by_value_reads_the_columns_index_or_starts_from_a_filter() {
    let store = store();
    let all = Query::kind("task");
    let todo = all.clone().eq("status", "todo");
    for (items, field, step, groups_sorted) in [
        // Value by value, along the index
        (
            &all,
            "sprint",
            "COVERING INDEX fields_0_c1 (deleted=? AND c1<?)",
            false,
        ),
        (
            &all,
            "labels",
            "SEARCH e USING PRIMARY KEY (table_number=? AND column_number=? AND deleted=?)",
            false,
        ),
        (
            &todo,
            "sprint",
            "INDEX fields_0_c2 (deleted=? AND c2=?)",
            true,
        ),
        // Few items: each one's elements
        (
            &todo,
            "labels",
            "SEARCH e USING COVERING INDEX element_index_item (item=?",
            true,
        ),
    ] {
        let query = CountQuery::new(items.clone(), field);
        let statements = index::table_list::value_counts::statements(store.conn(), &query);
        let (values, nothing) = statements.unwrap().unwrap();
        let steps = plan(&store, values);
        assert!(
            steps.iter().any(|s| s.contains(step)),
            "{query:?}: {steps:?}"
        );
        let sorted = steps.iter().any(|s| s.contains("B-TREE FOR GROUP BY"));
        assert_eq!(sorted, groups_sorted, "{query:?}: {steps:?}");
        assert_eq!(full_scans(&steps), Vec::<&String>::new(), "{steps:?}");
        let steps = plan(&store, nothing);
        assert!(steps[0].starts_with("SEARCH f USING"), "{steps:?}");
    }
}

#[test]
fn every_links_query_shape_is_answered_from_an_index() {
    let id = ItemId::generate();
    assert_indexed(vec![
        (
            "links from an item",
            links_statement(id, None, Direction::Outgoing),
            "link_index",
        ),
        (
            "links from an item, one relation",
            links_statement(id, Some("depends_on"), Direction::Outgoing),
            "link_index",
        ),
        (
            "links to an item",
            links_statement(id, None, Direction::Incoming),
            "link_index_target",
        ),
        (
            "links to an item, one relation",
            links_statement(id, Some("depends_on"), Direction::Incoming),
            "link_index_target",
        ),
        // Either end: each from its own index
        (
            "links from and to an item",
            links_statement(id, None, Direction::Both),
            "link_index_target",
        ),
        (
            "links from and to an item, one relation",
            links_statement(id, Some("depends_on"), Direction::Both),
            "link_index_target",
        ),
    ]);
}

#[test]
fn a_list_of_clashes_reads_them_in_order_and_looks_each_item_up() {
    let store = store();
    let id = ItemId::generate();
    let after = Some((id, "status"));
    for (query, after, seek) in [
        (ClashQuery::new(), None, None),
        (ClashQuery::new().kind("task"), None, None),
        (ClashQuery::new().item(id), None, Some("(item=?")),
        (ClashQuery::new(), after, Some("((item,field)>(?,?))")),
        (
            ClashQuery::new().kind("task"),
            after,
            Some("((item,field)>(?,?))"),
        ),
    ] {
        let plan = plan(&store, index::clashes_statement(&query, after, Some(51)));
        // Every clash, when neither an item nor a position narrows them: there are few, and a page stops early
        let [clashes, items] = &plan[..] else {
            panic!("{query:?}: more than the clashes and their items: {plan:?}");
        };
        match seek {
            None => assert_eq!(clashes, "SCAN c", "{query:?}: {plan:?}"),
            Some(seek) => assert!(
                clashes.starts_with("SEARCH c USING") && clashes.contains(seek),
                "{query:?}: {plan:?}"
            ),
        }
        assert!(items.starts_with("SEARCH i USING"), "{query:?}: {plan:?}");
    }
}

#[test]
fn a_search_and_every_events_query_shape_are_answered_from_an_index() {
    let id = ItemId::generate();
    assert_indexed(vec![
        // The FTS5 table answers MATCH from its own index: the VIRTUAL TABLE step, under the statement's alias
        (
            "a search",
            {
                let query = SearchQuery::new("loro AND page");
                let (sql, args) = search_statement(&query, 20, Some(1000));
                (sql.to_owned(), args)
            },
            "VIRTUAL TABLE INDEX 0:M",
        ),
        (
            "a search of a kind",
            {
                let query = SearchQuery::new("loro AND page").kind("task");
                let (sql, args) = search_statement(&query, 20, Some(1000));
                (sql.to_owned(), args)
            },
            "VIRTUAL TABLE INDEX 0:M",
        ),
        (
            "events in a time window",
            events_statement(&EventQuery::new().from(0).until(100)),
            "events_time",
        ),
        (
            "events of a kind",
            events_statement(&EventQuery::new().kind("done")),
            "events_kind",
        ),
        (
            "events of an item",
            events_statement(&EventQuery::new().item(id)),
            "events_item",
        ),
        (
            "events of an actor",
            events_statement(&EventQuery::new().actor("ana")),
            "events_actor",
        ),
        (
            "event counts of a kind in a window",
            event_counts_statement(&EventQuery::new().kind("done").from(0).until(100), 10),
            "events_",
        ),
        (
            "events of a group",
            events_statement(&EventQuery::new().group("S4")),
            "events_group",
        ),
        (
            "event counts of a group's kind",
            event_counts_statement(&EventQuery::new().group("S4").kind("done"), 10),
            "events_",
        ),
        (
            "event counts of every group",
            event_counts_by_group_statement(&EventQuery::new(), 10),
            "events_group",
        ),
        (
            "event counts of every group, of a kind",
            event_counts_by_group_statement(&EventQuery::new().kind("done"), 10),
            "events_",
        ),
    ]);
}

#[test]
fn a_page_of_events_seeks_its_position_in_an_index_and_sorts_only_those_of_one_time() {
    let store = store();
    let id = ItemId::generate();
    for (query, index) in [
        (EventQuery::new(), "events_time ("),
        // A window the position is in: the position alone bounds it on its side
        (EventQuery::new().from(0).until(100), "events_time ("),
        (EventQuery::new().kind("done"), "events_kind (kind=? AND "),
        (
            EventQuery::new().kind("done").from(0).until(100),
            "events_kind (kind=? AND ",
        ),
        (EventQuery::new().item(id), "events_item (item=? AND "),
        (EventQuery::new().actor("ana"), "events_actor (actor=? AND "),
        (
            EventQuery::new().group("S4"),
            "events_group (group_name=? AND ",
        ),
    ] {
        for (query, past) in [(query.clone(), "time>?"), (query.newest_first(), "time<?")] {
            let start = EventStart {
                time: 50,
                item: id,
                seq: 7,
            };
            let statement = index::events_statement(&query, Some(start), Some(51));
            assert_eq!(
                statement.0.matches("time <").count() + statement.0.matches("time >").count(),
                usize::from(query.from.is_some()),
                "{}",
                statement.0
            );
            let plan = plan(&store, statement);
            assert!(
                plan[0].starts_with("SEARCH events USING INDEX")
                    && plan[0].contains(index)
                    && plan[0].contains(past),
                "{query:?}: {plan:?}"
            );
            assert!(
                !plan
                    .iter()
                    .any(|step| step.ends_with("B-TREE FOR ORDER BY")),
                "{query:?}: {plan:?}"
            );
        }
    }
}

#[test]
fn only_a_query_with_no_kind_and_no_condition_reads_every_item() {
    let store = store();
    for query in [Query::all(), Query::all().with_deleted()] {
        let plan = plan(&store, query_statement(&query).unwrap());
        assert_eq!(full_scans(&plan).len(), 1, "{plan:?}");
    }
}

#[test]
fn a_condition_on_values_never_indexed_needs_no_statement() {
    let lists = Query::kind("task").eq("status", Scalar::List(vec![]));
    assert!(query_statement(&lists).is_none());
}
