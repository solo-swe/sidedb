//! Queries over 10,000 items, as the spike measured them (design §7.1, S4): `cargo bench --bench index`. The numbers
//! are for the design; no test asserts on them. That every query is answered from an index is tested on SQLite's
//! query plan (`src/store/index/plan_tests.rs`), which no machine's speed changes.

use std::hint::black_box;

use criterion::{Criterion, criterion_group, criterion_main};
use sidedb::{Change, Direction, FieldType, ItemId, KindSchema, Query, Scalar, Schema, Store};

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

/// 10,000 tasks, each with 40 words of text, all but the first depending on the first
fn store() -> (Store, ItemId) {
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
        let changes: Vec<Change> = (0..1_000)
            .map(|i| {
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
            })
            .collect();
        let ids = store.put_all(changes).unwrap();
        first = first.or(ids.first().copied());
    }
    (store, first.unwrap())
}

fn queries(c: &mut Criterion) {
    let (store, first) = store();
    let open = Query::kind("task")
        .is_in(
            "status",
            [Scalar::from("todo"), Scalar::from("in_progress")],
        )
        .eq("sprint", "S3");
    c.bench_function("query: a status in two, one sprint, of 10,000", |b| {
        b.iter(|| black_box(store.query(&open).unwrap().len()));
    });
    c.bench_function("links to one item, 9,999 of them", |b| {
        b.iter(|| {
            black_box(
                store
                    .links_of(first, Some("depends_on"), Direction::Incoming)
                    .unwrap()
                    .len(),
            )
        });
    });
    c.bench_function("search: two words, 10,000 texts", |b| {
        b.iter(|| black_box(store.search("loro AND page").unwrap().len()));
    });
}

criterion_group!(benches, queries);
criterion_main!(benches);
