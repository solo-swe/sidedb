//! Every query the index runs is answered from an index, never by reading every row (design §2.4): checked on
//! SQLite's query plan, which is fixed by the schema and the SQL, not by the data or the machine's speed. The store
//! never runs `ANALYZE`, so the planner has no statistics to change its mind with.

use rusqlite::params_from_iter;
use rusqlite::types::Value as SqlValue;

use super::{
    Section, event_counts_by_group_statement, event_counts_statement, links_statement,
    search_statement, sections,
};
use crate::schema::Schema;
use crate::store::Store;
use crate::{
    ClashQuery, Direction, EventQuery, FieldType, ItemId, KindSchema, Order, Position, Query,
    Scalar, SearchQuery,
};

/// The first statement the query runs
fn query_statement(query: &Query) -> Option<Statement> {
    section_statement(&store(), query, sections(query).unwrap()[0])
}

fn section_statement(store: &Store, query: &Query, section: Section) -> Option<Statement> {
    super::query_statement(&store.conn, query, section, query.limit.map(u64::from)).unwrap()
}

fn events_statement(query: &EventQuery) -> Statement {
    super::events_statement(query, None, None)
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
        .conn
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
        let first = Query::kind("task").order(order).limit(50);
        let timeless = Position::new(order, None, id);
        let mut pages = vec![(first.clone(), String::new())];
        if order == Order::Id {
            pages.push((first.after(timeless), "AND id>?".to_owned()));
        } else {
            pages.push((
                first.clone().after(Position::new(order, Some(5), id)),
                format!("({time},id){past}(?,?)"),
            ));
            pages.push((first.after(timeless), format!("AND {time}=? AND id{past}?")));
        }
        for (query, seek) in pages {
            for section in sections(&query).unwrap() {
                let plan = plan(&store, section_statement(&store, &query, *section).unwrap());
                let [step] = &plan[..] else {
                    panic!("{order:?}, {section:?}: more than a search: {plan:?}");
                };
                assert!(
                    step.starts_with("SEARCH i USING")
                        && step.contains(&format!("INDEX {index} (kind=? AND deleted=?")),
                    "{order:?}, {section:?}: {step}"
                );
                if section == &sections(&query).unwrap()[0] {
                    assert!(step.contains(&seek), "{order:?}, {section:?}: {step}");
                }
            }
        }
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
        let plan = plan(&store, super::clashes_statement(&query, after, Some(51)));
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
            let statement = super::events_statement(&query, Some((50, id, 7)), Some(51));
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
