//! What a store makes of the storage's lists, counts and searches: pages, and where the next one starts (ADR-009).

use std::num::{NonZeroU32, NonZeroU64};

use super::*;
use crate::page::{EventPlace, IndexValue, SortPlace};
use crate::{EventQuery, EventRule, Order};

fn store_with(script: impl FnOnce(&mut crate::store::fake_storage::ScriptedAnswers)) -> Store {
    let storage = FakeStorage::default();
    storage.script(script);
    storage.open(schema()).unwrap()
}

fn ids() -> [ItemId; 3] {
    [(); 3].map(|()| ItemId::generate())
}

#[test]
fn a_page_of_a_list_ends_with_where_the_next_starts_and_the_last_with_nothing() {
    let [a, b, c] = ids();
    let at = |id, time| (id, SortPlace::Time(Some(time)));
    let store = store_with(|answers| {
        answers
            .lists
            .extend([vec![at(a, 1), at(b, 2), at(c, 3)], vec![at(c, 3)]]);
    });
    let query = Query::all().order(Order::Creation).limit(2);
    let first = store.list(&query).unwrap();
    assert_eq!(first.entries, [a, b]);
    let after_b = Position::new(Order::Creation, Some(2), b);
    assert_eq!(first.next.as_ref(), Some(&after_b));
    let last = store.list(&query.after(after_b)).unwrap();
    assert_eq!((last.entries, last.next), (vec![c], None));
}

#[test]
fn a_count_is_of_what_the_query_matches() {
    let [a, b, _] = ids();
    let at = |id| (id, SortPlace::Time(None));
    let store = store_with(|answers| answers.lists.push_back(vec![at(a), at(b)]));
    let done = Query::kind("task").eq("status", "done");
    assert_eq!(store.count(&done).unwrap(), 2);
}

#[test]
fn a_page_of_a_count_by_value_goes_on_after_its_last_value() {
    let text = |value: &str| IndexValue::Text(value.to_owned());
    let store = store_with(|answers| {
        answers.value_counts.extend([
            vec![
                (IndexValue::Nothing, 3),
                (text("done"), 2),
                (text("todo"), 1),
            ],
            vec![(text("todo"), 1)],
        ]);
    });
    let query = CountQuery::new(Query::kind("task"), "status").limit(2);
    let counted = |page: &Page<ValueCount>| -> Vec<(Option<Scalar>, u64)> {
        let counts = page.entries.iter();
        counts
            .map(|count| (count.value.clone(), count.count))
            .collect()
    };
    let first = store.count_by(&query).unwrap();
    assert_eq!(counted(&first), [(None, 3), (Some("done".into()), 2)]);
    let after_done = Position::of_value("status", text("done"));
    assert_eq!(first.next.as_ref(), Some(&after_done));
    let last = store.count_by(&query.after(after_done)).unwrap();
    assert_eq!(counted(&last), [(Some("todo".into()), 1)]);
    assert_eq!(last.next, None);
}

#[test]
fn a_page_of_a_search_goes_on_after_as_many_matches_as_were_read() {
    let [a, b, c] = ids();
    let store = store_with(|answers| {
        answers.searches.extend([vec![a, b, c], vec![a, b, c]]);
    });
    let query = SearchQuery::new("loro").limit(2);
    let first = store.matches(&query).unwrap();
    assert_eq!(first.entries, [a, b]);
    let after_two = Position::of_match(&query, NonZeroU32::new(2).unwrap());
    assert_eq!(first.next.as_ref(), Some(&after_two));
    let last = store.matches(&query.after(after_two.clone())).unwrap();
    assert_eq!((last.entries, last.next), (vec![c], None));

    let other_text = store.matches(&SearchQuery::new("git").after(after_two));
    assert!(
        matches!(other_text, Err(Error::InvalidArgument(_))),
        "{other_text:?}"
    );
}

#[test]
fn a_page_of_events_goes_on_after_its_last_event_among_those_of_its_time() {
    let finished = EventRule::new("true", "5");
    let kind = KindSchema::new()
        .event("first", finished.clone())
        .event("second", finished);
    let mut store = memory(Schema::new().kind("task", kind));
    let id = store.put(Change::create("task")).unwrap();
    let page = |limit| store.list_events(&EventQuery::new().limit(limit)).unwrap();
    let place = |nth| EventPlace {
        time: 5,
        item: id,
        nth: NonZeroU32::new(nth).unwrap(),
    };
    let first = page(1);
    assert_eq!(first.entries.len(), 1);
    assert_eq!(first.next, Some(Position::of_event(false, place(1))));
    assert_eq!((page(2).entries.len(), page(2).next), (2, None));
}

#[test]
fn events_are_counted_as_the_storage_counts_them_also_at_the_widest_width() {
    let counts = vec![("S1".to_owned(), 0, 3), ("S2".to_owned(), 10, 1)];
    let store = store_with(|answers| {
        answers
            .event_counts
            .extend([counts.clone(), counts.clone(), counts.clone()]);
    });
    let query = EventQuery::new();
    let ten = NonZeroU64::new(10).unwrap();
    assert_eq!(store.event_counts(&query, ten).unwrap(), [(0, 3), (10, 1)]);
    for width in [ten, NonZeroU64::MAX] {
        assert_eq!(store.event_counts_by_group(&query, width).unwrap(), counts);
    }
}

#[test]
fn a_page_of_nothing_is_refused_in_every_list() {
    let store = store_with(|_| {});
    let by_status = CountQuery::new(Query::kind("task"), "status");
    let refused = [
        store.list(&Query::all().limit(0)).map(drop),
        store.count_by(&by_status.limit(0)).map(drop),
        store.matches(&SearchQuery::new("loro").limit(0)).map(drop),
        store.list_events(&EventQuery::new().limit(0)).map(drop),
    ];
    for refused in refused {
        assert!(
            matches!(refused, Err(Error::InvalidArgument(_))),
            "{refused:?}"
        );
    }
}
