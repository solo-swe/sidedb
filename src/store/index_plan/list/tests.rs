use std::collections::BTreeSet;

use super::super::fake_contents::{
    BY_RANK_AND_NUMBER, BY_STATUS_AND_RANK, FakeContents, LABELS, NUMBER, RANK, STATUS, TOPICS,
};
use super::*;
use crate::page::SortPlace;
use crate::{Error, Position, SortKey};

const MANY: i64 = FEW_MATCHES + 1;

fn text(text: &str) -> IndexValue {
    IndexValue::Text(text.to_owned())
}

fn key(column: FieldColumn) -> KeyColumn {
    KeyColumn {
        column: column.column,
        descending: false,
    }
}

fn descending(column: FieldColumn) -> KeyColumn {
    KeyColumn {
        column: column.column,
        descending: true,
    }
}

fn tasks() -> Query {
    Query::kind("task")
}

fn todo() -> Query {
    tasks().eq("status", "todo")
}

fn rank_then_number() -> Order {
    Order::by([SortKey::descending("rank"), "number".into()])
}

fn after(query: &Query, values: &[IndexValue], id: ItemId) -> Query {
    let place = SortPlace::Fields(values.to_vec());
    let position = Position::of_item(&query.order, &place, id);
    query.clone().after(position)
}

fn plan(query: &Query, index: &FakeContents) -> ListPlan {
    ListPlan::of(query, index).unwrap().unwrap()
}

#[test]
fn a_kinds_table_answers_lists_by_its_fields_and_by_id_with_filters() {
    let by_field = Order::by(["rank"]);
    for (query, answered) in [
        (tasks(), false),
        (todo(), true),
        (Query::all().eq("status", "todo"), false),
        (tasks().order(by_field.clone()), true),
        (Query::all().order(by_field), true),
        (todo().order(Order::Creation), false),
        (todo().order(Order::LastUpdateNewestFirst), false),
    ] {
        assert_eq!(reads_a_kinds_table(&query), answered, "{query:?}");
    }
}

#[test]
fn a_condition_matches_its_scalars_and_null_as_nothing() {
    let nested = Scalar::List(vec!["x".into()]);
    for (condition, nothing, values) in [
        (Condition::Empty, true, vec![]),
        (Condition::Eq(Scalar::Null), true, vec![]),
        (Condition::Eq("todo".into()), false, vec![text("todo")]),
        (Condition::Eq(nested.clone()), false, vec![]),
        (Condition::In(vec![]), false, vec![]),
        (
            Condition::In(vec![
                1.into(),
                Scalar::Null,
                nested,
                true.into(),
                Scalar::Null,
            ]),
            true,
            vec![IndexValue::Integer(1), IndexValue::Integer(1)],
        ),
    ] {
        let of = ValueCondition::of(&condition);
        assert_eq!(of.matches_no_item(), !nothing && values.is_empty());
        assert_eq!(of, ValueCondition { nothing, values }, "{condition:?}");
    }
}

#[test]
fn a_filter_is_told_by_its_column_unless_lists_or_nothing_match_it_too() {
    use FilterTest::{ColumnHasNothing, ColumnHasOneOfTheValues, ItemIsAMatch};
    let index = FakeContents::default().with_list(TOPICS, vec![text("tax")]);
    let or_nothing = tasks().is_in("status", [Scalar::Null, "todo".into()]);
    let several = tasks().is_in("status", ["todo".into(), "done".into()]);
    for (query, column, test, keeps_one_value) in [
        (tasks().empty("status"), STATUS, ColumnHasNothing, true),
        (tasks().empty("labels"), LABELS, ColumnHasNothing, true),
        (todo(), STATUS, ColumnHasOneOfTheValues, true),
        (several, STATUS, ColumnHasOneOfTheValues, false),
        (or_nothing, STATUS, ItemIsAMatch, false),
        (tasks().eq("labels", "ui"), LABELS, ItemIsAMatch, false),
        (tasks().eq("topics", "tax"), TOPICS, ItemIsAMatch, false),
        (
            tasks().eq("topics", "x"),
            TOPICS,
            ColumnHasOneOfTheValues,
            true,
        ),
    ] {
        let source = plan(&query, &index).source;
        let [filter] = &source.filters[..] else {
            panic!("{query:?}: one filter: {source:?}");
        };
        assert_eq!((filter.column, filter.test), (column, test), "{query:?}");
        assert_eq!(filter.keeps_one_value(), keeps_one_value, "{query:?}");
        assert_eq!(source.access, Access::Any);
        assert_eq!(source.looks_items_up, test == ItemIsAMatch, "{query:?}");
    }
}

