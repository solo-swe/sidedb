use std::collections::BTreeMap;

use super::*;
use crate::schema::Schema;
use crate::store::Store;
use crate::{Change, FieldType, ItemId, Query};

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
    let error = Expression::check("itme.id").unwrap_err();
    assert!(error.starts_with("itme isn't known"), "{error}");
    // A function the standard library lacks is refused wherever it's called, read or not
    for (source, function) in [
        ("now()", "now"),
        ("timestamp('2026-01-01T00:00:00Z')", "timestamp"),
        ("matches(item.id, 'a')", "matches"),
        ("item.fields.title.matches('^a')", "matches"),
        ("item.fields.title.lowerAscii()", "lowerAscii"),
        ("'Plan'.lowerAscii()", "lowerAscii"),
        ("math.greatest(1, 2)", "greatest"),
        ("optional.nothing()", "nothing"),
        ("item.deleted ? size(item.id) : now()", "now"),
        (
            "neighbors.exists(n, n.item.fields.title.trim() == '')",
            "trim",
        ),
        ("[1, clock()]", "clock"),
        ("{'a': 1, clock(): 2}", "clock"),
        ("{'a': clock()}", "clock"),
        ("T{a: clock()}", "clock"),
    ] {
        let error = Expression::check(source).unwrap_err();
        assert_eq!(
            error,
            format!("{function}() isn't a function: an expression has CEL's standard functions"),
            "{source}"
        );
    }
    for source in [
        "item.id",
        "size(neighbors)",
        "optional.of(1).value()",
        "optional.none().orValue(1)",
        "item.fields.?due.orValue(-item.fields.n)",
        "T{a: 1} == T{a: 1}",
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
fn a_rule_that_settles_reads_item_and_values_and_cels_functions() {
    for source in [
        "values[0]",
        "'done' in values ? 'done' : null",
        "size(values) == 2 ? (values[0] > values[1] ? values[0] : values[1]) : null",
        "item.fields.title == 'T' ? values[0] : null",
        "has(item.fields.owner) ? values[0] : null",
        "null",
    ] {
        assert_eq!(Expression::check_resolve(source), Ok(()), "{source}");
    }
    let refused = [
        (
            "size(neighbors) > 0 ? values[0] : null",
            "neighbors isn't known: a rule reads item and values, with CEL's standard functions",
        ),
        (
            "now()",
            "now() isn't a function: an expression has CEL's standard functions",
        ),
    ];
    for (source, reason) in refused {
        assert_eq!(
            Expression::check_resolve(source),
            Err(reason.to_owned()),
            "{source}"
        );
    }
    assert!(Expression::check_resolve("values[").is_err());
    // A derived field's expression doesn't read values
    assert!(
        Expression::check("values[0]")
            .unwrap_err()
            .starts_with("values isn't known")
    );
}

#[test]
fn a_kinds_rules_leave_out_what_doesnt_compile_and_derive_the_rest() {
    let (store, item, neighbors) = task();
    let kind = KindSchema::new()
        .derived("good", "size(item.fields.tags)")
        .derived("broken", "(")
        .derived("missing", "item.fields.due")
        .event(
            "planned",
            EventRule::new("!item.fields.done", "42")
                .subject("item.fields.title")
                .group("'Sprint ' + string(size(item.fields.tags))")
                .actor("'ann'"),
        )
        .event("never", EventRule::new("item.fields.done", "1"))
        .event("not_bool", EventRule::new("1", "1"))
        .event("no_time", EventRule::new("true", "'soon'"))
        .event(
            "odd_text",
            EventRule::new("true", "7")
                .subject("1")
                .group("item.fields.missing")
                .actor("2"),
        )
        .event("broken", EventRule::new("(", "1"))
        .event("broken_subject", EventRule::new("true", "1").subject("("))
        .event("broken_group", EventRule::new("true", "1").group("("));
    let rules = KindRules::compile(&kind);
    assert!(!rules.is_empty());
    assert!(KindRules::compile(&KindSchema::new()).is_empty());

    // A field a rule declines (missing) has no value, whatever was there
    let mut derived = DerivedData {
        fields: [("missing".to_owned(), Scalar::from("before"))].into(),
        events: Vec::new(),
    };
    rules.apply(&item, &neighbors, &mut derived);
    assert_eq!(
        derived.fields,
        BTreeMap::from([("good".to_owned(), Scalar::Int(2))])
    );
    assert_eq!(
        derived.events,
        [
            Event::new(7, "odd_text"),
            Event::new(42, "planned")
                .subject("Plan the trip")
                .group("Sprint 2")
                .actor("ann"),
        ]
    );
    drop(store);
}

#[test]
fn an_expression_reads_neighbors_wherever_it_names_them() {
    let cases = [
        // Not at all, or only as text or a field's name
        ("item.fields.title", false),
        ("'neighbors'", false),
        ("item.fields.neighbors", false),
        ("has(item.fields.neighbors)", false),
        // Named, alone or deep within
        ("neighbors", true),
        ("size(neighbors)", true),
        ("neighbors[0].item.id", true),
        ("has(neighbors.x)", true),
        ("neighbors.filter(n, n.edge.rel == 'in').size()", true),
        ("[1, 2].exists(x, size(neighbors) > x)", true),
        ("[item.id, size(neighbors)]", true),
        ("{'n': neighbors}", true),
        ("{neighbors: 1}", true),
        ("Pair{first: neighbors}", true),
        ("Pair{first: 1}", false),
        ("item.deleted ? 0 : size(neighbors)", true),
        // A comprehension's own variable of that name counts too: reading too much is safe, too little isn't
        ("[1].exists(neighbors, neighbors > 0)", true),
    ];
    for (source, reads) in cases {
        let expression = Expression::compile(source).unwrap();
        assert_eq!(expression.reads_neighbors(), reads, "{source}");
    }
}

#[test]
fn a_kinds_rules_read_neighbors_when_any_of_its_expressions_does() {
    let reads = |kind: KindSchema| KindRules::compile(&kind).reads_neighbors();
    assert!(!reads(KindSchema::new()));
    assert!(!reads(
        KindSchema::new()
            .derived("n", "size(item.fields.tags)")
            .event("e", EventRule::new("true", "1").subject("'w'").actor("'a'"))
    ));
    assert!(reads(KindSchema::new().derived("n", "size(neighbors)")));
    for rule in [
        EventRule::new("size(neighbors) > 0", "1"),
        EventRule::new("true", "size(neighbors)"),
        EventRule::new("true", "1").subject("string(size(neighbors))"),
        EventRule::new("true", "1").group("string(size(neighbors))"),
        EventRule::new("true", "1").actor("string(size(neighbors))"),
    ] {
        assert!(
            reads(KindSchema::new().event("e", rule.clone())),
            "{rule:?}"
        );
    }
    // One that doesn't compile derives nothing, so it reads nothing
    assert!(!reads(KindSchema::new().derived("n", "size(neighbors")));
}

#[test]
fn a_store_with_expressions_queries_their_fields_like_indexed_ones() {
    let schema = Schema::new().kind(
        "task",
        KindSchema::new()
            .field("tags", FieldType::List)
            .derived("tag_count", "size(item.fields.tags)"),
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

/// The derived data guide (`docs/SideDBDerivedDataGuide.md`): every example in it must give what it says
const GUIDE: &str = include_str!("../../docs/SideDBDerivedDataGuide.md");

/// The guide's sample: a task with a field of every type, and two subtasks linking to it, one done.
fn guide_sample() -> (Store, Item, Vec<Neighbor>) {
    let schema = Schema::new().kind(
        "task",
        KindSchema::new()
            .field("title", FieldType::Scalar)
            .field("notes", FieldType::Text)
            .field("tags", FieldType::List)
            .field("estimate", FieldType::Scalar)
            .field("spent", FieldType::Counter)
            .field("done", FieldType::Scalar)
            .field("priority", FieldType::Scalar)
            .link("subtask_of", ["task"]),
    );
    let mut store = Store::in_memory(schema).unwrap();
    let id = store
        .put(
            Change::create("task")
                .set("title", "Plan the trip")
                .set_text("notes", "Book trains, then hotels")
                .push("tags", "travel")
                .push("tags", "home")
                .set("estimate", 3_i64)
                .increment("spent", 1.5)
                .set("done", false)
                .set("priority", 2_i64),
        )
        .unwrap();
    for (title, estimate, done) in [("Book the train", 1_i64, true), ("Pack", 2, false)] {
        store
            .put(
                Change::create("task")
                    .set("title", title)
                    .set("estimate", estimate)
                    .set("done", done)
                    .link("subtask_of", id),
            )
            .unwrap();
    }
    let item = store.get(id).unwrap().unwrap();
    let neighbors = store
        .links_of(id, None, crate::Direction::Incoming)
        .unwrap()
        .into_iter()
        .map(|edge| Neighbor {
            item: store.get(edge.from).unwrap().unwrap(),
            edge,
        })
        .collect();
    (store, item, neighbors)
}

/// What the guide says an example gives.
#[derive(Debug, PartialEq)]
enum GuideResult {
    Value(Scalar),
    NoValue,
    Refused,
}

/// A result as the guide writes it: `` `literal` ``, "no value", or "refused…".
fn guide_result(cell: &str) -> Option<GuideResult> {
    if cell.starts_with("no value") {
        return Some(GuideResult::NoValue);
    }
    if cell.starts_with("refused") {
        return Some(GuideResult::Refused);
    }
    let literal = cell.strip_prefix('`')?.split('`').next()?;
    Some(GuideResult::Value(match literal {
        "true" => Scalar::Bool(true),
        "false" => Scalar::Bool(false),
        _ if literal.starts_with('\'') => Scalar::String(literal.trim_matches('\'').to_owned()),
        _ if literal.contains('.') => Scalar::Float(literal.parse().ok()?),
        _ => Scalar::Int(literal.parse().ok()?),
    }))
}

/// The guide's examples: each table row of an expression and what it gives, and each recipe with its result.
fn guide_examples() -> Vec<(String, GuideResult)> {
    let mut examples = Vec::new();
    for line in GUIDE.lines() {
        let cells: Vec<String> = line
            .replace("\\|", "\u{0}")
            .split(" | ")
            .map(|cell| cell.trim_matches(['|', ' ']).replace('\u{0}', "|"))
            .collect();
        let [expression, result] = cells.as_slice() else {
            continue;
        };
        let (Some(expression), Some(result)) = (
            expression
                .strip_prefix('`')
                .and_then(|e| e.strip_suffix('`')),
            guide_result(result),
        ) else {
            continue;
        };
        examples.push((expression.to_owned(), result));
    }
    for recipe in GUIDE.split("```cel\n").skip(1) {
        let (source, after) = recipe.split_once("```").unwrap();
        let said = after
            .split("On the sample: ")
            .nth(1)
            .unwrap_or_else(|| panic!("no result after {source}"));
        examples.push((
            source.trim().to_owned(),
            guide_result(said).unwrap_or_else(|| panic!("{said}")),
        ));
    }
    examples
}

/// What `sources` read of a neighbor: everything, or the fields by name and whether the stamps are read.
fn reads(sources: &[&str]) -> NeighborReads {
    let compiled: Vec<Expression> = sources
        .iter()
        .map(|s| Expression::compile(s).unwrap())
        .collect();
    NeighborReads::of(&compiled)
}

fn fields_read(fields: &[&str], stamps: bool) -> NeighborReads {
    NeighborReads {
        everything: false,
        fields: fields.iter().map(|f| (*f).to_owned()).collect(),
        stamps,
    }
}

fn everything_read() -> NeighborReads {
    NeighborReads {
        everything: true,
        ..NeighborReads::default()
    }
}

#[test]
fn what_an_expression_reads_of_a_neighbor_follows_its_values() {
    let cases = [
        // Its links and its tombstone are always seen, its ID and kind never change: none is recorded
        ("size(neighbors)", fields_read(&[], false)),
        (
            "neighbors.exists(n, n.item.deleted || n.edge.rel == 'in' || n.item.id == '' || n.item.kind == 'task')",
            fields_read(&[], false),
        ),
        // The item's own fields aren't a neighbor's
        ("item.fields.title == 'x'", fields_read(&[], false)),
        ("item['fields']['title'] == 'x'", fields_read(&[], false)),
        // A field by name: selected, tested, indexed by a literal
        (
            "size(neighbors.filter(n, has(n.item.fields.status) && n.item.fields.status == 'done'))",
            fields_read(&["status"], false),
        ),
        (
            "neighbors[0].item.fields['title']",
            fields_read(&["title"], false),
        ),
        (
            "neighbors[0]['item']['fields'].z",
            fields_read(&["z"], false),
        ),
        // Followed through map, filter, all with two variables, concatenation and a conditional
        (
            "neighbors.map(n, n.item).filter(i, i.fields.points > 0)",
            fields_read(&["points"], false),
        ),
        (
            "neighbors.map(n, n.item.fields).filter(f, f.done)",
            fields_read(&["done"], false),
        ),
        (
            "neighbors.map(n, n.item.fields.a, n.item.fields.b)",
            fields_read(&["a", "b"], false),
        ),
        (
            "(neighbors + neighbors).exists(n, n.item.fields.y)",
            fields_read(&["y"], false),
        ),
        (
            "(size(neighbors) > 0 ? neighbors[0].item : item).fields.status",
            fields_read(&["status"], false),
        ),
        // Several expressions together
        (
            "neighbors.exists(n, n.item.fields.a)\nneighbors.exists(n, n.item.fields.b)",
            fields_read(&["a", "b"], false),
        ),
        // When it was last written, or by whom
        (
            "neighbors.exists(n, n.item.last_updated_at > 0)",
            fields_read(&[], true),
        ),
        (
            "neighbors.exists(n, has(n.item.last_updated_by.email))",
            fields_read(&[], true),
        ),
        // A comprehension's variable named neighbors is no neighbor
        (
            "[1].exists(neighbors, neighbors > 0)",
            fields_read(&[], false),
        ),
        (
            "[1, 2].map(x, x).exists(neighbors, neighbors > 0)",
            fields_read(&[], false),
        ),
        // Used whole: compared, converted, iterated by its keys, measured, indexed by a computed name, put in a map
        ("neighbors.exists(n, n.item == item)", everything_read()),
        ("string(neighbors)", everything_read()),
        (
            "neighbors.exists(n, 'done' in n.item.fields)",
            everything_read(),
        ),
        (
            "neighbors.exists(n, n.item.fields.exists(k, k == 'x'))",
            everything_read(),
        ),
        ("neighbors[0].item.exists(k, true)", everything_read()),
        ("size(neighbors[0].item.fields)", everything_read()),
        (
            "neighbors[0].item.fields[item.fields.key]",
            everything_read(),
        ),
        ("neighbors[neighbors[0]]", everything_read()),
        ("{'a': neighbors[0].item}.a", everything_read()),
        ("{neighbors[0]: 1}", everything_read()),
        ("T{a: neighbors[0].item}", everything_read()),
        ("neighbors.filter(n, n.item)", everything_read()),
        (
            "neighbors.exists(n, n.item.fields) ? 1 : 2",
            everything_read(),
        ),
        // Two shapes it can't make one
        (
            "(true ? neighbors[0].item : neighbors[0]).edge",
            everything_read(),
        ),
        ("[neighbors[0], neighbors[0].item]", everything_read()),
        ("neighbors + [neighbors[0].item]", everything_read()),
        ("neighbors[0] + neighbors[0]", everything_read()),
        // Not a macro of the standard library: a call, given the neighbors whole
        ("neighbors.all(i, n, n.item.fields.x)", everything_read()),
    ];
    for (source, expected) in cases {
        let sources: Vec<&str> = source.split('\n').collect();
        assert_eq!(reads(&sources), expected, "{source}");
    }
}

/// `operand.field`, as cel builds it.
fn select(operand: IdedExpr, field: &str) -> IdedExpr {
    IdedExpr {
        id: 0,
        expr: Expr::Select(cel::common::ast::SelectExpr {
            operand: Box::new(operand),
            field: field.to_owned(),
            test: false,
        }),
    }
}

fn ident(name: &str) -> IdedExpr {
    IdedExpr {
        id: 0,
        expr: Expr::Ident(name.to_owned()),
    }
}

fn literal_true() -> IdedExpr {
    IdedExpr {
        id: 0,
        expr: Expr::Literal(LiteralValue::Boolean(true.into())),
    }
}

/// `range.exists(first, second, step)`, with two variables, as an extension's macro would build it: none of the
/// standard library does.
fn two_variables(range: IdedExpr, step: IdedExpr) -> ComprehensionExpr {
    ComprehensionExpr {
        iter_range: range,
        iter_var: "i".into(),
        iter_var2: Some("n".into()),
        accu_var: "a".into(),
        accu_init: literal_true(),
        loop_cond: literal_true(),
        loop_step: step,
        result: ident("a"),
    }
}

#[test]
fn a_comprehension_with_two_variables_is_followed_over_a_list() {
    // Over a list, the first is the index and the second the element
    let mut found = NeighborReads::default();
    found.comprehension(
        &two_variables(
            ident("neighbors"),
            select(select(select(ident("n"), "item"), "fields"), "x"),
        ),
        &Scope::default(),
        0,
    );
    assert_eq!(found, fields_read(&["x"], false));
    let mut found = NeighborReads::default();
    found.comprehension(
        &two_variables(ident("neighbors"), ident("i")),
        &Scope::default(),
        0,
    );
    assert_eq!(found, fields_read(&[], false));
    // Over a plain value, both are plain
    let mut found = NeighborReads::default();
    found.comprehension(
        &two_variables(ident("item"), ident("n")),
        &Scope::default(),
        0,
    );
    assert_eq!(found, fields_read(&[], false));
}

#[test]
fn an_expression_too_deep_or_never_settling_for_the_analysis_reads_everything() {
    // Deeper than any expression that parses: selections 100 deep
    let mut deep = ident("neighbors");
    for _ in 0..100 {
        deep = select(deep, "item");
    }
    let mut found = NeighborReads::default();
    found.shape(&deep, &Scope::default(), 0);
    assert_eq!(found, everything_read());

    // A comprehension whose accumulator nests one list deeper each step: no macro builds one
    let comprehension = ComprehensionExpr {
        iter_range: ident("neighbors"),
        iter_var: "n".into(),
        iter_var2: None,
        accu_var: "a".into(),
        accu_init: IdedExpr {
            id: 0,
            expr: Expr::List(cel::common::ast::ListExpr {
                elements: Vec::new(),
                optional_indices: Vec::new(),
            }),
        },
        loop_cond: IdedExpr {
            id: 0,
            expr: Expr::Literal(LiteralValue::Boolean(true.into())),
        },
        loop_step: IdedExpr {
            id: 0,
            expr: Expr::List(cel::common::ast::ListExpr {
                elements: vec![ident("a")],
                optional_indices: Vec::new(),
            }),
        },
        result: ident("a"),
    };
    let mut found = NeighborReads::default();
    found.comprehension(&comprehension, &Scope::default(), 0);
    assert_eq!(found, everything_read());
}

#[test]
fn a_neighbors_change_is_seen_when_it_changes_what_is_read() {
    let changed =
        |fields: &[&str]| -> BTreeSet<String> { fields.iter().map(|f| (*f).to_owned()).collect() };
    let cases = [
        // (what is read, the fields changed, whether the stamps changed, seen)
        (
            fields_read(&["status"], false),
            changed(&["status"]),
            false,
            true,
        ),
        (
            fields_read(&["status"], false),
            changed(&["title"]),
            true,
            false,
        ),
        (fields_read(&["status"], false), changed(&[]), false, false),
        (fields_read(&[], true), changed(&[]), true, true),
        (fields_read(&[], true), changed(&["title"]), false, false),
        (everything_read(), changed(&["title"]), false, true),
        (everything_read(), changed(&[]), true, true),
        // Nothing changed: even an expression reading everything derives the same
        (everything_read(), changed(&[]), false, false),
    ];
    for (i, (reads, fields, stamps, seen)) in cases.into_iter().enumerate() {
        assert_eq!(reads.sees(&fields, stamps), seen, "case {i}");
    }
}

#[test]
fn no_guide_example_derives_differently_when_a_neighbors_field_it_doesnt_read_changes() {
    // The analysis is checked against evaluation: a field it says no example reads is changed, removed, or added, on
    // every neighbor, and what the example derives stays the same
    let (_store, item, neighbors) = guide_sample();
    let outcome = |source: &str, neighbors: &[Neighbor]| {
        Expression::compile(source)
            .unwrap()
            .eval(&Input::new(&item, neighbors))
            .ok()
            .and_then(scalar_of)
    };
    let mut checked = 0;
    for (source, _) in guide_examples() {
        if Expression::check(&source).is_err()
            || !names(&Expression::compile(&source).unwrap().0, "neighbors")
        {
            continue;
        }
        let read = reads(&[&source]);
        if read.everything {
            continue;
        }
        let before = outcome(&source, &neighbors);
        let names: BTreeSet<String> = neighbors
            .iter()
            .flat_map(|n| n.item.fields().map(|(name, _)| name.to_owned()))
            .chain(["unread".to_owned()])
            .filter(|name| !read.fields.contains(name))
            .collect();
        for name in &names {
            for replacement in [Some(Value::Scalar(Scalar::String("changed".into()))), None] {
                let changed: Vec<Neighbor> = neighbors
                    .iter()
                    .map(|n| {
                        let mut fields: BTreeMap<String, Value> = n
                            .item
                            .fields()
                            .map(|(k, v)| (k.to_owned(), v.clone()))
                            .collect();
                        match &replacement {
                            Some(value) => fields.insert(name.clone(), value.clone()),
                            None => fields.remove(name),
                        };
                        Neighbor {
                            edge: n.edge.clone(),
                            item: n.item.clone().viewed_as(n.item.kind().clone(), fields),
                        }
                    })
                    .collect();
                assert_eq!(
                    outcome(&source, &changed),
                    before,
                    "{source}: {name} set to {replacement:?}"
                );
            }
        }
        checked += 1;
    }
    assert!(checked > 10, "{checked} examples read neighbors");
}

#[test]
fn every_example_in_the_derived_data_guide_gives_what_it_says_for_its_sample() {
    let (_store, item, neighbors) = guide_sample();
    let input = Input::new(&item, &neighbors);
    let examples = guide_examples();
    assert!(examples.len() > 100, "{} examples", examples.len());
    let wrong: Vec<String> = examples
        .iter()
        .filter_map(|(source, said)| {
            let found = match Expression::check(source) {
                Err(_) => GuideResult::Refused,
                Ok(()) => Expression::compile(source)
                    .unwrap()
                    .eval(&input)
                    .ok()
                    .and_then(scalar_of)
                    .map_or(GuideResult::NoValue, GuideResult::Value),
            };
            (found != *said)
                .then(|| format!("{source}: the guide says {said:?}, it gives {found:?}"))
        })
        .collect();
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
}
