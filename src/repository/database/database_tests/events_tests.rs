use super::super::fixture_tests::{schema, task, titled};
use crate::{Error, EventQuery, InMemoryRepository, Repository, Width};

#[test]
fn events_are_listed_and_counted_in_buckets_whole_or_by_group() {
    let repo = InMemoryRepository::new();
    let db = repo.create_with("tasks").schema(&schema()).build().unwrap();
    for (title, sprint) in [("A", Some("s1")), ("B", Some("s1")), ("C", None)] {
        let change = titled(title).set("status", "done");
        let change = match sprint {
            Some(sprint) => change.set("sprint", sprint),
            None => change,
        };
        db.items().create(&task(), &change).unwrap();
    }
    let events = db.events();
    let all = events.list(&EventQuery::new()).unwrap();
    assert_eq!((all.entries.len(), all.next), (3, None));

    let second = Width::try_from(std::time::Duration::from_secs(1)).unwrap();
    assert_eq!(second.as_millis().get(), 1000);
    let whole = events.count(&EventQuery::new(), second).unwrap();
    assert_eq!(whole.len(), 1);
    assert_eq!(
        (whole[0].bucket, whole[0].group.as_str(), whole[0].count),
        (1000, "", 3)
    );

    let by_group = events.count(&EventQuery::new().by_group(), second).unwrap();
    assert_eq!(by_group.len(), 1);
    assert_eq!((by_group[0].group.as_str(), by_group[0].count), ("s1", 2));

    // Some, then the rest; a count is of the whole list, never of a part
    let few = EventQuery::new().limit(2);
    let page = events.list(&few).unwrap();
    let rest = EventQuery::new().after(page.next.unwrap());
    let last = events.list(&rest).unwrap();
    assert_eq!((page.entries.len(), last.entries.len()), (2, 1));
    assert_eq!(last.next, None);
    for part in [few, rest] {
        assert!(matches!(
            events.count(&part, second),
            Err(Error::InvalidArgument(_))
        ));
    }

    // A width is a whole number of milliseconds from 1: none under one, none past u64's
    for duration in [
        std::time::Duration::ZERO,
        std::time::Duration::from_micros(10),
        std::time::Duration::MAX,
    ] {
        assert!(matches!(
            Width::try_from(duration),
            Err(Error::InvalidArgument(_))
        ));
    }
    let millisecond = Width::from_millis(std::num::NonZeroU64::MIN);
    assert_eq!(
        events.count(&EventQuery::new(), millisecond).unwrap().len(),
        1
    );
}
