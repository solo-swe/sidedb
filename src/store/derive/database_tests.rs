//! What the rules derive, queried in SQLite's index.

use std::collections::BTreeMap;
use std::num::NonZeroU64;

use crate::schema::Schema;
use crate::store::Store;
use crate::{
    Aggregate, Change, DerivedData, Error, Event, EventQuery, EventRule, FieldType, ItemId,
    KindSchema, Query, Scalar,
};

fn store(kind: KindSchema) -> Store {
    Store::in_memory(Schema::new().kind("task", kind)).unwrap()
}

fn task(store: &mut Store) -> ItemId {
    store
        .put(Change::create("task").set("status", "todo"))
        .unwrap()
}

#[test]
fn a_derived_field_is_queried_like_an_indexed_one() {
    let mut store = store(
        KindSchema::new()
            .field("tags", FieldType::List)
            .derived("tag_count", "size(item.fields.tags)")
            .derived("tagged", "has(item.fields.tags)"),
    );
    let tagged = store
        .put(Change::create("task").push("tags", "a").push("tags", "b"))
        .unwrap();
    let untagged = store.put(Change::create("task")).unwrap();
    let query =
        |field: &str, value: Scalar| store.query(&Query::kind("task").eq(field, value)).unwrap();
    assert_eq!(query("tag_count", 2.into()), [tagged]);
    assert_eq!(query("tag_count", 1.into()), []);
    assert_eq!(query("tagged", true.into()), [tagged]);
    assert_eq!(query("tagged", false.into()), [untagged]);
}

#[test]
fn a_field_of_the_kind_wins_over_a_derived_one_of_its_name() {
    let mut store = store(
        KindSchema::new()
            .field("ready", FieldType::Scalar)
            .index("ready")
            .derived("ready", "'derived'"),
    );
    let id = store
        .put(Change::create("task").set("ready", "written"))
        .unwrap();
    assert!(!store.derived(id).unwrap().contains_key("ready"));
    assert_eq!(
        store
            .query(&Query::kind("task").eq("ready", "written"))
            .unwrap(),
        [id]
    );
}

#[test]
fn aggregates_are_queried_like_derived_fields() {
    let open = Aggregate::count("task", "in").when("item.fields.status != 'done'");
    let schema = Schema::new()
        .kind(
            "task",
            KindSchema::new()
                .field("status", FieldType::Scalar)
                .link("in", ["sprint"]),
        )
        .kind("sprint", KindSchema::new().aggregate("open", open));
    let mut store = Store::in_memory(schema).unwrap();
    let [finished, busy, empty] = [(); 3].map(|()| store.put(Change::create("sprint")).unwrap());
    for (sprint, status) in [(finished, "done"), (busy, "todo")] {
        store
            .put(
                Change::create("task")
                    .set("status", status)
                    .link("in", sprint),
            )
            .unwrap();
    }
    let mut found = store.query(&Query::kind("sprint").eq("open", 0)).unwrap();
    found.sort();
    let mut expected = vec![finished, empty];
    expected.sort();
    assert_eq!(found, expected);
    assert_eq!(
        store.query(&Query::kind("sprint").eq("open", 1)).unwrap(),
        [busy]
    );
}

#[test]
fn the_readmes_derived_data_example_derives_what_it_says() {
    // As README.md's "Derived data" has it, on a store in memory
    let mut store = store(
        KindSchema::new()
            .field("title", FieldType::Scalar)
            .field("done", FieldType::Scalar)
            .field("completed_at", FieldType::Scalar)
            .link("subtask_of", ["task"])
            .derived(
                "open_subtasks",
                "size(neighbors.filter(n, n.edge.rel == 'subtask_of' && n.edge.to == item.id \
                 && !n.item.deleted && !(has(n.item.fields.done) && n.item.fields.done)))",
            )
            .event(
                "completed",
                EventRule::new(
                    "has(item.fields.done) && item.fields.done",
                    "item.fields.completed_at",
                )
                .subject("item.fields.title"),
            ),
    );
    let parent = store
        .put(Change::create("task").set("title", "Move house"))
        .unwrap();
    let [van, _] = ["Rent a van", "Pack"].map(|title| {
        let subtask = Change::create("task").set("title", title);
        store.put(subtask.link("subtask_of", parent)).unwrap()
    });
    store
        .put(
            Change::update(van)
                .set("done", true)
                .set("completed_at", 1_797_465_600_i64),
        )
        .unwrap();

    let open = store.derived(parent).unwrap();
    assert_eq!(
        open,
        BTreeMap::from([("open_subtasks".to_owned(), Scalar::Int(1))])
    );
    let finished = store
        .query(&Query::kind("task").eq("open_subtasks", 0))
        .unwrap();
    assert_eq!(finished.len(), 2, "the two subtasks have none");
    assert!(!finished.contains(&parent));
    let timeline = store.events(&EventQuery::new().kind("completed")).unwrap();
    assert_eq!(timeline.len(), 1);
    assert_eq!(timeline[0].0, van);
    assert_eq!(
        (timeline[0].1.time, timeline[0].1.subject.as_str()),
        (1_797_465_600, "Rent a van")
    );
}

