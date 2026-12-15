//! 10,000 items queried in under a millisecond, as in the spike (design §7.1, S4): the median of many runs, so one
//! slow run on a busy machine doesn't fail it.

use std::time::{Duration, Instant};

use sidedb::{Change, Direction, FieldType, KindSchema, Query, Scalar, Schema, Store};

const ITEMS: usize = 10_000;
const STATUSES: [&str; 8] = [
    "todo",
    "in_progress",
    "in_review",
    "blocked",
    "done",
    "done",
    "done",
    "done",
];
const WORDS: [&str; 12] = [
    "page", "review", "sprint", "agent", "merge", "status", "loro", "replica", "index", "search",
    "build", "cache",
];

fn median(mut run: impl FnMut()) -> Duration {
    let mut times: Vec<Duration> = (0..51)
        .map(|_| {
            let start = Instant::now();
            run();
            start.elapsed()
        })
        .collect();
    times.sort();
    times[times.len() / 2]
}

#[test]
fn ten_thousand_items_are_queried_in_under_a_millisecond() {
    let schema = Schema::new().kind(
        "task",
        KindSchema::new()
            .field("status", FieldType::Scalar)
            .field("sprint", FieldType::Scalar)
            .field("description", FieldType::Text)
            .index("status")
            .index("sprint")
            .search("description")
            .link("depends_on", ["task"]),
    );
    let mut store = Store::in_memory(schema).unwrap();
    let mut first = None;
    for chunk in 0..ITEMS / 1_000 {
        let changes = (0..1_000).map(|i| {
            let n = chunk * 1_000 + i;
            let description: Vec<_> = (0..40)
                .map(|w| WORDS[(n * 7 + w * 3) % WORDS.len()])
                .collect();
            let mut change = Change::create("task")
                .set("status", STATUSES[n % STATUSES.len()])
                .set("sprint", format!("S{}", n % 10))
                .set_text("description", description.join(" "));
            if let Some(first) = first {
                change = change.link("depends_on", first);
            }
            change
        });
        let ids = store.put_all(changes.collect::<Vec<_>>()).unwrap();
        first.get_or_insert(ids[0]);
    }

    let open = Query::kind("task")
        .is_in(
            "status",
            [Scalar::from("todo"), Scalar::from("in_progress")],
        )
        .eq("sprint", "S3");
    let mut found = 0;
    let took = median(|| found = store.query(&open).unwrap().len());
    assert!(found > 0);
    println!("query: {found} of {ITEMS} items, median {took:?}");
    assert!(took < Duration::from_millis(1), "a query took {took:?}");

    let first = first.unwrap();
    let mut linked = 0;
    let took = median(|| {
        linked = store
            .links_of(first, Some("depends_on"), Direction::Incoming)
            .unwrap()
            .len();
    });
    println!("links to one item: {linked}, median {took:?}");

    let took = median(|| found = store.search("loro AND page").unwrap().len());
    assert!(found > 0);
    println!("search: {found} items, median {took:?}");
}