#[test]
fn a_list_no_item_can_match_has_no_plan() {
    for query in [
        tasks().is_in("status", []),
        todo().eq("status", Scalar::List(vec![])),
        todo().eq("title", "not indexed"),
        Query::kind("note").eq("status", "todo"),
    ] {
        let none = ListPlan::of(&query, &FakeContents::default()).unwrap();
        assert_eq!(none, None, "{query:?}");
    }
}

#[test]
fn a_list_is_read_from_the_index_with_its_order_unless_a_filter_has_few_items() {
    let few = |field| FakeContents::matching([(field, FEW_MATCHES)]);
    let many = || FakeContents::matching([(STATUS, MANY), (TOPICS, MANY)]);
    let taxed = || todo().eq("topics", "tax");
    let by = |fields: &[&str]| Order::by(fields.iter().copied());
    for (query, order, index, access) in [
        (tasks(), Order::Id, many(), Access::Any),
        (
            tasks(),
            rank_then_number(),
            many(),
            Access::Declared(BY_RANK_AND_NUMBER),
        ),
        (
            tasks(),
            by(&["number"]),
            many(),
            Access::Column(NUMBER.column),
        ),
        // Ends in the order's keys, but begins with one no filter keeps to a value
        (tasks(), by(&["rank"]), many(), Access::Column(RANK.column)),
        (tasks(), by(&["rank", "number"]), many(), Access::Any),
        (
            tasks().with_deleted(),
            rank_then_number(),
            many(),
            Access::Any,
        ),
        // The index has the filter's items together: however few they are
        (
            todo(),
            by(&["rank"]),
            many(),
            Access::Declared(BY_STATUS_AND_RANK),
        ),
        (
            todo(),
            by(&["rank"]),
            few(STATUS),
            Access::Declared(BY_STATUS_AND_RANK),
        ),
        (
            tasks().empty("status"),
            by(&["rank"]),
            many(),
            Access::Declared(BY_STATUS_AND_RANK),
        ),
        (
            tasks().is_in("status", ["todo".into(), "done".into()]),
            by(&["rank"]),
            many(),
            Access::Column(RANK.column),
        ),
        (todo(), rank_then_number(), few(STATUS), Access::Matches(0)),
        (
            todo(),
            rank_then_number(),
            many(),
            Access::Declared(BY_RANK_AND_NUMBER),
        ),
        (
            taxed(),
            by(&["rank"]),
            FakeContents::matching([(STATUS, 1), (TOPICS, FEW_MATCHES)]),
            Access::Matches(1),
        ),
        (
            taxed(),
            by(&["rank"]),
            many(),
            Access::Declared(BY_STATUS_AND_RANK),
        ),
        (taxed(), by(&["rank", "number"]), many(), Access::Any),
    ] {
        let query = query.order(order);
        assert_eq!(plan(&query, &index).source.access, access, "{query:?}");
    }
}

#[test]
fn a_filters_matches_are_counted_among_the_items_the_query_lists() {
    let index = FakeContents::matching([(STATUS, MANY)]);
    let _ = plan(&todo().order(rank_then_number()), &index);
    assert_eq!(
        *index.counted_with_deleted.borrow(),
        BTreeSet::from([false])
    );
}

#[test]
fn a_list_from_its_start_is_one_part_or_two_along_a_columns_index() {
    use OrderTerm::{Value, ValueThenNothing};
    let index = FakeContents::default();
    let whole = |order| ListPart {
        within: vec![],
        order,
    };
    let declared = plan(&tasks().order(rank_then_number()), &index);
    assert_eq!(declared.keys, [descending(RANK), key(NUMBER)]);
    let both = vec![
        ValueThenNothing(descending(RANK)),
        ValueThenNothing(key(NUMBER)),
    ];
    assert_eq!(declared.parts, [whole(both)]);

    let column = plan(&tasks().order(Order::by(["number"])), &index);
    assert_eq!(
        column.parts,
        [
            ListPart {
                within: vec![vec![KeyBound::HasValue(key(NUMBER))]],
                order: vec![Value(key(NUMBER))],
            },
            ListPart {
                within: vec![vec![KeyBound::Is(key(NUMBER), IndexValue::Nothing)]],
                order: vec![],
            },
        ]
    );
    assert_eq!(plan(&todo(), &index).parts, [whole(vec![])]);
}

