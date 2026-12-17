//! Queries over 10,000 items, as the spike measured them (design §7.1, S4): `cargo bench --bench index`. The numbers
//! are for the design; no test asserts on them. That every query is answered from an index is tested on SQLite's
//! query plan (`src/store/index/plan_tests.rs`), which no machine's speed changes.

use std::hint::black_box;
use std::num::NonZeroU64;

use criterion::{Criterion, criterion_group, criterion_main};
use sidedb::{
    Change, Direction, EventQuery, EventRule, FieldType, ItemId, KindSchema, Query, Scalar, Schema,
    Store,
};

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

const SPRINT_TASKS: usize = 2_000;

/// A sprint of 2,000 tasks, each linked to it unless `linked` is false, and its tasks. Each task derives whether it's
/// done; the sprint derives `sprint_derives`, an expression, or nothing.
fn sprint(linked: bool, sprint_derives: Option<&str>) -> (Store, Vec<ItemId>) {
    let mut sprint = KindSchema::new().field("name", FieldType::Scalar);
    if let Some(expression) = sprint_derives {
        sprint = sprint.derived_as("derived", expression);
    }
    let schema = Schema::new()
        .kind(
            "task",
            KindSchema::new()
                .field("status", FieldType::Scalar)
                .link("in", ["sprint"])
                .derived_as("done", "item.fields.status == 'done'"),
        )
        .kind("sprint", sprint);
    let mut store = Store::in_memory(schema).unwrap();
    let sprint = store
        .put(Change::create("sprint").set("name", "4"))
        .unwrap();
    let tasks = store
        .put_all((0..SPRINT_TASKS).map(|i| {
            let task = Change::create("task").set("status", STATUSES[i % STATUSES.len()]);
            if linked {
                task.link("in", sprint)
            } else {
                task
            }
        }))
        .unwrap();
    (store, tasks)
}

fn writes(c: &mut Criterion) {
    let cases = [
        ("no task linked to it", false, None),
        ("the sprint derives nothing", true, None),
        (
            "the sprint derives from itself",
            true,
            Some("'Sprint ' + item.fields.name"),
        ),
        (
            "the sprint counts its done tasks",
            true,
            Some("size(neighbors.filter(n, n.item.fields.status == 'done'))"),
        ),
    ];
    for (name, linked, sprint_derives) in cases {
        let (mut store, tasks) = sprint(linked, sprint_derives);
        // Each write to the next task in turn: one task written over and over would measure its growing history
        let mut next =
            (0..).map(|n: usize| (tasks[n % tasks.len()], (n / tasks.len()).is_multiple_of(2)));
        c.bench_function(
            &format!("a status change of a task in a sprint of 2,000: {name}"),
            |b| {
                b.iter(|| {
                    let (task, done) = next.next().unwrap();
                    let status = if done { "done" } else { "todo" };
                    store
                        .put(Change::update(task).set("status", status))
                        .unwrap();
                });
            },
        );
    }
}

const DAY: i64 = 86_400_000;

/// 10,000 tasks in ten sprints, each done one with a `done` event at its day, grouped by its sprint (SDB-47)
fn events(c: &mut Criterion) {
    let schema = Schema::new().kind(
        "task",
        KindSchema::new()
            .field("status", FieldType::Scalar)
            .field("sprint", FieldType::Scalar)
            .field("done_at", FieldType::Scalar)
            .event(
                "done",
                EventRule::new("item.fields.status == 'done'", "item.fields.done_at")
                    .group("item.fields.sprint"),
            ),
    );
    let mut store = Store::in_memory(schema).unwrap();
    for chunk in 0..ITEMS / 1_000 {
        let changes = (0..1_000).map(|i| {
            let n = chunk * 1_000 + i;
            let day = i64::try_from(n % 100).unwrap();
            Change::create("task")
                .set("status", STATUSES[n % STATUSES.len()])
                .set("sprint", format!("S{}", n % 10))
                .set("done_at", day * DAY)
        });
        store.put_all(changes).unwrap();
    }
    let day = NonZeroU64::new(DAY.unsigned_abs()).unwrap();
    c.bench_function("events: one sprint's done a day, of 5,000 in ten", |b| {
        let query = EventQuery::new().kind("done").group("S3");
        b.iter(|| black_box(store.event_counts(&query, day).unwrap().len()));
    });
    c.bench_function("events: every sprint's done a day, of 5,000", |b| {
        let query = EventQuery::new().kind("done");
        b.iter(|| black_box(store.event_counts_by_group(&query, day).unwrap().len()));
    });
    // What an application did without a group: every event of the kind, grouped by itself
    c.bench_function(
        "events: one sprint's, read whole and grouped by the caller",
        |b| {
            let query = EventQuery::new().kind("done");
            b.iter(|| {
                let mut days = std::collections::BTreeMap::<i64, u64>::new();
                for (_, event) in store.events(&query).unwrap() {
                    if event.group.as_deref() == Some("S3") {
                        *days
                            .entry(event.time - event.time.rem_euclid(DAY))
                            .or_default() += 1;
                    }
                }
                black_box(days.len())
            });
        },
    );
}

criterion_group!(benches, queries, writes, events);
criterion_main!(benches);