/// A store whose schema derives nothing, so the events [`transitions`] writes stay as they are
fn events_store() -> Store {
    store(KindSchema::new().field("status", FieldType::Scalar))
}

/// Writes the item's events into the index, in place of those it had, as deriving it would: one per entry,
/// `"<time> <kind> <actor> [<group>]"`. Many events an item, more than a rule gives.
fn transitions(store: &mut Store, id: ItemId, entries: &[&str]) {
    let events = entries
        .iter()
        .map(|entry| {
            let mut parts = entry.split(' ');
            let (Some(time), Some(kind), Some(actor)) = (parts.next(), parts.next(), parts.next())
            else {
                panic!("{entry}")
            };
            let event = Event::new(time.parse().unwrap(), kind)
                .actor(actor)
                .subject("status");
            match parts.next() {
                Some(group) => event.group(group),
                None => event,
            }
        })
        .collect();
    let derived = DerivedData {
        fields: BTreeMap::new(),
        events,
    };
    let tx = store.storage.begin().unwrap();
    tx.write_derived(id, None, &derived).unwrap();
    tx.commit().unwrap();
}

#[test]
fn events_are_queried() {
    let mut store = events_store();
    let (a, b) = (task(&mut store), task(&mut store));
    transitions(
        &mut store,
        a,
        &["1000 todo ann", "5000 started ann", "9000 done bob"],
    );
    transitions(&mut store, b, &["2000 todo bob", "6000 started bob"]);

    let all = store.events(&EventQuery::new()).unwrap();
    let order: Vec<(ItemId, i64)> = all.iter().map(|(item, e)| (*item, e.time)).collect();
    assert_eq!(
        order,
        [(a, 1000), (b, 2000), (a, 5000), (b, 6000), (a, 9000)]
    );
    assert_eq!(
        all[4].1,
        Event::new(9000, "done").actor("bob").subject("status")
    );

    let cases: [(EventQuery, usize); 8] = [
        (EventQuery::new().from(5000), 3),
        (EventQuery::new().until(5000), 2),
        (EventQuery::new().from(2000).until(6000), 2),
        (EventQuery::new().kind("started"), 2),
        (EventQuery::new().kind("started").kind("done"), 3),
        (EventQuery::new().item(b), 2),
        (EventQuery::new().actor("bob"), 3),
        (EventQuery::new().actor("bob").kind("todo").from(0), 1),
    ];
    for (query, count) in cases {
        assert_eq!(store.events(&query).unwrap().len(), count, "{query:?}");
    }
    assert_eq!(store.events(&EventQuery::new().kind("none")).unwrap(), []);
    // None of them has a group
    assert!(all.iter().all(|(_, event)| event.group.is_none()));
    assert_eq!(store.events(&EventQuery::new().group("")).unwrap(), []);
}

