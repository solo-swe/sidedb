use std::collections::BTreeMap;

use super::*;
use crate::{Change, FieldType, ItemId, Query, Schema, Store};

/// `source` evaluated for `item` and `neighbors`, as the index keeps it.
fn eval(source: &str, item: &Item, neighbors: &[Neighbor]) -> Option<Scalar> {
    Expression::compile(source)
        .unwrap()
        .eval(&Input::new(item, neighbors))
        .ok()
        .and_then(scalar_of)
}

/// A store with a `task` of every field type, and the task: a title, notes (text), tags (list), a count (counter),
/// a done flag, a nested map, and a link to a second task, which is done.
fn task() -> (Store, Item, Vec<Neighbor>) {
    let schema = Schema::new().kind(
        "task",
        KindSchema::new()
            .field("title", FieldType::Scalar)
            .field("notes", FieldType::Text)
            .field("tags", FieldType::List)
            .field("count", FieldType::Counter)
            .field("done", FieldType::Scalar)
            .field("meta", FieldType::Scalar)
            .link("blocks", ["task"]),
    );
    let mut store = Store::in_memory(schema).unwrap();
    let other = store
        .put(
            Change::create("task")
                .set("title", "Other")
                .set("done", true),
        )
        .unwrap();
    let meta = Scalar::Map(BTreeMap::from([
        ("n".to_owned(), Scalar::Int(2)),
        ("f".to_owned(), Scalar::Float(0.5)),
        ("none".to_owned(), Scalar::Null),
        ("list".to_owned(), Scalar::List(vec!["x".into()])),
    ]));
    let id = store
        .put(
            Change::create("task")
                .set("title", "Plan the trip")
                .set_text("notes", "by train")
                .push("tags", "home")
                .push("tags", "travel")
                .increment("count", 3.0)
                .set("done", false)
                .set("meta", meta)
                .link("blocks", other),
        )
        .unwrap();
    let item = store.get(id).unwrap().unwrap();
    let edge = store
        .links_of(id, None, crate::Direction::Outgoing)
        .unwrap()
        .remove(0);
    let neighbors = vec![Neighbor {
        edge,
        item: store.get(other).unwrap().unwrap(),
    }];
    (store, item, neighbors)
}

#[test]
fn an_item_reads_as_its_id_kind_deletion_and_fields_by_type() {
    let (_store, item, neighbors) = task();
    let cases: [(&str, Scalar); 14] = [
        ("item.id", Scalar::String(item.id().to_string())),
        ("item.kind", "task".into()),
        ("item.deleted", false.into()),
        ("item.fields.title", "Plan the trip".into()),
        // A text reads as a string, a list as a list, a counter as a double
        ("item.fields.notes + '!'", "by train!".into()),
        ("item.fields.tags[1]", "travel".into()),
        ("size(item.fields.tags)", 2_i64.into()),
        ("item.fields.count", 3.0.into()),
        ("item.fields.meta.n + 1", 3_i64.into()),
        ("item.fields.meta.f", 0.5.into()),
        ("item.fields.meta.none == null", true.into()),
        ("item.fields.meta.list[0]", "x".into()),
        ("has(item.fields.due)", false.into()),
        (
            "item.fields.tags.exists(t, t == 'home') && item.fields.tags.all(t, size(t) > 3)",
            true.into(),
        ),
    ];
    for (source, expected) in cases {
        assert_eq!(eval(source, &item, &neighbors), Some(expected), "{source}");
    }
}

#[test]
fn a_neighbor_reads_as_its_link_and_its_item() {
    let (_store, item, neighbors) = task();
    let cases: [(&str, Scalar); 5] = [
        ("neighbors[0].edge.rel", "blocks".into()),
        ("neighbors[0].edge.from == item.id", true.into()),
        (
            "neighbors[0].edge.to",
            Scalar::String(neighbors[0].item.id().to_string()),
        ),
        ("neighbors[0].item.fields.title", "Other".into()),
        (
            "size(neighbors.filter(n, n.edge.rel == 'blocks' && n.item.fields.done))",
            1_i64.into(),
        ),
    ];
    for (source, expected) in cases {
        assert_eq!(eval(source, &item, &neighbors), Some(expected), "{source}");
    }
}

