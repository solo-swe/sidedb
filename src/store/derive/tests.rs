use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU64;
use std::sync::Arc;
use std::time::Duration;

use super::{ChangedItems, DeriveScope, ItemChange, targets};
use crate::clock::FakeClock;
use crate::query::Direction;
use crate::schema::Schema;
use crate::store::Store;
use crate::store::index;
use crate::store::memory_transport_tests::SharedTransport;
use crate::{
    Change, DerivedData, Error, Event, EventQuery, EventRule, FieldType, HistoryQuery, Item,
    ItemId, KindSchema, Lens, Query, Scalar, SchemaChange, Value,
};

/// How many revisions the item has.
fn revisions(store: &Store, id: ItemId) -> usize {
    let history = store.history(id, &HistoryQuery::new()).unwrap().unwrap();
    history.revisions.entries.len()
}

/// The tasks a task depends on that aren't done and aren't deleted.
const WAITING: &str = "neighbors.filter(n, n.edge.from == item.id && n.edge.rel == 'depends_on' \
    && !n.item.deleted && !(has(n.item.fields.status) && n.item.fields.status == 'done'))";

/// A test kind's rules: a task is ready when every task it depends on is done; it counts the tasks depending on it; a
/// task done is an event. A concurrent write to `status` settles on the status later in the alphabet, as a stand-in
/// for an application's rule.
fn kind() -> KindSchema {
    KindSchema::new()
        .field("status", FieldType::Scalar)
        .link("depends_on", ["task"])
        .derived("ready", format!("size({WAITING}) == 0"))
        .derived("waiting_on", format!("size({WAITING})"))
        .derived(
            "dependents",
            "size(neighbors.filter(n, n.edge.to == item.id && n.edge.rel == 'depends_on'))",
        )
        .event(
            "finished",
            EventRule::new(
                "has(item.fields.status) && item.fields.status == 'done'",
                "1",
            )
            .subject("'status'"),
        )
        .resolve(
            "status",
            "size(values) == 2 ? (values[0] > values[1] ? values[0] : values[1]) : null",
        )
}

fn schema() -> Schema {
    Schema::new().kind("task", kind())
}

fn status(item: &Item) -> Option<&str> {
    match item.field("status") {
        Some(Value::Scalar(Scalar::String(s))) => Some(s),
        _ => None,
    }
}

fn store() -> Store {
    Store::in_memory(schema()).unwrap()
}

fn task(store: &mut Store, status: &str) -> ItemId {
    store
        .put(Change::create("task").set("status", status))
        .unwrap()
}

fn derived(store: &Store, id: ItemId) -> BTreeMap<String, Scalar> {
    store.derived(id).unwrap()
}

fn ready(store: &Store, id: ItemId) -> Option<Scalar> {
    derived(store, id).remove("ready")
}

fn tempdir() -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("sidedb-derive-{}", ItemId::generate()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn an_item_is_derived_when_written() {
    let mut store = store();
    let id = task(&mut store, "todo");
    assert_eq!(
        derived(&store, id),
        BTreeMap::from([
            ("dependents".into(), Scalar::Int(0)),
            // A bool reads back as an integer: the index keeps what a query filters on
            ("ready".into(), Scalar::Int(1)),
            ("waiting_on".into(), Scalar::Int(0)),
        ])
    );
}

#[test]
fn a_change_cant_write_a_derived_field() {
    let mut store = store();
    let id = task(&mut store, "todo");
    let refused = store.put(Change::update(id).set("ready", false));
    assert!(
        matches!(refused, Err(Error::UnknownField { .. })),
        "{refused:?}"
    );
}

#[test]
fn a_field_of_the_kind_wins_over_a_derived_one_of_its_name() {
    let schema = Schema::new().kind(
        "task",
        kind().field("ready", FieldType::Scalar).index("ready"),
    );
    let mut store = Store::in_memory(schema).unwrap();
    let id = store
        .put(Change::create("task").set("ready", "written"))
        .unwrap();
    assert!(!derived(&store, id).contains_key("ready"));
    assert_eq!(
        store
            .query(&Query::kind("task").eq("ready", "written"))
            .unwrap(),
        [id]
    );
}

#[test]
fn a_dependency_done_makes_its_dependent_ready() {
    let mut store = store();
    let dependency = task(&mut store, "todo");
    let dependent = store
        .put(
            Change::create("task")
                .set("status", "todo")
                .link("depends_on", dependency),
        )
        .unwrap();
    assert_eq!(ready(&store, dependent), Some(Scalar::Int(0)));
    assert_eq!(derived(&store, dependency)["dependents"], Scalar::Int(1));

    // Only the dependency is written: its dependent, one link away, is derived again
    store
        .put(Change::update(dependency).set("status", "done"))
        .unwrap();
    assert_eq!(ready(&store, dependent), Some(Scalar::Int(1)));
}

#[test]
fn a_deleted_dependency_is_the_rules_to_judge() {
    let mut store = store();
    let dependency = task(&mut store, "todo");
    let dependent = store
        .put(Change::create("task").link("depends_on", dependency))
        .unwrap();
    store.put(Change::update(dependency).delete()).unwrap();
    assert_eq!(ready(&store, dependent), Some(Scalar::Int(1)));
}

#[test]
fn a_link_removed_derives_its_former_target_again() {
    let mut store = store();
    let dependency = task(&mut store, "todo");
    let dependent = store
        .put(Change::create("task").link("depends_on", dependency))
        .unwrap();
    let link = store
        .links_of(dependent, None, Direction::Outgoing)
        .unwrap()[0]
        .link;
    store.put(Change::update(dependent).unlink(link)).unwrap();
    assert_eq!(derived(&store, dependency)["dependents"], Scalar::Int(0));
    assert_eq!(ready(&store, dependent), Some(Scalar::Int(1)));
}

#[test]
fn a_dependency_not_here_yet_is_left_out() {
    let mut store = store();
    let elsewhere = ItemId::generate();
    let dependent = store
        .put(Change::create("task").link("depends_on", elsewhere))
        .unwrap();
    assert_eq!(ready(&store, dependent), Some(Scalar::Int(1)));
}

#[test]
fn a_derived_field_is_queried_like_an_indexed_one() {
    let mut store = store();
    let dependency = task(&mut store, "todo");
    let dependent = store
        .put(Change::create("task").link("depends_on", dependency))
        .unwrap();
    assert_eq!(
        store.query(&Query::kind("task").eq("ready", true)).unwrap(),
        [dependency]
    );
    assert_eq!(
        store
            .query(&Query::kind("task").eq("ready", false))
            .unwrap(),
        [dependent]
    );
    assert_eq!(
        store
            .query(&Query::kind("task").eq("waiting_on", 1))
            .unwrap(),
        [dependent]
    );
}

/// A store whose schema derives nothing, so the events [`transitions`] writes stay as they are
fn events_store() -> Store {
    Store::in_memory(
        Schema::new().kind("task", KindSchema::new().field("status", FieldType::Scalar)),
    )
    .unwrap()
}

/// Writes the item's events into the index, in place of those it had, as deriving it would: one per entry,
/// `"<time> <kind> <actor> [<group>]"`. The event queries' tests, many events an item, more than a rule gives.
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
    let tx = store.conn.transaction().unwrap();
    index::write_derived(&tx, id, None, &derived).unwrap();
    tx.commit().unwrap();
}