#[test]
fn events_of_a_group_are_queried_alone_and_with_every_other_condition() {
    let mut store = events_store();
    let (a, b) = (task(&mut store), task(&mut store));
    transitions(
        &mut store,
        a,
        &[
            "1000 todo ann S1",
            "5000 started ann S1",
            "9000 done bob S2",
            "9500 note bob",
        ],
    );
    transitions(&mut store, b, &["2000 todo bob S1", "6000 started bob S2"]);
    let all = store.events(&EventQuery::new()).unwrap();
    assert_eq!(
        all[0].1,
        Event::new(1000, "todo")
            .actor("ann")
            .subject("status")
            .group("S1")
    );
    assert_eq!(all[5].1.group, None);

    let at = |query: EventQuery| -> Vec<(ItemId, i64)> {
        store
            .events(&query)
            .unwrap()
            .into_iter()
            .map(|(item, event)| (item, event.time))
            .collect()
    };
    let s1 = || EventQuery::new().group("S1");
    let cases: [(EventQuery, Vec<(ItemId, i64)>); 9] = [
        (s1(), vec![(a, 1000), (b, 2000), (a, 5000)]),
        (EventQuery::new().group("S2"), vec![(b, 6000), (a, 9000)]),
        // With each other condition
        (s1().kind("started"), vec![(a, 5000)]),
        (s1().item(b), vec![(b, 2000)]),
        (s1().actor("ann"), vec![(a, 1000), (a, 5000)]),
        (s1().from(2000), vec![(b, 2000), (a, 5000)]),
        (s1().until(2000), vec![(a, 1000)]),
        // None matches: another group, a group's name in another case, and a condition the group's events miss
        (EventQuery::new().group("S3"), vec![]),
        (EventQuery::new().group("s1"), vec![]),
    ];
    for (query, want) in cases {
        assert_eq!(at(query.clone()), want, "{query:?}");
    }
    assert_eq!(at(s1().kind("done")), []);
}

/// Every page of `query`, `size` events each, from its start.
fn event_pages(store: &Store, query: &EventQuery, size: u32) -> Vec<Vec<(ItemId, Event)>> {
    let query = query.clone().limit(size);
    let mut page = store.list_events(&query).unwrap();
    let mut pages = Vec::new();
    loop {
        pages.push(page.entries);
        let Some(next) = page.next else {
            return pages;
        };
        page = store.list_events(&query.clone().after(next)).unwrap();
    }
}

/// Three items' events: several of one item at one time, several items' at one time, and times at both ends.
const MANY: [&[&str]; 3] = [
    &[
        "1000 todo ann S1",
        "1000 started ann S1",
        "1000 done bob S1",
        "5000 todo ann",
        "5000 done ann S2",
    ],
    &["-7 todo bob", "1000 started bob S1", "1000 done bob S2"],
    &[
        "-9223372036854775808 todo ann",
        "5000 done bob S1",
        "9223372036854775807 done ann",
    ],
];

fn store_of_many_events() -> (Store, [ItemId; 3]) {
    let mut store = events_store();
    let ids = MANY.map(|entries| {
        let id = task(&mut store);
        transitions(&mut store, id, entries);
        id
    });
    (store, ids)
}

#[test]
fn the_pages_of_events_are_the_list_both_ways_at_every_size() {
    let (store, [a, ..]) = store_of_many_events();
    let queries = [
        EventQuery::new(),
        EventQuery::new().kind("done"),
        EventQuery::new().kind("todo").kind("started"),
        EventQuery::new().item(a),
        EventQuery::new().actor("bob"),
        EventQuery::new().group("S1"),
        EventQuery::new().from(1000),
        EventQuery::new().until(5000),
        EventQuery::new().from(-7).until(5001).kind("done"),
        EventQuery::new().kind("none"),
    ];
    for query in queries {
        let oldest_first = store.events(&query).unwrap();
        let mut newest_first = oldest_first.clone();
        newest_first.reverse();
        for (query, listed) in [
            (query.clone(), oldest_first),
            (query.newest_first(), newest_first),
        ] {
            assert_eq!(store.events(&query).unwrap(), listed, "{query:?}");
            for size in 1..=u32::try_from(listed.len()).unwrap() + 1 {
                let pages = event_pages(&store, &query, size);
                assert_eq!(pages.concat(), listed, "{size} of {query:?}");
                let (last, full) = pages.split_last().unwrap();
                assert!(full.iter().all(|page| page.len() == size as usize));
                assert_eq!(last.is_empty(), listed.is_empty());
            }
            // Without a limit, the whole list
            assert_eq!(store.list_events(&query).unwrap().next, None);
        }
    }
}

