use super::super::fake_contents::{FakeContents, LABELS, STATUS, TOPICS};
use super::super::list::{Access, FilterTest};
use super::*;
use crate::{ItemId, Position, Scalar};

fn plan(query: &CountQuery, index: &FakeContents) -> CountPlan {
    CountPlan::of(query, index).unwrap().unwrap()
}

fn todo() -> Query {
    Query::kind("task").eq("status", "todo")
}

#[test]
fn a_count_reads_the_column_the_elements_of_its_lists_or_both() {
    let tax = || vec![IndexValue::Text("tax".into())];
    let no_lists = FakeContents::default;
    let lists = || FakeContents::default().with_list(TOPICS, tax());
    let the_column = ElementSource::TheColumn;
    for (field, index, column, values) in [
        ("status", no_lists(), STATUS, CountedValues::Column),
        ("topics", no_lists(), TOPICS, CountedValues::Column),
        ("topics", lists(), TOPICS, CountedValues::Both(the_column)),
        (
            "labels",
            no_lists(),
            LABELS,
            CountedValues::Elements(the_column),
        ),
    ] {
        let plan = plan(&CountQuery::new(Query::kind("task"), field), &index);
        assert_eq!((plan.column, plan.values), (column, values), "{field}");
        assert!(plan.every_item);
        assert_eq!(plan.after, None);
        assert_eq!(plan.source.access, Access::Any);
    }
}

#[test]
fn the_elements_of_few_items_are_looked_up_and_of_many_found_along_the_column() {
    let many = 1_001;
    for (items, matches, source) in [
        (todo(), vec![(STATUS, 1_000)], ElementSource::FewItems),
        (
            todo(),
            vec![(STATUS, many)],
            ElementSource::TheColumnFiltered,
        ),
        (
            todo().eq("topics", "tax"),
            vec![(STATUS, many), (TOPICS, 0)],
            ElementSource::FewItems,
        ),
        (
            Query::kind("task").created_by("ada"),
            vec![],
            ElementSource::TheColumnFiltered,
        ),
    ] {
        let index = FakeContents::matching(matches);
        let plan = plan(&CountQuery::new(items.clone(), "labels"), &index);
        assert_eq!(plan.values, CountedValues::Elements(source), "{items:?}");
        assert!(!plan.every_item, "{items:?}");
    }
}

#[test]
fn a_filters_matches_are_counted_among_the_items_the_count_is_of() {
    for (items, with_deleted) in [(todo(), false), (todo().with_deleted(), true)] {
        let index = FakeContents::default();
        let _ = plan(&CountQuery::new(items, "labels"), &index);
        let counted = index.counted_with_deleted.borrow();
        assert_eq!(counted.iter().collect::<Vec<_>>(), [&with_deleted]);
    }
}

#[test]
fn a_filter_by_a_lists_element_has_its_items_looked_up() {
    let labeled = Query::kind("task").eq("labels", "ui");
    let by_label = plan(
        &CountQuery::new(labeled, "status"),
        &FakeContents::default(),
    );
    assert!(by_label.source.looks_items_up);
    assert_eq!(by_label.source.filters[0].test, FilterTest::ItemIsAMatch);
    let by_status = plan(&CountQuery::new(todo(), "status"), &FakeContents::default());
    assert!(!by_status.source.looks_items_up);
}

#[test]
fn a_count_goes_on_after_its_position_and_nothing_follows_the_items_with_no_value() {
    let after = |value| {
        let position = Position::of_value("status", value);
        let query = CountQuery::new(Query::kind("task"), "status").after(position);
        CountPlan::of(&query, &FakeContents::default()).unwrap()
    };
    let doing = IndexValue::Text("doing".into());
    assert_eq!(after(doing.clone()).unwrap().after, Some(doing));
    assert_eq!(after(IndexValue::Nothing), None);
}

#[test]
fn a_filter_that_matches_no_item_leaves_nothing_to_count() {
    for items in [
        Query::kind("task").is_in("status", []),
        Query::kind("task").eq("status", Scalar::List(vec![])),
        todo().eq("title", "not indexed"),
    ] {
        let count = CountQuery::new(items, "status");
        assert_eq!(
            CountPlan::of(&count, &FakeContents::default()).unwrap(),
            None
        );
    }
}

#[test]
fn a_count_that_cannot_be_is_refused_with_why() {
    let task = || Query::kind("task");
    let of_items = Position::new(crate::Order::Id, None, ItemId::generate());
    for (query, why) in [
        (
            CountQuery::new(Query::all(), "status"),
            "its query names none",
        ),
        (CountQuery::new(task().limit(1), "status"), "of every item"),
        (
            CountQuery::new(task().after(of_items.clone()), "status"),
            "of every item",
        ),
        (
            CountQuery::new(task(), "title"),
            "it isn't an indexed or derived field of task",
        ),
        (
            CountQuery::new(Query::kind("note"), "status"),
            "it isn't an indexed or derived field of note",
        ),
        (
            CountQuery::new(task(), "status").after(of_items),
            "can't continue a list of the values of status",
        ),
    ] {
        let refused = CountPlan::of(&query, &FakeContents::default()).unwrap_err();
        assert!(
            matches!(&refused, Error::InvalidArgument(said) if said.contains(why)),
            "{refused}"
        );
    }
}
