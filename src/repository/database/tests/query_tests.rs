use std::sync::Arc;
use std::time::Duration;

use super::super::fixture_tests::{listed_titles, schema, task, titled};
use crate::page::{IndexValue, SortPlace};
use crate::store::FakeDriver;
use crate::{
    CountQuery, Database, Error, EventQuery, InMemoryRepository, Query, Repository, Scalar,
    SearchQuery, Width,
};

fn database() -> (Database, Arc<FakeDriver>) {
    let driver = Arc::new(FakeDriver::default());
    let repo = InMemoryRepository::on(driver.clone());
    let db = repo.create_with("tasks").schema(&schema()).build();
    (db.unwrap(), driver)
}

#[test]
fn a_list_gives_the_items_the_index_answers_and_a_count_how_many() {
    let (db, driver) = database();
    let items = db.items();
    let a = items.create(&task(), &titled("A")).unwrap();
    let b = items.create(&task(), &titled("B")).unwrap();
    let matching = Query::all().eq("status", "open");
    let answer = vec![(b, SortPlace::Time(None)), (a, SortPlace::Time(None))];
    driver.script(|answers| {
        for _ in 0..3 {
            answers.lists.push_back(answer.clone());
        }
    });
    assert_eq!(listed_titles(&items.list(&matching).unwrap()), ["B", "A"]);
    let first = items.ids(&matching.clone().limit(1)).unwrap();
    assert_eq!(first.entries, [b]);
    assert!(first.next.is_some());
    assert_eq!(items.count(&matching).unwrap(), 2);
}

#[test]
fn a_search_gives_its_matches_as_items_a_page_at_a_time() {
    let (db, driver) = database();
    let items = db.items();
    let a = items.create(&task(), &titled("A")).unwrap();
    let b = items.create(&task(), &titled("B")).unwrap();
    driver.script(|answers| {
        for _ in 0..2 {
            answers.searches.push_back(vec![b, a]);
        }
    });
    let query = SearchQuery::new("text").limit(1);
    let first = items.search(&query).unwrap();
    assert_eq!(listed_titles(&first), ["B"]);
    let rest = items.search(&query.after(first.next.unwrap())).unwrap();
    assert_eq!(listed_titles(&rest), ["A"]);
    assert_eq!(rest.next, None);
}

#[test]
fn a_count_by_a_field_gives_each_value_and_how_many_have_none() {
    let (db, driver) = database();
    driver.script(|answers| {
        answers.value_counts.push_back(vec![
            (IndexValue::Text("done".into()), 1),
            (IndexValue::Nothing, 2),
        ]);
    });
    let by_status = CountQuery::new(Query::kind("task"), "status");
    let counts: Vec<_> = db
        .items()
        .count_by(&by_status)
        .unwrap()
        .into_iter()
        .map(|status| (status.value, status.count))
        .collect();
    assert_eq!(counts, [(Some(Scalar::from("done")), 1), (None, 2)]);
}

#[test]
fn events_are_counted_whole_or_by_group_and_never_a_part_of_them() {
    let (db, driver) = database();
    let events = db.events();
    let second = Width::try_from(Duration::from_secs(1)).unwrap();
    driver.script(|answers| {
        answers
            .event_counts
            .push_back(vec![(String::new(), 1_000, 3)]);
        answers
            .event_counts
            .push_back(vec![("s1".to_owned(), 1_000, 2)]);
    });
    let whole = events.count(&EventQuery::new(), second).unwrap();
    assert_eq!(whole.len(), 1);
    assert_eq!(
        (whole[0].bucket, whole[0].group.as_str(), whole[0].count),
        (1_000, "", 3)
    );
    let by_group = events.count(&EventQuery::new().by_group(), second).unwrap();
    assert_eq!(by_group.len(), 1);
    assert_eq!((by_group[0].group.as_str(), by_group[0].count), ("s1", 2));

    let id = db
        .items()
        .create(&task(), &titled("A").set("status", "done"))
        .unwrap();
    db.items()
        .create(&task(), &titled("B").set("status", "done"))
        .unwrap();
    let page = events.list(&EventQuery::new().limit(1)).unwrap();
    assert_eq!(page.entries[0].0, id);
    let rest = EventQuery::new().after(page.next.unwrap());
    for part in [EventQuery::new().limit(1), rest] {
        assert!(matches!(
            events.count(&part, second),
            Err(Error::InvalidArgument(_))
        ));
    }
}

#[test]
fn a_width_is_a_whole_number_of_milliseconds_from_one() {
    let narrowest = Width::from_millis(std::num::NonZeroU64::MIN);
    assert_eq!(
        Width::try_from(Duration::from_millis(1)).unwrap(),
        narrowest
    );
    for refused in [Duration::ZERO, Duration::from_micros(10), Duration::MAX] {
        assert!(matches!(
            Width::try_from(refused),
            Err(Error::InvalidArgument(_))
        ));
    }
}