#[test]
fn a_result_the_index_cant_keep_is_no_value() {
    let (_store, item, neighbors) = task();
    for source in [
        "null",
        "[1, 2]",
        "{'a': 1}",
        "b'bytes'",
        "item.fields.due",
        "1 / 0",
        "18446744073709551615u",
    ] {
        assert_eq!(eval(source, &item, &neighbors), None, "{source}");
    }
    assert_eq!(eval("7u", &item, &neighbors), Some(Scalar::Int(7)));
}

#[test]
fn a_value_nested_past_the_limit_reads_as_null() {
    let mut deep = Scalar::Int(1);
    for _ in 0..=MAX_VALUE_DEPTH + 1 {
        deep = Scalar::List(vec![deep]);
    }
    let path = "[0]".repeat(MAX_VALUE_DEPTH + 1);
    let schema = Schema::new().kind("task", KindSchema::new().field("deep", FieldType::Scalar));
    let mut store = Store::in_memory(schema).unwrap();
    let id = store.put(Change::create("task").set("deep", deep)).unwrap();
    let item = store.get(id).unwrap().unwrap();
    assert_eq!(
        eval(&format!("item.fields.deep{path} == null"), &item, &[]),
        Some(Scalar::Bool(true))
    );
    let shallower = "[0]".repeat(MAX_VALUE_DEPTH);
    assert_eq!(
        eval(&format!("size(item.fields.deep{shallower})"), &item, &[]),
        Some(Scalar::Int(1))
    );
}

#[test]
fn evaluation_stops_at_its_iteration_budget() {
    let (_store, item, _) = task();
    // 100 × 100 × 10 = 100,000 steps of the innermost, past the budget with the outer ones
    let list = |n: usize| format!("[{}]", vec!["0"; n].join(","));
    let past = format!(
        "{}.map(a, {}.map(b, {}.map(c, 1))).size()",
        list(100),
        list(100),
        list(10)
    );
    assert_eq!(eval(&past, &item, &[]), None);
    let within = format!("{}.map(a, {}.map(b, 1)).size()", list(100), list(100));
    assert_eq!(eval(&within, &item, &[]), Some(Scalar::Int(100)));
}

#[test]
fn an_expression_past_its_size_or_nesting_doesnt_compile() {
    let long = format!("1{}", " + 1".repeat(MAX_SOURCE_BYTES / 4));
    let at_size = format!("'{}'", "a".repeat(MAX_SOURCE_BYTES - 2));
    let nested = |n: usize| format!("{}1{}", "(".repeat(n), ")".repeat(n));
    let lists = |n: usize| format!("{}1{}", "[".repeat(n), "]".repeat(n));
    let chained = |n: usize| format!("1{}", " + 1".repeat(n));
    let refused = [
        (long, "at most 4096 bytes"),
        (nested(MAX_BRACKETS + 1), "nest at most 8"),
        (lists(MAX_BRACKETS + 1), "nest at most 8"),
        (chained(64), "Recursion limit"),
        ("item.fields.".to_owned(), "Syntax error"),
    ];
    for (source, reason) in refused {
        let error = Expression::compile(&source).unwrap_err();
        assert!(error.contains(reason), "{error}");
        assert!(!error.contains('\n'), "one line: {error}");
    }
    for source in [
        at_size,
        nested(MAX_BRACKETS),
        lists(MAX_BRACKETS),
        chained(30),
    ] {
        assert!(Expression::compile(&source).is_ok(), "{source}");
    }
}