#[test]
fn an_events_position_goes_on_from_the_same_event_with_other_filters() {
    let (store, _) = store_of_many_events();
    let turned = |query: EventQuery, newest_first: bool| {
        if newest_first {
            query.newest_first()
        } else {
            query
        }
    };
    for newest_first in [false, true] {
        let all = store
            .events(&turned(EventQuery::new(), newest_first))
            .unwrap();
        // Each `done` event in turn is where a page of that kind ends: others of its item at its time aren't counted
        // by that page, and still are read or not as they come before or after it
        let done = turned(EventQuery::new().kind("done"), newest_first);
        for read in 1..store.events(&done).unwrap().len() {
            let page = store
                .list_events(&done.clone().limit(u32::try_from(read).unwrap()))
                .unwrap();
            let last = page.entries.last().unwrap();
            let at = all.iter().position(|entry| entry == last).unwrap();
            for window in [
                EventQuery::new(),
                EventQuery::new().from(1000),
                EventQuery::new().from(5000),
                EventQuery::new().until(5000),
                EventQuery::new().until(1000),
                EventQuery::new().from(1000).until(1001),
            ] {
                let query = turned(window, newest_first);
                let inside = store.events(&query).unwrap();
                let want: Vec<_> = all[at + 1..]
                    .iter()
                    .filter(|entry| inside.contains(entry))
                    .cloned()
                    .collect();
                let rest = query.after(page.next.clone().unwrap());
                assert_eq!(store.events(&rest).unwrap(), want, "{rest:?}");
            }
        }
    }
}

#[test]
fn an_item_derived_again_between_two_pages_of_events_moves_no_position() {
    for newest_first in [false, true] {
        let (mut store, [a, ..]) = store_of_many_events();
        let query = if newest_first {
            EventQuery::new().item(a).newest_first()
        } else {
            EventQuery::new().item(a)
        };
        let listed = store.events(&query).unwrap();
        for read in 1..listed.len() {
            let page = store
                .list_events(&query.clone().limit(u32::try_from(read).unwrap()))
                .unwrap();
            // The same events, in new rows
            transitions(&mut store, a, MANY[0]);
            let rest = query.clone().after(page.next.unwrap());
            assert_eq!(store.events(&rest).unwrap(), listed[read..]);
        }
    }
    // Fewer events at the position's time than were read there: the list goes on after them all
    let (mut store, [a, ..]) = store_of_many_events();
    let query = EventQuery::new().item(a).limit(2);
    let next = store.list_events(&query).unwrap().next.unwrap();
    transitions(&mut store, a, &["1000 todo ann", "5000 done ann"]);
    let page = store.list_events(&query.after(next)).unwrap();
    let times: Vec<i64> = page.entries.iter().map(|(_, event)| event.time).collect();
    assert_eq!((times, page.next), (vec![5000], None));
}

#[test]
fn a_position_of_another_list_and_a_page_of_no_events_are_refused() {
    let (store, _) = store_of_many_events();
    let next = |query: EventQuery| store.list_events(&query.limit(1)).unwrap().next.unwrap();
    let oldest_first = next(EventQuery::new());
    let of_items = store.list(&Query::all().limit(1)).unwrap().next.unwrap();
    let refused = [
        store.list_events(&EventQuery::new().limit(0)).map(drop),
        store
            .events(&EventQuery::new().newest_first().after(oldest_first.clone()))
            .map(drop),
        store
            .list_events(&EventQuery::new().after(next(EventQuery::new().newest_first())))
            .map(drop),
        store
            .list_events(&EventQuery::new().after(of_items))
            .map(drop),
        store.list(&Query::all().after(oldest_first)).map(drop),
    ];
    for refused in refused {
        assert!(
            matches!(refused, Err(Error::InvalidArgument(_))),
            "{refused:?}"
        );
    }
}

#[test]
fn events_are_counted_in_buckets() {
    let mut store = events_store();
    let id = task(&mut store);
    transitions(
        &mut store,
        id,
        &[
            "-1 a x", "0 a x", "999 a x", "1000 a x", "3500 a x", "3999 b x",
        ],
    );
    let width = NonZeroU64::new(1000).unwrap();
    assert_eq!(
        store.event_counts(&EventQuery::new(), width).unwrap(),
        [(-1000, 1), (0, 2), (1000, 1), (3000, 2)]
    );
    assert_eq!(
        store
            .event_counts(&EventQuery::new().kind("a").from(0), width)
            .unwrap(),
        [(0, 2), (1000, 1), (3000, 1)]
    );
    assert_eq!(
        store
            .event_counts(&EventQuery::new().kind("none"), width)
            .unwrap(),
        []
    );
    // No group: none counted by group
    assert_eq!(
        store
            .event_counts_by_group(&EventQuery::new(), width)
            .unwrap(),
        []
    );
}

