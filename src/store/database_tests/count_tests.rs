//! How many of a query's items have each value of a field (ADR-011), against a count of the listed items made here.

use super::order_tests::{compared, declared, store_of, value};
use super::*;
use crate::{Condition, Order, Scalar};

type Counts = Vec<(Option<Scalar>, u64)>;

/// What the items have in the field: each different element of a list, one value, or nothing; no value for a map, or a
/// list of nothing to count by.
fn values(store: &Store, id: ItemId, field: &str) -> Vec<Option<Scalar>> {
    let entries = match store.get(id).unwrap().unwrap().field(field) {
        Some(Value::List(entries)) => entries.clone(),
        _ => match value(store, id, field) {
            Some(Scalar::List(entries)) => entries,
            Some(Scalar::Map(_)) => return Vec::new(),
            // As SQLite has a boolean
            Some(Scalar::Bool(b)) => return vec![Some(Scalar::Int(i64::from(b)))],
            value => return vec![value],
        },
    };
    if entries.is_empty() {
        return vec![None];
    }
    let mut elements: Vec<Option<Scalar>> = Vec::new();
    for entry in entries {
        let countable = !matches!(entry, Scalar::Null | Scalar::List(_) | Scalar::Map(_));
        if countable && !elements.contains(&Some(entry.clone())) {
            elements.push(Some(entry));
        }
    }
    elements
}

fn counted(store: &Store, items: &Query, field: &str) -> Counts {
    let mut counts: Counts = Vec::new();
    for id in store.query(items).unwrap() {
        for value in values(store, id, field) {
            let same = |counted: &Option<Scalar>| match (counted, &value) {
                (Some(a), Some(b)) => compared(a, b).is_eq(),
                (a, b) => a.is_none() && b.is_none(),
            };
            match counts.iter_mut().find(|(counted, _)| same(counted)) {
                Some((_, count)) => *count += 1,
                None => counts.push((value, 1)),
            }
        }
    }
    counts.sort_by(|(a, _), (b, _)| match (a, b) {
        (Some(a), Some(b)) => compared(a, b),
        (a, b) => a.is_none().cmp(&b.is_none()),
    });
    counts
}

fn entries(page: Page<ValueCount>) -> Counts {
    page.into_iter().map(|c| (c.value, c.count)).collect()
}

/// The ordering tests' tasks, and some with several labels, in and out of a scalar's list, and with maps
fn store() -> Store {
    let (mut store, _) = store_of(declared());
    let map = Scalar::Map(BTreeMap::from([("P1".to_owned(), "P1".into())]));
    for (labels, rank) in [
        (
            &["ui", "bug", "ui"][..],
            Scalar::List(vec![2.into(), "P1".into(), 2.into()]),
        ),
        (&["bug"], map.clone()),
        (&[], Scalar::List(vec![map, Scalar::Null])),
        (&["zz"], Scalar::List(Vec::new())),
    ] {
        let change = Change::create("task")
            .set("status", "todo")
            .set("rank", rank);
        let change = labels
            .iter()
            .fold(change, |c, label| c.push("labels", *label));
        store.put(change).unwrap();
    }
    store
}

#[test]
fn every_fields_counts_are_those_of_the_listed_items_whole_and_a_page_at_a_time() {
    let store = store();
    let task = || Query::kind("task");
    let queries = [
        task(),
        task().with_deleted(),
        task().eq("status", "todo"),
        task().eq("labels", "ui"),
        task().empty("labels"),
        task().is_in("rank", [Scalar::Null, "P1".into()]),
        task().any_of([Condition::eq("rank", "P1"), Condition::empty("rank")]),
        task().any_of([
            Condition::eq("labels", "ui"),
            Condition::empty("labels"),
            Condition::eq("status", "todo"),
        ]),
        task().any_of([]),
        task().eq("status", "todo").eq("ready", true),
        task().created_between(0, i64::MAX),
        task().created_by("nobody"),
        task().eq("status", "nothing"),
        task().eq("nope", 1),
        // The order makes no difference
        task().order(Order::LastUpdateNewestFirst),
    ];
    for items in queries {
        for field in ["status", "rank", "number", "labels", "votes", "ready"] {
            let want = counted(&store, &items, field);
            let query = CountQuery::new(items.clone(), field);
            assert_eq!(entries(store.count_by(&query).unwrap()), want, "{query:?}");
            for size in [1, 2] {
                let mut read = Counts::new();
                let mut page = store.count_by(&query.clone().limit(size)).unwrap();
                loop {
                    let next = page.next.clone();
                    read.extend(entries(page));
                    let Some(next) = next else { break };
                    let next: Position = next.to_string().parse().unwrap();
                    page = store
                        .count_by(&query.clone().limit(size).after(next))
                        .unwrap();
                }
                assert_eq!(read, want, "{size} of {query:?}");
            }
        }
    }
}