#[test]
fn brackets_are_counted_outside_strings_and_comments_as_cel_lexes_them() {
    let cases: [(&str, usize); 16] = [
        ("1", 0),
        ("(1)", 1),
        ("f([{}])", 3),
        ("(1) + (2)", 1),
        ("'((((' + \"[[[[\"", 0),
        // An escaped quote doesn't end a string; in a raw one there's no escape
        (r"'\'((' + (1)", 1),
        (r"r'\' + (1)", 1),
        (r#"R"\" + ((1))"#, 2),
        (r"br'\' + (1)", 1),
        (r"rb'\' + (1)", 1),
        // A name ending in r is no raw prefix: the string is escaped
        (r"xr'\'(' + (1)", 1),
        ("'''it's (' + ''' + (1)", 1),
        (r#""""a"b(""" + [1]"#, 1),
        ("1 // ((((\n + (2)", 1),
        ("))((", 2),
        ("'unclosed ((", 0),
    ];
    for (source, depth) in cases {
        assert_eq!(bracket_depth(source), depth, "{source}");
    }
    // Closing brackets in a string don't lower the count: these nest 9 deep
    let hidden = format!("{}'))))'{}1{}", "(".repeat(4), "(".repeat(5), ")".repeat(9));
    assert_eq!(bracket_depth(&hidden), 9);
    let commented = format!(
        "{}1 // ))))\n{}1{}",
        "(".repeat(4),
        "(".repeat(5),
        ")".repeat(9)
    );
    assert_eq!(bracket_depth(&commented), 9);
}

#[test]
fn a_check_refuses_a_name_that_is_neither_an_input_nor_cels() {
    for source in [
        "itme.id",
        "now()",
        "timestamp('2026-01-01T00:00:00Z')",
        "matches(item.id, 'a')",
    ] {
        let error = Expression::check(source).unwrap_err();
        assert!(error.contains("isn't known"), "{source}: {error}");
    }
    for source in [
        "item.id",
        "size(neighbors)",
        // An error for a missing field is the data's, not the expression's
        "item.fields.title",
        "neighbors.filter(n, n.unknown_name).size()",
        "item.deleted ? never_read : 1",
    ] {
        assert_eq!(Expression::check(source), Ok(()), "{source}");
    }
    assert!(Expression::check("(").is_err());
}

#[test]
fn a_kinds_rules_leave_out_what_doesnt_compile_and_derive_the_rest() {
    let (store, item, neighbors) = task();
    let kind = KindSchema::new()
        .derived_as("good", "size(item.fields.tags)")
        .derived_as("broken", "(")
        .derived_as("missing", "item.fields.due")
        .event(
            "planned",
            EventRule::new("!item.fields.done", "42")
                .what("item.fields.title")
                .actor("'ann'"),
        )
        .event("never", EventRule::new("item.fields.done", "1"))
        .event("not_bool", EventRule::new("1", "1"))
        .event("no_time", EventRule::new("true", "'soon'"))
        .event("odd_text", EventRule::new("true", "7").what("1").actor("2"))
        .event("broken", EventRule::new("(", "1"))
        .event("broken_what", EventRule::new("true", "1").what("("));
    let rules = KindRules::compile(&kind);
    assert!(!rules.is_empty());
    assert!(KindRules::compile(&KindSchema::new()).is_empty());

    let mut derived = DerivedData::new()
        .field("missing", "the hook's")
        .field("hook", 1_i64);
    rules.apply(&item, &neighbors, &mut derived);
    assert_eq!(
        derived.fields,
        BTreeMap::from([
            ("good".to_owned(), Scalar::Int(2)),
            ("hook".to_owned(), Scalar::Int(1)),
        ])
    );
    assert_eq!(
        derived.events,
        [
            Event::new(7, "odd_text"),
            Event::new(42, "planned").what("Plan the trip").actor("ann"),
        ]
    );
    drop(store);
}

#[test]
fn a_store_with_expressions_queries_their_fields_like_indexed_ones() {
    let schema = Schema::new().kind(
        "task",
        KindSchema::new()
            .field("tags", FieldType::List)
            .derived_as("tag_count", "size(item.fields.tags)"),
    );
    let mut store = Store::in_memory(schema).unwrap();
    let id = store
        .put(Change::create("task").push("tags", "a").push("tags", "b"))
        .unwrap();
    assert_eq!(
        store
            .query(&Query::kind("task").eq("tag_count", 2))
            .unwrap(),
        [id]
    );
    assert_eq!(store.derived(ItemId::generate()).unwrap(), BTreeMap::new());
}