#[test]
fn a_page_in_an_indexs_order_is_read_in_steps_nearest_first() {
    use KeyBound::{HasLaterId, Is, IsPast};
    use OrderTerm::{Value, ValueThenNothing};
    let id = ItemId::generate();
    let (rank, number) = (descending(RANK), key(NUMBER));
    let (nothing, one, five) = (
        IndexValue::Nothing,
        IndexValue::Integer(1),
        IndexValue::Integer(5),
    );
    let past_rank = [
        (
            vec![IsPast(rank, one.clone())],
            vec![Value(rank), ValueThenNothing(number)],
        ),
        (
            vec![Is(rank, nothing.clone())],
            vec![ValueThenNothing(number)],
        ),
    ];
    let equal_in_both = |number_value: &IndexValue| {
        let bounds = vec![
            Is(rank, one.clone()),
            Is(number, number_value.clone()),
            HasLaterId(id),
        ];
        (bounds, vec![])
    };
    let past_number = [
        (
            vec![Is(rank, one.clone()), IsPast(number, five.clone())],
            vec![Value(number)],
        ),
        (
            vec![Is(rank, one.clone()), Is(number, nothing.clone())],
            vec![],
        ),
    ];
    let query = tasks().order(rank_then_number());
    for (values, steps) in [
        (
            [one.clone(), five.clone()],
            [
                vec![equal_in_both(&five)],
                past_number.to_vec(),
                past_rank.to_vec(),
            ]
            .concat(),
        ),
        // Nothing comes after no value in a key: the next step is past the key before
        (
            [one.clone(), nothing.clone()],
            [vec![equal_in_both(&nothing)], past_rank.to_vec()].concat(),
        ),
        (
            [nothing.clone(), nothing.clone()],
            vec![(
                vec![
                    Is(rank, nothing.clone()),
                    Is(number, nothing.clone()),
                    HasLaterId(id),
                ],
                vec![],
            )],
        ),
    ] {
        let page = plan(&after(&query, &values, id), &FakeContents::default());
        let expected: Vec<ListPart> = steps
            .into_iter()
            .map(|(bounds, order)| ListPart {
                within: vec![bounds],
                order,
            })
            .collect();
        assert_eq!(page.parts, expected, "{values:?}");
    }
}

#[test]
fn a_page_of_a_sorted_list_is_one_part_within_any_of_its_steps() {
    use KeyBound::{HasLaterId, Is, IsPast};
    let id = ItemId::generate();
    let (rank, number) = (key(RANK), key(NUMBER));
    let one = IndexValue::Integer(1);
    let sorted = tasks().order(Order::by(["rank", "number"]));
    let values = [one.clone(), IndexValue::Nothing];
    let page = plan(&after(&sorted, &values, id), &FakeContents::default());
    assert_eq!(
        page.parts,
        [ListPart {
            within: vec![
                vec![
                    Is(rank, one.clone()),
                    Is(number, IndexValue::Nothing),
                    HasLaterId(id),
                ],
                vec![IsPast(rank, one)],
                vec![Is(rank, IndexValue::Nothing)],
            ],
            order: vec![
                OrderTerm::ValueThenNothing(rank),
                OrderTerm::ValueThenNothing(number),
            ],
        }]
    );
    let by_id = todo().after(Position::new(Order::Id, None, id));
    assert_eq!(
        plan(&by_id, &FakeContents::default()).parts,
        [ListPart {
            within: vec![vec![HasLaterId(id)]],
            order: vec![],
        }]
    );
}

#[test]
fn an_order_there_cannot_be_is_refused_with_why() {
    let by = |fields: &[&str]| tasks().order(Order::by(fields.iter().copied()));
    let elsewhere = Position::new(Order::Creation, None, ItemId::generate());
    for (query, why) in [
        (
            Query::all().order(Order::by(["rank"])),
            "by fields without a kind: they are one kind's",
        ),
        (by(&[]), "by no field"),
        (by(&["rank", "number", "rank"]), "by rank twice"),
        (by(&["labels"]), "by labels, a list"),
        (
            by(&["title"]),
            "by title, which isn't an indexed or derived field of task",
        ),
        (
            Query::kind("note").order(Order::by(["rank"])),
            "by rank, which isn't an indexed or derived field of note",
        ),
        (
            by(&["rank"]).after(elsewhere),
            "can't continue a list of items in the order rank",
        ),
    ] {
        let refused = ListPlan::of(&query, &FakeContents::default()).unwrap_err();
        assert!(
            matches!(&refused, Error::InvalidArgument(said) if said.ends_with(why)),
            "{refused}"
        );
    }
}