#[test]
fn a_filter_with_many_matches_counts_the_same_labels() {
    let store = Store::in_memory(declared()).unwrap();
    // Rows alone: 2,100 tasks, two of three to do, each with one label of three; and a rank for half of them
    store
        .conn()
        .execute_batch(
            "CREATE TEMP TABLE n AS WITH RECURSIVE s (n) AS (SELECT 0 UNION ALL SELECT n + 1 FROM s WHERE n < 2099)
                 SELECT n, printf('01a2a762-0000-7000-8000-%012x', n) AS id FROM s;
             INSERT INTO items SELECT id, 'task', x'', x'' FROM n;
             INSERT INTO fields_0 (item, deleted, c0, c2, c4)
                 SELECT id, 0, x'', CASE WHEN n % 2 = 0 THEN 1 END, iif(n % 3 < 2, 'todo', 'done') FROM n;
             INSERT INTO element_index SELECT 0, 0, 0, char(97 + n % 7 % 3), id FROM n;",
        )
        .unwrap();
    let todo = Query::kind("task").eq("status", "todo");
    let labels = store
        .count_by(&CountQuery::new(todo.clone(), "labels"))
        .unwrap();
    let want = ["a", "b", "c"]
        .into_iter()
        .zip([0, 1, 2])
        .map(|(label, m)| {
            let count = (0..2_100_u64)
                .filter(|n| n % 3 < 2 && n % 7 % 3 == m)
                .count();
            (Some(Scalar::from(label)), count as u64)
        });
    assert_eq!(entries(labels), want.collect::<Counts>());
    let ranks = store.count_by(&CountQuery::new(todo, "rank")).unwrap();
    assert_eq!(entries(ranks), [(Some(Scalar::Int(1)), 700), (None, 700)]);
}

#[test]
fn a_count_there_cant_be_is_refused() {
    let store = store();
    let task = || Query::kind("task");
    let by = |items: Query, field: &str| CountQuery::new(items, field);
    let next = |field: &str| {
        store
            .count_by(&by(task(), field).limit(1))
            .unwrap()
            .next
            .unwrap()
    };
    let id = store.list(&task().limit(1)).unwrap().next.unwrap();
    let cases = [
        (
            by(task(), "title"),
            "no count by title: it isn't an indexed or derived field of task",
        ),
        (by(Query::kind("review"), "rank"), "field of review"),
        (by(Query::all(), "rank"), "names none"),
        (by(task().limit(2), "rank"), "the CountQuery's own"),
        (by(task().after(id.clone()), "rank"), "the CountQuery's own"),
        (by(task(), "rank").limit(0), "limit is at least 1"),
        (
            by(task(), "rank").after(next("status")),
            "the values of status",
        ),
        (by(task(), "rank").after(id), "items in the order id"),
    ];
    for (query, why) in cases {
        let refused = store.count_by(&query);
        assert!(
            matches!(&refused, Err(Error::InvalidArgument(reason)) if reason.contains(why)),
            "{query:?}: {refused:?}"
        );
    }
    // Nothing is after the items with no value: a position no page gives, and text can
    let last: Position = "value.rank.-".parse().unwrap();
    let page = store.count_by(&by(task(), "rank").after(last)).unwrap();
    assert_eq!((page.entries, page.next), (Vec::new(), None));
}