#[test]
fn events_are_queried() {
    let mut store = events_store();
    let (a, b) = (task(&mut store, "todo"), task(&mut store, "todo"));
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
    let (a, b) = (task(&mut store, "todo"), task(&mut store, "todo"));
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
        let id = task(&mut store, "todo");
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
fn an_items_events_are_replaced_when_it_is_derived_again() {
    let mut store = events_store();
    let (id, other) = (task(&mut store, "todo"), task(&mut store, "todo"));
    transitions(&mut store, other, &["500 todo bob"]);
    transitions(&mut store, id, &["1000 todo ann"]);
    transitions(&mut store, id, &["1000 todo ann", "2000 done ann"]);
    let kinds: Vec<(ItemId, String)> = store
        .events(&EventQuery::new())
        .unwrap()
        .into_iter()
        .map(|(item, e)| (item, e.kind))
        .collect();
    assert_eq!(
        kinds,
        [
            (other, "todo".to_owned()),
            (id, "todo".to_owned()),
            (id, "done".to_owned())
        ]
    );
}

#[test]
fn an_items_events_follow_its_rule_as_it_changes() {
    let mut store = store();
    let id = task(&mut store, "todo");
    assert_eq!(store.events(&EventQuery::new()).unwrap(), []);
    store.put(Change::update(id).set("status", "done")).unwrap();
    assert_eq!(
        store.events(&EventQuery::new()).unwrap(),
        [(id, Event::new(1, "finished").subject("status"))]
    );
    store.put(Change::update(id).set("status", "todo")).unwrap();
    assert_eq!(store.events(&EventQuery::new()).unwrap(), []);
}

#[test]
fn events_are_counted_in_buckets() {
    let mut store = events_store();
    let id = task(&mut store, "todo");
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
    let id = task(&mut store, "todo");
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
    let (a, b) = (task(&mut store, "todo"), task(&mut store, "todo"));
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

#[test]
fn without_a_rule_nothing_is_derived() {
    let mut store = events_store();
    let id = task(&mut store, "done");
    assert_eq!(derived(&store, id), BTreeMap::new());
    assert_eq!(store.events(&EventQuery::new()).unwrap(), []);
    assert_eq!(store.derived(ItemId::generate()).unwrap(), BTreeMap::new());
}

/// Everything a store derived: each item's derived fields, then every event
#[derive(Debug, PartialEq)]
struct DerivedState {
    fields: Vec<(ItemId, BTreeMap<String, Scalar>)>,
    events: Vec<(ItemId, Event)>,
}

fn everything(store: &Store) -> DerivedState {
    let ids = store.query(&Query::all().with_deleted()).unwrap();
    DerivedState {
        fields: ids
            .into_iter()
            .map(|id| (id, store.derived(id).unwrap()))
            .collect(),
        events: store.events(&EventQuery::new()).unwrap(),
    }
}

#[test]
fn two_replicas_derive_the_same() {
    let mut a = store();
    let dependency = task(&mut a, "todo");
    let dependent = a
        .put(Change::create("task").link("depends_on", dependency))
        .unwrap();
    let mut b = store();
    for id in [dependent, dependency] {
        b.merge(id, &a.snapshot(id)).unwrap().unwrap();
    }
    // Each side changes something, then they exchange documents
    b.put(Change::update(dependency).set("status", "done"))
        .unwrap();
    a.put(Change::update(dependent).set("status", "doing"))
        .unwrap();
    for id in [dependency, dependent] {
        let (from_a, from_b) = (a.snapshot(id), b.snapshot(id));
        a.merge(id, &from_b).unwrap().unwrap();
        b.merge(id, &from_a).unwrap().unwrap();
    }
    assert_eq!(everything(&a), everything(&b));
    assert_eq!(ready(&a, dependent), Some(Scalar::Int(1)));
    assert_eq!(a.events(&EventQuery::new()).unwrap().len(), 1);
}

#[test]
fn a_rebuilt_index_derives_the_same() {
    let dir = tempdir();
    let path = dir.join("store");
    let before = {
        let mut store = Store::open(&path, schema()).unwrap();
        let dependency = task(&mut store, "todo");
        store
            .put(Change::create("task").link("depends_on", dependency))
            .unwrap();
        store
            .put(Change::update(dependency).set("status", "done"))
            .unwrap();
        everything(&store)
    };
    // Another index: rebuilt, and everything derived again
    let schema = schema().lens(Lens::new().index("task", "status"));
    let store = Store::open(&path, schema).unwrap();
    assert_eq!(everything(&store), before);
    assert_eq!(before.events.len(), 1);
    drop(store);
    std::fs::remove_dir_all(dir).unwrap();
}

/// Derives a field of each scalar type for every item, and settles no concurrent write.
fn every_type_schema() -> Schema {
    Schema::new().kind(
        "task",
        KindSchema::new()
            .field("status", FieldType::Scalar)
            .derived("score", "2.5")
            .derived("count", "size(item.fields)")
            .derived("label", "item.kind")
            .derived("nothing", "null")
            .derived("flag", "true"),
    )
}

#[test]
fn derived_fields_of_every_scalar_type_read_back() {
    let mut store = Store::in_memory(every_type_schema()).unwrap();
    let id = task(&mut store, "todo");
    assert_eq!(
        derived(&store, id),
        BTreeMap::from([
            ("score".to_owned(), Scalar::Float(2.5)),
            ("count".to_owned(), Scalar::Int(1)),
            ("label".to_owned(), Scalar::String("task".into())),
            // Null is no value: nothing kept
            // SQLite keeps a boolean as an integer
            ("flag".to_owned(), Scalar::Int(1)),
        ])
    );
}

#[test]
fn a_kind_without_a_rule_leaves_concurrent_writes_unsettled() {
    let transport = SharedTransport::default();
    let (mut a, mut b) = (
        Store::in_memory(every_type_schema()).unwrap(),
        Store::in_memory(every_type_schema()).unwrap(),
    );
    let id = task(&mut a, "todo");
    a.sync(&mut transport.clone()).unwrap();
    b.sync(&mut transport.clone()).unwrap();
    a.put(Change::update(id).set("status", "done")).unwrap();
    b.put(Change::update(id).set("status", "blocked")).unwrap();
    a.sync(&mut transport.clone()).unwrap();
    let before = revisions(&b, id);
    let report = b.sync(&mut transport.clone()).unwrap();
    assert_eq!(report.clashes.len(), 1);
    // Nothing written of its own: the history holds the two replicas' writes only
    assert_eq!(revisions(&b, id), before + 1);
}

#[test]
fn an_item_of_a_kind_the_schema_lacks_has_no_derived_fields() {
    // Another application's kind, merged in from a replica that knows it
    let mut other = Store::in_memory(
        Schema::new().kind("note", KindSchema::new().field("body", FieldType::Scalar)),
    )
    .unwrap();
    let note = other.put(Change::create("note").set("body", "b")).unwrap();
    let mut store = Store::in_memory(every_type_schema()).unwrap();
    store.merge(note, &other.snapshot(note)).unwrap().unwrap();
    assert_eq!(derived(&store, note), BTreeMap::new());
}

/// The tasks example's rules as the schema's expressions (ADR-005): open subtasks, and a `completed` event.
const OPEN_SUBTASKS: &str = "size(neighbors.filter(n, n.edge.rel == 'subtask_of' && n.edge.to == item.id \
    && !n.item.deleted && !(has(n.item.fields.done) && n.item.fields.done)))";

fn completed() -> EventRule {
    EventRule::new(
        "!item.deleted && has(item.fields.done) && item.fields.done && has(item.fields.completed_at)",
        "item.fields.completed_at",
    )
    .subject("item.fields.title")
}

fn expression_kind() -> KindSchema {
    KindSchema::new()
        .field("title", FieldType::Scalar)
        .field("done", FieldType::Scalar)
        .field("completed_at", FieldType::Scalar)
        .link("subtask_of", ["task"])
        .derived("open_subtasks", OPEN_SUBTASKS)
        .event("completed", completed())
}

fn expression_schema() -> Schema {
    Schema::new().kind("task", expression_kind())
}

fn subtask(store: &mut Store, parent: ItemId) -> ItemId {
    store
        .put(
            Change::create("task")
                .set("title", "sub")
                .set("done", false)
                .link("subtask_of", parent),
        )
        .unwrap()
}

fn open_subtasks(store: &Store, id: ItemId) -> Option<Scalar> {
    derived(store, id).remove("open_subtasks")
}

#[test]
fn the_schemas_expressions_derive_after_writes_to_the_item_and_its_neighbors() {
    let mut store = Store::in_memory(expression_schema()).unwrap();
    let parent = store
        .put(Change::create("task").set("title", "Trip"))
        .unwrap();
    assert_eq!(open_subtasks(&store, parent), Some(Scalar::Int(0)));
    let (a, b) = (subtask(&mut store, parent), subtask(&mut store, parent));
    assert_eq!(open_subtasks(&store, parent), Some(Scalar::Int(2)));
    // A subtask's own write derives its parent, one link away, again
    store.put(Change::update(a).set("done", true)).unwrap();
    assert_eq!(open_subtasks(&store, parent), Some(Scalar::Int(1)));
    store.put(Change::update(b).delete()).unwrap();
    assert_eq!(open_subtasks(&store, parent), Some(Scalar::Int(0)));
    assert_eq!(
        store
            .query(&Query::kind("task").eq("open_subtasks", 0))
            .unwrap()
            .len(),
        2
    );

    // An event when its condition holds, at the time the item gives
    assert_eq!(store.events(&EventQuery::new()).unwrap(), []);
    store
        .put(
            Change::update(parent)
                .set("done", true)
                .set("completed_at", 1_797_460_644_000_i64),
        )
        .unwrap();
    assert_eq!(
        store.events(&EventQuery::new().kind("completed")).unwrap(),
        [(
            parent,
            Event::new(1_797_460_644_000, "completed").subject("Trip")
        )]
    );
    store.put(Change::update(parent).delete()).unwrap();
    assert_eq!(store.events(&EventQuery::new()).unwrap(), []);
}

#[test]
fn a_lens_changes_an_expression_and_drops_an_event_and_the_index_follows() {
    let path_dir = tempdir();
    let path = path_dir.join("store");
    let parent = {
        let mut store = Store::open(&path, expression_schema()).unwrap();
        let parent = store
            .put(
                Change::create("task")
                    .set("title", "Trip")
                    .set("done", true)
                    .set("completed_at", 10_i64),
            )
            .unwrap();
        subtask(&mut store, parent);
        assert_eq!(open_subtasks(&store, parent), Some(Scalar::Int(1)));
        assert_eq!(store.events(&EventQuery::new()).unwrap().len(), 1);
        parent
    };
    let changed = expression_schema().lens(
        Lens::new()
            .underive("task", "open_subtasks")
            .derive("task", "open_subtasks", "size(neighbors) * 10")
            .drop_event("task", "completed")
            .add_event(
                "task",
                "touched",
                EventRule::new("true", "1").actor("item.fields.title"),
            ),
    );
    let mut store = Store::open(&path, changed).unwrap();
    assert_eq!(open_subtasks(&store, parent), Some(Scalar::Int(10)));
    // Its first write publishes its version: the database's head from then on
    store
        .put(Change::update(parent).set("title", "Trip"))
        .unwrap();
    let events = store.events(&EventQuery::new()).unwrap();
    assert_eq!(events.len(), 2);
    assert!(
        events
            .iter()
            .any(|(id, e)| *id == parent && *e == Event::new(1, "touched").actor("Trip"))
    );
    drop(store);
    // A store at the database's head, as the sidedb command opens one, derives the same
    let stored = Store::open(&path, Schema::stored()).unwrap();
    assert_eq!(open_subtasks(&stored, parent), Some(Scalar::Int(10)));
    assert_eq!(stored.events(&EventQuery::new()).unwrap(), events);
    drop(stored);
    std::fs::remove_dir_all(path_dir).unwrap();
}

#[test]
fn a_store_at_the_databases_head_derives_what_the_application_does_without_its_code() {
    let dir = tempdir();
    let path = dir.join("store");
    let (before, parent) = {
        let mut store = Store::open(&path, expression_schema()).unwrap();
        let parent = store
            .put(
                Change::create("task")
                    .set("title", "Trip")
                    .set("done", true)
                    .set("completed_at", 10_i64),
            )
            .unwrap();
        subtask(&mut store, parent);
        (everything(&store), parent)
    };
    let stored = Store::open(&path, Schema::stored()).unwrap();
    assert_eq!(everything(&stored), before);
    assert_eq!(open_subtasks(&stored, parent), Some(Scalar::Int(1)));
    drop(stored);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn two_replicas_derive_the_same_from_expressions() {
    let (mut a, mut b) = (
        Store::in_memory(expression_schema()).unwrap(),
        Store::in_memory(expression_schema()).unwrap(),
    );
    let parent = a.put(Change::create("task").set("title", "Trip")).unwrap();
    let sub = subtask(&mut a, parent);
    for id in [parent, sub] {
        b.merge(id, &a.snapshot(id)).unwrap().unwrap();
    }
    a.put(Change::update(sub).set("done", true)).unwrap();
    b.put(
        Change::update(parent)
            .set("done", true)
            .set("completed_at", 99_i64),
    )
    .unwrap();
    for id in [parent, sub] {
        let (from_a, from_b) = (a.snapshot(id), b.snapshot(id));
        a.merge(id, &from_b).unwrap().unwrap();
        b.merge(id, &from_a).unwrap().unwrap();
    }
    assert_eq!(everything(&a), everything(&b));
    assert_eq!(open_subtasks(&a, parent), Some(Scalar::Int(0)));
    assert_eq!(a.events(&EventQuery::new()).unwrap().len(), 1);
}

#[test]
fn an_application_schema_with_a_refused_expression_doesnt_open() {
    let bad_field = Schema::new().kind("task", KindSchema::new().derived("n", "now()"));
    let refused = Store::in_memory(bad_field.clone()).unwrap_err();
    assert!(
        matches!(&refused, Error::ExpressionRefused { kind, name, reason } if kind == "task" && name == "n" && reason.contains("now")),
        "{refused}"
    );
    // A refused first version is the refusal, whatever its lenses would say
    let refused = Store::in_memory(bad_field.lens(Lens::new().drop_field("task", "nothing", None)))
        .unwrap_err();
    assert!(
        matches!(&refused, Error::ExpressionRefused { name, .. } if name == "n"),
        "{refused}"
    );
    let bad_event = Schema::new().kind(
        "task",
        KindSchema::new().event(
            "e",
            EventRule::new("true", "1").subject("((((((((((1))))))))))"),
        ),
    );
    let refused = Store::in_memory(bad_event).unwrap_err();
    assert!(
        matches!(&refused, Error::ExpressionRefused { name, reason, .. } if name == "e" && reason.starts_with("subject: ")),
        "{refused}"
    );
    let bad_group = Schema::new().kind(
        "task",
        KindSchema::new().event("g", EventRule::new("true", "1").group("(")),
    );
    let refused = Store::in_memory(bad_group).unwrap_err();
    assert!(
        matches!(&refused, Error::ExpressionRefused { name, reason, .. } if name == "g" && reason.starts_with("group: ")),
        "{refused}"
    );
    // In a lens, by the operation's position; the lenses after it aren't applied
    for (lens, reason) in [
        (
            Lens::new().index("task", "title").derive("task", "n", "("),
            "n: ",
        ),
        (
            Lens::new()
                .index("task", "title")
                .resolve("task", "title", "values["),
            "title: ",
        ),
        (
            Lens::new().index("task", "title").add_event(
                "task",
                "e",
                EventRule::new("true", "later"),
            ),
            "e: time: later isn't known",
        ),
    ] {
        let schema = expression_schema()
            .lens(lens)
            .lens(Lens::new().drop_kind("nowhere"));
        let refused = Store::in_memory(schema).unwrap_err();
        assert!(
            matches!(&refused, Error::LensRefused { op: 1, reason: r, .. } if r.starts_with(reason)),
            "{refused}"
        );
    }
}

#[test]
fn a_schema_update_refuses_an_expression_and_writes_nothing() {
    let dir = tempdir();
    let mut store = Store::open(dir.join("store"), Schema::stored()).unwrap();
    let first = SchemaChange::from_json(
        r#"{"kinds":{"task":{"fields":{"title":"scalar"},"derive":{"n":"size("}}}}"#,
    )
    .unwrap();
    let refused = store.set_schema(&first).unwrap_err();
    assert!(
        matches!(&refused, Error::ExpressionRefused { kind, name, .. } if kind == "task" && name == "n"),
        "{refused}"
    );
    let first = SchemaChange::from_json(
        r#"{"kinds":{"task":{"fields":{"title":"scalar"},"derive":{"n":"size(item.fields.title)"},"events":{"made":{"when":"true","time":"1","subject":"item.fields.title"}}}}}"#,
    )
    .unwrap();
    store.set_schema(&first).unwrap();
    let lens = SchemaChange::from_json(
        r#"{"lens":[{"op":"index","kind":"task","field":"title"},{"op":"add_event","kind":"task","event":"e","when":"item.deleted","time":"clock()"}]}"#,
    )
    .unwrap();
    let refused = store.set_schema(&lens).unwrap_err();
    assert!(
        matches!(&refused, Error::LensRefused { op: 1, reason, .. } if reason.contains("clock() isn't a function")),
        "{refused}"
    );
    // Nothing of the refused lens was written: the head is the first version, and a store opened at it derives by it
    drop(store);
    let mut store = Store::open(dir.join("store"), Schema::stored()).unwrap();
    let id = store
        .put(Change::create("task").set("title", "four"))
        .unwrap();
    assert_eq!(
        derived(&store, id),
        BTreeMap::from([("n".to_owned(), Scalar::Int(4))])
    );
    assert_eq!(
        store.events(&EventQuery::new()).unwrap(),
        [(id, Event::new(1, "made").subject("four"))]
    );
    drop(store);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_concurrent_write_is_settled_by_the_rule_and_pushed() {
    let transport = SharedTransport::default();
    let (mut a, mut b) = (store(), store());
    let id = task(&mut a, "todo");
    a.sync(&mut transport.clone()).unwrap();
    b.sync(&mut transport.clone()).unwrap();
    a.put(Change::update(id).set("status", "done")).unwrap();
    b.put(Change::update(id).set("status", "blocked")).unwrap();
    a.sync(&mut transport.clone()).unwrap();
    // Settled where it is found: nothing to report
    let report = b.sync(&mut transport.clone()).unwrap();
    assert_eq!(report.clashes, []);
    // Nor by the other, which gets the settlement with the clash
    assert_eq!(a.sync(&mut transport.clone()).unwrap().clashes, []);
    for store in [&a, &b] {
        let item = store.get(id).unwrap().unwrap();
        assert_eq!(status(&item), Some("done"));
    }
}

#[test]
fn the_readmes_derived_data_example_derives_what_it_says() {
    // As README.md's "Derived data" has it, on a store in memory
    let schema = Schema::new().kind(
        "task",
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
    let mut store = Store::in_memory(schema).unwrap();
    let parent = store
        .put(Change::create("task").set("title", "Move house"))
        .unwrap();
    let van = subtask(&mut store, parent);
    subtask(&mut store, parent);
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
        (1_797_465_600, "sub")
    );
}

#[test]
fn the_expressions_derive_fields_and_events_from_an_items_neighbors() {
    let blocked = "neighbors.exists(n, n.edge.from == item.id && n.edge.rel == 'depends_on' \
        && !(has(n.item.fields.status) && n.item.fields.status == 'done'))";
    let schema = Schema::new().kind(
        "task",
        kind().derived("blocked", blocked).event(
            "doing",
            EventRule::new("item.fields.status == 'doing'", "5")
                .subject("'status'")
                .actor("'ada'"),
        ),
    );
    let mut store = Store::in_memory(schema).unwrap();
    let a = task(&mut store, "done");
    let b = store
        .put(
            Change::create("task")
                .set("status", "doing")
                .link("depends_on", a),
        )
        .unwrap();
    let c = store
        .put(
            Change::create("task")
                .set("status", "todo")
                .link("depends_on", b),
        )
        .unwrap();
    // The expressions' fields (a boolean as the index keeps one), and the events with their actor
    let fields = |pairs: [(&str, i64); 4]| {
        pairs
            .into_iter()
            .map(|(field, value)| (field.to_owned(), Scalar::Int(value)))
            .collect::<BTreeMap<_, _>>()
    };
    assert_eq!(
        derived(&store, b),
        fields([
            ("blocked", 0),
            ("dependents", 1),
            ("ready", 1),
            ("waiting_on", 0)
        ])
    );
    assert_eq!(
        derived(&store, c),
        fields([
            ("blocked", 1),
            ("dependents", 0),
            ("ready", 0),
            ("waiting_on", 1)
        ])
    );
    assert_eq!(derived(&store, a)["dependents"], Scalar::Int(1));
    let events = store.events(&EventQuery::new().kind("doing")).unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].0, b);
    assert_eq!(
        (
            events[0].1.time,
            events[0].1.subject.as_str(),
            events[0].1.actor.as_deref()
        ),
        (5, "status", Some("ada"))
    );
}

#[test]
fn a_store_at_the_databases_head_derives_what_its_sync_merged() {
    // A store at the database's head, as a database opens one, syncs: it indexes and derives what it merged
    let remote = SharedTransport::default();
    let mut writer = Store::in_memory(expression_schema()).unwrap();
    let parent = writer
        .put(Change::create("task").set("title", "Trip"))
        .unwrap();
    subtask(&mut writer, parent);
    writer.sync(&mut remote.clone()).unwrap();
    let folder = tempdir();
    Store::open(&folder, Schema::stored())
        .unwrap()
        .sync(&mut remote.clone())
        .unwrap();
    let reader = Store::open_read_only(&folder).unwrap();
    assert_eq!(reader.query(&Query::kind("task")).unwrap().len(), 2);
    assert_eq!(open_subtasks(&reader, parent), Some(Scalar::Int(1)));
    drop(reader);
    std::fs::remove_dir_all(folder).unwrap();
}

/// Tasks in sprints: a task counts its neighbors; a sprint, when `sprint_derives`, counts its tasks done, and is an
/// event once one is.
fn sprint_schema(sprint_derives: bool) -> Schema {
    let done =
        "size(neighbors.filter(n, has(n.item.fields.status) && n.item.fields.status == 'done'))";
    let sprint = if sprint_derives {
        KindSchema::new()
            .derived("done", done)
            .event("progress", EventRule::new(format!("{done} > 0"), "1"))
    } else {
        KindSchema::new()
    };
    Schema::new()
        .kind(
            "task",
            KindSchema::new()
                .field("status", FieldType::Scalar)
                .link("in", ["sprint"])
                .derived("neighbors", "size(neighbors)"),
        )
        .kind("sprint", sprint)
}

/// A sprint, and `tasks` tasks in it.
fn sprint(store: &mut Store, tasks: usize) -> (ItemId, Vec<ItemId>) {
    let sprint = store.put(Change::create("sprint")).unwrap();
    let tasks = (0..tasks)
        .map(|_| {
            store
                .put(
                    Change::create("task")
                        .set("status", "todo")
                        .link("in", sprint),
                )
                .unwrap()
        })
        .collect();
    (sprint, tasks)
}

#[test]
fn a_neighbor_of_a_kind_without_rules_has_nothing_derived() {
    let mut store = Store::in_memory(sprint_schema(false)).unwrap();
    let (sprint, tasks) = sprint(&mut store, 3);
    store
        .put(Change::update(tasks[0]).set("status", "done"))
        .unwrap();
    assert_eq!(derived(&store, sprint), BTreeMap::new());
    assert_eq!(store.events(&EventQuery::new().item(sprint)).unwrap(), []);
    assert_eq!(derived(&store, tasks[0])["neighbors"], Scalar::Int(1));
}

#[test]
fn a_write_derives_its_neighbors_with_rules_again() {
    let mut store = Store::in_memory(sprint_schema(true)).unwrap();
    let (sprint, tasks) = sprint(&mut store, 3);
    assert_eq!(derived(&store, sprint)["done"], Scalar::Int(0));
    store
        .put(Change::update(tasks[0]).set("status", "done"))
        .unwrap();
    assert_eq!(derived(&store, sprint)["done"], Scalar::Int(1));
    assert_eq!(
        store.events(&EventQuery::new().item(sprint)).unwrap(),
        [(sprint, Event::new(1, "progress"))]
    );
}

#[test]
fn a_merged_change_derives_the_item_and_its_neighbors_again() {
    let remote = SharedTransport::default();
    let mut writer = Store::in_memory(sprint_schema(true)).unwrap();
    let (sprint, tasks) = sprint(&mut writer, 3);
    writer.sync(&mut remote.clone()).unwrap();
    let mut reader = Store::in_memory(sprint_schema(true)).unwrap();
    reader.sync(&mut remote.clone()).unwrap();
    assert_eq!(derived(&reader, sprint)["done"], Scalar::Int(0));
    writer
        .put(Change::update(tasks[0]).set("status", "done"))
        .unwrap();
    writer.sync(&mut remote.clone()).unwrap();
    reader.sync(&mut remote.clone()).unwrap();
    // The sprint, one link away from the task merged, is derived again
    assert_eq!(derived(&reader, sprint)["done"], Scalar::Int(1));
    assert_eq!(everything(&reader), everything(&writer));
}

#[test]
fn what_deriving_a_kind_reads_follows_its_expressions() {
    let by_neighbors = "size(neighbors)";
    let by_item = "size(item.fields)";
    let cases = [
        // (the kind's rules, what deriving it reads)
        (KindSchema::new(), DeriveScope::Nothing),
        // A rule that settles concurrent writes derives nothing
        (
            KindSchema::new()
                .field("s", FieldType::Scalar)
                .resolve("s", "values[0]"),
            DeriveScope::Nothing,
        ),
        (KindSchema::new().derived("n", by_item), DeriveScope::Item),
        (
            KindSchema::new().event("e", EventRule::new("true", "1")),
            DeriveScope::Item,
        ),
        (
            KindSchema::new().derived("n", by_neighbors),
            DeriveScope::Neighbors,
        ),
        (
            KindSchema::new()
                .derived("n", by_item)
                .event("e", EventRule::new("size(neighbors) > 0", "1")),
            DeriveScope::Neighbors,
        ),
        // An expression that doesn't compile derives nothing
        (KindSchema::new().derived("n", "("), DeriveScope::Nothing),
    ];
    for (i, (kind, scope)) in cases.into_iter().enumerate() {
        let schema = Schema::new().kind("sprint", kind);
        assert_eq!(
            DeriveScope::of(&schema, &"sprint".into()),
            scope,
            "case {i}"
        );
    }
}

#[test]
fn a_kind_whose_expressions_dont_read_neighbors_derives_the_same_without_them() {
    // The sprint's expressions read only the sprint, and its tasks' only the task: a task's write derives both
    // without reading any neighbor, and what they derive is what reading them would give
    let schema = Schema::new()
        .kind(
            "task",
            KindSchema::new()
                .field("status", FieldType::Scalar)
                .link("in", ["sprint"])
                .derived(
                    "done",
                    "has(item.fields.status) && item.fields.status == 'done'",
                ),
        )
        .kind(
            "sprint",
            KindSchema::new()
                .field("name", FieldType::Scalar)
                .derived("label", "'Sprint ' + item.fields.name")
                .event("named", EventRule::new("has(item.fields.name)", "1")),
        );
    let mut store = Store::in_memory(schema).unwrap();
    let sprint = store
        .put(Change::create("sprint").set("name", "4"))
        .unwrap();
    let task = store
        .put(
            Change::create("task")
                .set("status", "todo")
                .link("in", sprint),
        )
        .unwrap();
    store
        .put(Change::update(task).set("status", "done"))
        .unwrap();
    assert_eq!(derived(&store, task)["done"], Scalar::Int(1));
    assert_eq!(
        derived(&store, sprint)["label"],
        Scalar::String("Sprint 4".into())
    );
    assert_eq!(
        store.events(&EventQuery::new().item(sprint)).unwrap(),
        [(sprint, Event::new(1, "named"))]
    );
}

#[test]
fn a_kind_without_rules_derives_nothing() {
    let mut store = Store::in_memory(sprint_schema(false)).unwrap();
    let (sprint, tasks) = sprint(&mut store, 2);
    assert_eq!(derived(&store, sprint), BTreeMap::new());
    assert_eq!(
        derived(&store, tasks[0]),
        BTreeMap::from([("neighbors".to_owned(), Scalar::Int(1))])
    );
}

#[test]
fn a_neighbors_derived_field_that_no_longer_has_a_value_is_gone() {
    // A neighbor isn't written, only derived again: what it no longer derives must go from the index too
    let schema = Schema::new().kind(
        "task",
        KindSchema::new()
            .link("depends_on", ["task"])
            .derived("depended_on", "size(neighbors) > 0 ? 'yes' : null"),
    );
    let mut store = Store::in_memory(schema).unwrap();
    let target = store.put(Change::create("task")).unwrap();
    let source = store
        .put(Change::create("task").link("depends_on", target))
        .unwrap();
    assert_eq!(
        derived(&store, target).remove("depended_on"),
        Some(Scalar::String("yes".into()))
    );
    let link = store.links_of(source, None, Direction::Outgoing).unwrap()[0].link;
    store.put(Change::update(source).unlink(link)).unwrap();
    assert_eq!(derived(&store, target), BTreeMap::new());
}

/// Tasks in a sprint, watched by a board and labeled alone: the sprint counts its tasks done (it reads `status`), the
/// board its tasks written lately (it reads when they were last written), and a label reads only its own item.
fn reading_schema() -> Schema {
    Schema::new()
        .kind(
            "task",
            KindSchema::new()
                .field("status", FieldType::Scalar)
                .field("title", FieldType::Scalar)
                .link("in", ["sprint", "board", "label", "note"])
                .derived("neighbors", "size(neighbors)"),
        )
        .kind(
            "sprint",
            KindSchema::new().derived(
                "done",
                "size(neighbors.filter(n, has(n.item.fields.status) && n.item.fields.status == 'done'))",
            ),
        )
        .kind(
            "board",
            KindSchema::new().derived(
                "latest",
                "neighbors.map(n, n.item.last_updated_at).exists(t, t > 0)",
            ),
        )
        .kind(
            "label",
            KindSchema::new()
                .field("name", FieldType::Scalar)
                .derived("named", "has(item.fields.name)"),
        )
        .kind("note", KindSchema::new())
}

/// The clock `reading_store` writes by: it stands still until a test moves it, so whether a write changed when an item
/// was last written is the test's to say, never the machine's speed (two writes in one millisecond change nothing).
fn reading_clock() -> Arc<FakeClock> {
    Arc::new(FakeClock::at_millis(1_700_000_000_000))
}

/// A task in a new sprint, board, label and note, and those four, written at `clock`'s time.
fn reading_store_at(clock: &Arc<FakeClock>) -> (Store, ItemId, [ItemId; 4]) {
    let mut store = Store::in_memory(reading_schema())
        .unwrap()
        .with_clock(clock.clone());
    let others =
        ["sprint", "board", "label", "note"].map(|kind| store.put(Change::create(kind)).unwrap());
    let task = store
        .put(
            others.iter().fold(
                Change::create("task")
                    .set("status", "todo")
                    .set("title", "T"),
                |change, other| change.link("in", *other),
            ),
        )
        .unwrap();
    (store, task, others)
}

/// [`reading_store_at`] a clock of its own.
fn reading_store() -> (Store, ItemId, [ItemId; 4]) {
    reading_store_at(&reading_clock())
}

/// The items `change` derives again, written as a write writes it: what it was before, and the items it no longer
/// links to, recorded by the write itself.
fn targets_of(store: &mut Store, change: Change) -> BTreeSet<ItemId> {
    let tx =
        rusqlite::Transaction::new_unchecked(&store.conn, rusqlite::TransactionBehavior::Immediate)
            .unwrap();
    let mut changed = ChangedItems::default();
    crate::store::put_in(
        &tx,
        &store.schema,
        (store.committer(), crate::ChangeSource::Write),
        change,
        &mut changed,
    )
    .unwrap();
    let found = targets(&tx, &store.schema, &changed).unwrap();
    tx.commit().unwrap();
    found
}

#[test]
fn a_write_derives_again_only_the_neighbors_that_read_what_it_changed() {
    let clock = reading_clock();
    let (mut store, task, [sprint, board, _label, _note]) = reading_store_at(&clock);
    let later = || clock.advance(Duration::from_millis(1));
    // The title: only the board, which reads when the task was last written, sees it. The sprint, which the task
    // still links to, isn't derived again as a target it lost would be
    later();
    assert_eq!(
        targets_of(&mut store, Change::update(task).set("title", "U")),
        BTreeSet::from([task, board])
    );
    // In the same millisecond, when it was last written doesn't change: the board doesn't see the title
    assert_eq!(
        targets_of(&mut store, Change::update(task).set("title", "V")),
        BTreeSet::from([task])
    );
    // The status: the sprint reads it too
    later();
    assert_eq!(
        targets_of(&mut store, Change::update(task).set("status", "done")),
        BTreeSet::from([task, sprint, board])
    );
    // A field removed is a change of it
    later();
    assert_eq!(
        targets_of(&mut store, Change::update(task).unset("status")),
        BTreeSet::from([task, sprint, board])
    );
    // Neither the label, which reads only itself, nor the note, which derives nothing, is ever derived again
}

#[test]
fn a_link_a_tombstone_or_a_new_item_is_seen_by_every_neighbor_reading_neighbors() {
    let (mut store, task, [sprint, board, label, _note]) = reading_store();
    let every = BTreeSet::from([task, sprint, board]);
    assert_eq!(targets_of(&mut store, Change::update(task).delete()), every);
    assert_eq!(
        targets_of(&mut store, Change::update(task).restore()),
        every
    );
    let other = store.put(Change::create("sprint")).unwrap();
    assert_eq!(
        targets_of(&mut store, Change::update(task).link("in", other)),
        BTreeSet::from([task, sprint, board, other])
    );
    // A link removed: the neighbors left see it, and the target it lost derives again, whatever it reads
    let link = store
        .links_of(task, None, Direction::Outgoing)
        .unwrap()
        .into_iter()
        .find(|e| e.to == label)
        .unwrap()
        .link;
    assert_eq!(
        targets_of(&mut store, Change::update(task).unlink(link)),
        BTreeSet::from([task, sprint, board, other, label])
    );
    // New here: there was no item before, and each neighbor reading neighbors sees it
    let new = targets_of(
        &mut store,
        Change::create("task").link("in", sprint).link("in", label),
    );
    assert_eq!(new.len(), 2, "{new:?}");
    assert!(new.contains(&sprint), "{new:?}");
}

#[test]
fn a_neighbor_the_index_doesnt_hold_is_never_derived() {
    let mut store = Store::in_memory(reading_schema()).unwrap();
    let elsewhere = ItemId::generate();
    let task = store
        .put(Change::create("task").link("in", elsewhere))
        .unwrap();
    assert_eq!(
        targets_of(&mut store, Change::update(task).set("status", "done")),
        BTreeSet::from([task])
    );
}

#[test]
fn what_an_item_changed_is_compared_field_by_field() {
    let clock = reading_clock();
    let (mut store, task, [sprint, ..]) = reading_store_at(&clock);
    let before = store.get(task).unwrap().unwrap();
    clock.advance(Duration::from_millis(1));
    store
        .put(Change::update(task).set("title", "T").set("status", "done"))
        .unwrap();
    let after = store.get(task).unwrap().unwrap();
    // The title was written the same: not changed; the status was; and when it was last written changed
    assert_eq!(
        ItemChange::between(Some(&before), Some(&after)),
        ItemChange {
            structure: false,
            fields: BTreeSet::from(["status".to_owned()]),
            stamps: true,
        }
    );
    // A field set that wasn't held before
    let bare = store
        .put(Change::create("task").link("in", sprint))
        .unwrap();
    let before = store.get(bare).unwrap().unwrap();
    store.put(Change::update(bare).set("title", "N")).unwrap();
    let after = store.get(bare).unwrap().unwrap();
    assert_eq!(
        ItemChange::between(Some(&before), Some(&after)).fields,
        BTreeSet::from(["title".to_owned()])
    );
    // Nothing read before, or nothing now: a change of structure
    for (a, b) in [(None, Some(&after)), (Some(&after), None), (None, None)] {
        assert!(ItemChange::between(a, b).structure);
    }
    assert_eq!(
        ItemChange::between(Some(&after), Some(&after)),
        ItemChange::default()
    );
}

#[test]
fn the_first_write_of_a_transaction_keeps_what_the_item_was_before_them_all() {
    let (mut store, task, [sprint, ..]) = reading_store();
    let before = store.get(task).unwrap();
    let mut changed = ChangedItems::default();
    changed.wrote(task, before.clone());
    let later = store
        .put(Change::update(task).set("status", "done"))
        .unwrap();
    changed.wrote(later, store.get(task).unwrap());
    assert_eq!(changed.written[&task], before);
    // Two changes put together: the status set and then set back is no change for the sprint
    let ids = store
        .put_all([
            Change::update(task).set("status", "todo"),
            Change::update(task).set("status", "done"),
        ])
        .unwrap();
    assert_eq!(ids, [task, task]);
    assert_eq!(derived(&store, sprint)["done"], Scalar::Int(1));
}

#[test]
fn replicas_merging_writes_to_fields_read_and_unread_derive_the_same() {
    let remote = SharedTransport::default();
    let (mut a, task, [sprint, ..]) = reading_store();
    a.sync(&mut remote.clone()).unwrap();
    let mut b = Store::in_memory(reading_schema()).unwrap();
    b.sync(&mut remote.clone()).unwrap();
    a.put(Change::update(task).set("title", "from a")).unwrap();
    b.put(Change::update(task).set("status", "done")).unwrap();
    for _ in 0..2 {
        a.sync(&mut remote.clone()).unwrap();
        b.sync(&mut remote.clone()).unwrap();
    }
    assert_eq!(derived(&a, sprint)["done"], Scalar::Int(1));
    assert_eq!(everything(&a), everything(&b));
}