#[test]
fn a_bucket_is_counted_at_each_end_of_time_and_at_the_widest_width() {
    let mut store = events_store();
    let id = task(&mut store);
    let (min, max) = (i64::MIN, i64::MAX);
    let times = [min, min + 1, -1, 0, max];
    let entries: Vec<String> = times.iter().map(|t| format!("{t} a x S")).collect();
    let entries: Vec<&str> = entries.iter().map(String::as_str).collect();
    transitions(&mut store, id, &entries);
    let counts = |width: u64| {
        let width = NonZeroU64::new(width).unwrap();
        let counts = store.event_counts(&EventQuery::new(), width).unwrap();
        // By group, the same buckets
        let by_group: Vec<(i64, u64)> = store
            .event_counts_by_group(&EventQuery::new(), width)
            .unwrap()
            .into_iter()
            .map(|(group, bucket, count)| {
                assert_eq!(group, "S");
                (bucket, count)
            })
            .collect();
        assert_eq!(by_group, counts, "{width}");
        counts
    };
    // A bucket that would start before the earliest time starts there: min + 1 is one too
    assert_eq!(
        counts(1000),
        [(min, 2), (-1000, 1), (0, 1), (max - max % 1000, 1)]
    );
    // As wide as a time can be, i64::MAX (a wider u64 counts as it): min would start below the range; -1 and min + 1
    // start at -max, min + 1
    for width in [u64::MAX, max.unsigned_abs()] {
        assert_eq!(
            counts(width),
            [(min, 1), (min + 1, 2), (0, 1), (max, 1)],
            "{width}"
        );
    }
    // 2^62, just past half the range: min is a multiple, and min + 1 is in its bucket
    let half = 1_i64 << 62;
    assert_eq!(
        counts(half.unsigned_abs()),
        [(min, 2), (-half, 1), (0, 1), (half, 1)]
    );
    // One, the narrowest: a bucket per time
    assert_eq!(counts(1), times.iter().map(|t| (*t, 1)).collect::<Vec<_>>());
}

#[test]
fn events_are_counted_by_group_in_buckets() {
    let mut store = events_store();
    let (a, b) = (task(&mut store), task(&mut store));
    transitions(
        &mut store,
        a,
        &[
            "-1 a x S2",
            "0 a x S2",
            "999 b x S2",
            "1000 a x S1",
            "1500 a y",
            "3500 a x S10",
        ],
    );
    transitions(&mut store, b, &["1200 a y S1", "1999 b y S1"]);
    let width = NonZeroU64::new(1000).unwrap();
    let counts = |query: EventQuery| store.event_counts_by_group(&query, width).unwrap();
    let rows = |rows: &[(&str, i64, u64)]| -> Vec<(String, i64, u64)> {
        rows.iter()
            .map(|(group, bucket, count)| ((*group).to_owned(), *bucket, *count))
            .collect()
    };
    // Every group, in its name's order, its buckets in time order; the event without a group isn't counted
    assert_eq!(
        counts(EventQuery::new()),
        rows(&[
            ("S1", 1000, 3),
            ("S10", 3000, 1),
            ("S2", -1000, 1),
            ("S2", 0, 2)
        ])
    );
    // Narrowed by the query's conditions, the group's own too
    assert_eq!(
        counts(EventQuery::new().kind("a")),
        rows(&[
            ("S1", 1000, 2),
            ("S10", 3000, 1),
            ("S2", -1000, 1),
            ("S2", 0, 1)
        ])
    );
    assert_eq!(
        counts(EventQuery::new().actor("y").from(0)),
        rows(&[("S1", 1000, 2)])
    );
    assert_eq!(
        counts(EventQuery::new().group("S2").item(a)),
        rows(&[("S2", -1000, 1), ("S2", 0, 2)])
    );
    assert_eq!(counts(EventQuery::new().group("S3")), rows(&[]));
    // One group, one bucket
    assert_eq!(
        counts(EventQuery::new().group("S10")),
        rows(&[("S10", 3000, 1)])
    );
    // One bucket as wide as can be: every group's events in the bucket at 0 or below it
    assert_eq!(
        store
            .event_counts_by_group(&EventQuery::new().group("S1"), NonZeroU64::MAX)
            .unwrap(),
        rows(&[("S1", 0, 3)])
    );
}
