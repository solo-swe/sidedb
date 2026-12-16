//! Measures queries over 10,000 items, as the spike did (design §7.1, S4), for refreshing the design's numbers:
//! `cargo run --release --example measure_index`. It prints medians and checks nothing: that every query is answered
//! from an index is tested on SQLite's query plan (`src/store/index/plan_tests.rs`), which no machine's speed changes.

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

/// The median of 51 runs, so one slow run doesn't skew it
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

fn main() -> Result<(), sidedb::Error> {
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
    let mut store = Store::in_memory(schema)?;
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
        let ids = store.put_all(changes.collect::<Vec<_>>())?;
        first = first.or(ids.first().copied());
    }

    let open = Query::kind("task")
        .is_in(
            "status",
            [Scalar::from("todo"), Scalar::from("in_progress")],
        )
        .eq("sprint", "S3");
    let mut found = 0;
    let took = median(|| found = store.query(&open).map_or(0, |ids| ids.len()));
    println!("query: {found} of {ITEMS} items, median {took:?}");

    if let Some(first) = first {
        let mut linked = 0;
        let took = median(|| {
            linked = store
                .links_of(first, Some("depends_on"), Direction::Incoming)
                .map_or(0, |edges| edges.len());
        });
        println!("links to one item: {linked}, median {took:?}");
    }

    let took = median(|| found = store.search("loro AND page").map_or(0, |ids| ids.len()));
    println!("search: {found} items, median {took:?}");
    Ok(())
}
