//! Queries over 10,000 items, as the spike measured them (design §7.1, S4): `cargo bench --bench index`. The numbers
//! are for the design; no test asserts on them. That every query is answered from an index is tested on SQLite's
//! query plan (`src/store/sqlite/index/database_tests/plan_tests.rs`), which no machine's speed changes.
//!
//! Each database is an [`InMemoryRepository`]'s: the same engine as a clone's, without a file.

use std::hint::black_box;
use std::num::NonZeroU64;

use criterion::{BatchSize, Criterion, criterion_group, criterion_main};
use serde_json::{Value, json};
use sidedb::{
    Aggregate, Change, Condition, CountQuery, Direction, EventQuery, EventRule, FieldType,
    HistoryQuery, ItemId, ItemVersion, Kind, KindSchema, Order, Query, Scalar, SchemaChange,
    SearchQuery, SortKey, Width,
};
use sidedb::{Database, InMemoryRepository, Repository};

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

/// A database in memory with `schema`
fn database(schema: &SchemaChange) -> Database {
    InMemoryRepository::new()
        .create_with("bench")
        .schema(schema)
        .build()
        .unwrap()
}

/// Writes the changes, a JSON value each, in one transaction; their items
fn import(db: &Database, changes: impl Iterator<Item = Value>) -> Vec<ItemId> {
    let lines: String = changes.map(|change| change.to_string() + "\n").collect();
    db.items().import(&mut lines.as_bytes()).unwrap()
}

/// The item's version now, for a write from it
fn version(db: &Database, id: ItemId) -> ItemVersion {
    let item = db.items().show(&[id]).unwrap().next().unwrap().unwrap();
    item.version().clone()
}

/// 10,000 tasks, each with 40 words of text, all but the first depending on the first
fn tasks() -> (Database, ItemId) {
    let db = database(
        &SchemaChange::first().kind(
            "task",
            KindSchema::new()
                .field("status", FieldType::Scalar)
                .field("sprint", FieldType::Scalar)
                .field("description", FieldType::Text)
                .index("status")
                .index("sprint")
                .search("description")
                .link("depends_on", ["task"]),
        ),
    );
    let mut first: Option<ItemId> = None;
    for chunk in 0..ITEMS / 1_000 {
        let changes = (0..1_000).map(|i| {
            let n = chunk * 1_000 + i;
            let description: Vec<_> = (0..40)
                .map(|w| WORDS[(n * 7 + w * 3) % WORDS.len()])
                .collect();
            let mut ops = vec![
                json!({"op": "set", "field": "status", "value": STATUSES[n % STATUSES.len()]}),
                json!({"op": "set", "field": "sprint", "value": format!("S{}", n % 10)}),
                json!({"op": "set_text", "field": "description", "text": description.join(" ")}),
            ];
            if let Some(first) = first {
                ops.push(json!({"op": "link", "rel": "depends_on", "target": first.to_string()}));
            }
            json!({"create": "task", "ops": ops})
        });
        let ids = import(&db, changes);
        first = first.or(ids.first().copied());
    }
    (db, first.unwrap())
}

fn queries(c: &mut Criterion) {
    let (db, first) = tasks();
    let items = db.items();
    let open = Query::kind("task")
        .is_in(
            "status",
            [Scalar::from("todo"), Scalar::from("in_progress")],
        )
        .eq("sprint", "S3");
    c.bench_function("query: a status in two, one sprint, of 10,000", |b| {
        b.iter(|| black_box(items.list(&open).unwrap().entries.len()));
    });
    // A filter's count and a set of IDs, without loading the items (SDB-60): the items in four statuses, half of them
    let done = Query::kind("task").eq("status", "done");
    c.bench_function("query: 5,000 of 10,000, listed and counted", |b| {
        b.iter(|| black_box(items.list(&done).unwrap().entries.len()));
    });
    c.bench_function("query: 5,000 of 10,000, their IDs", |b| {
        b.iter(|| black_box(items.ids(&done).unwrap().entries.len()));
    });
    c.bench_function("query: 5,000 of 10,000, counted", |b| {
        b.iter(|| black_box(items.count(&done).unwrap()));
    });
    let by_status = CountQuery::new(Query::kind("task"), "status");
    c.bench_function("counts: each of 5 statuses, of 10,000 tasks", |b| {
        b.iter(|| black_box(items.count_by(&by_status).unwrap().entries.len()));
    });
    let latest = Query::kind("task").order(Order::LastUpdateNewestFirst);
    c.bench_function("query: 10,000 by latest change, their IDs", |b| {
        b.iter(|| black_box(items.ids(&latest).unwrap().entries.len()));
    });
    let latest = latest.limit(50);
    c.bench_function("query: the 50 changed latest of 10,000, their IDs", |b| {
        b.iter(|| black_box(items.ids(&latest).unwrap().entries.len()));
    });
    // A page from the middle (ADR-009): its cost is its items', wherever it starts
    let half = Query::kind("task")
        .order(Order::LastUpdateNewestFirst)
        .limit(5_000);
    let middle = items.ids(&half).unwrap().next.unwrap();
    let page = latest.after(middle);
    c.bench_function("page: 50 of 10,000 from the middle, their IDs", |b| {
        b.iter(|| black_box(items.ids(&page).unwrap().entries.len()));
    });
    c.bench_function("page: 50 of 10,000 from the middle, the items", |b| {
        b.iter(|| black_box(items.list(&page).unwrap().entries.len()));
    });
    c.bench_function("links to one item, 9,999 of them", |b| {
        b.iter(|| {
            black_box(
                items
                    .links(first, Some("depends_on"), Direction::Incoming)
                    .unwrap()
                    .len(),
            )
        });
    });
    c.bench_function("search: two words, 10,000 texts", |b| {
        let query = SearchQuery::new("loro AND page");
        b.iter(|| black_box(items.search(&query).unwrap().entries.len()));
    });
}

/// 10,000 tasks, four in five of them with two labels of 50 (ADR-011)
fn labels(c: &mut Criterion) {
    let db = database(
        &SchemaChange::first().kind(
            "task",
            KindSchema::new()
                .field("labels", FieldType::List)
                .index("labels"),
        ),
    );
    import(
        &db,
        (0..ITEMS).map(|n| {
            let labels = [n % 20, 20 + n % 30].map(|label| format!("label-{label}"));
            let ops: Vec<Value> = labels
                .iter()
                .filter(|_| n % 5 > 0)
                .map(|label| json!({"op": "push", "field": "labels", "value": label}))
                .collect();
            json!({"create": "task", "ops": ops})
        }),
    );
    let items = db.items();
    let one = Query::kind("task").eq("labels", "label-3");
    c.bench_function("labels: the 500 tasks of 10,000 with one, their IDs", |b| {
        b.iter(|| black_box(items.ids(&one).unwrap().entries.len()));
    });
    let none = Query::kind("task").empty("labels");
    c.bench_function(
        "labels: the 2,000 tasks of 10,000 with none, counted",
        |b| {
            b.iter(|| black_box(items.count(&none).unwrap()));
        },
    );
    let by_label = CountQuery::new(Query::kind("task"), "labels");
    c.bench_function("counts: each of 50 labels, of 10,000 tasks", |b| {
        b.iter(|| black_box(items.count_by(&by_label).unwrap().entries.len()));
    });
    let beside_one = CountQuery::new(one, "labels");
    c.bench_function("counts: each label, of the 500 tasks with one", |b| {
        b.iter(|| black_box(items.count_by(&beside_one).unwrap().entries.len()));
    });
}

/// 10,000 tasks by whether they're ready, their priority's rank and their number (ADR-011), with an index declared for it
/// and without
fn ordered(c: &mut Criterion) {
    let keys = || [SortKey::descending("ready"), "rank".into(), "number".into()];
    let kind = KindSchema::new()
        .field("status", FieldType::Scalar)
        .field("rank", FieldType::Scalar)
        .field("number", FieldType::Scalar)
        .index("status")
        .index("rank")
        .index("number")
        .derived("ready", "item.fields.status == 'todo'");
    let indexed = kind.clone().index_by(keys());
    for (name, kind) in [("an index declared", indexed), ("no index declared", kind)] {
        let db = database(&SchemaChange::first().kind("task", kind));
        import(
            &db,
            (0..ITEMS).map(|n| {
                json!({"create": "task", "ops": [
                    {"op": "set", "field": "status", "value": STATUSES[n % STATUSES.len()]},
                    {"op": "set", "field": "rank", "value": n * 31 % 4},
                    {"op": "set", "field": "number", "value": n},
                ]})
            }),
        );
        let items = db.items();
        let all = Query::kind("task").order(Order::by(keys()));
        let middle = items.ids(&all.clone().limit(5_000)).unwrap().next.unwrap();
        let page = all.limit(50).after(middle);
        c.bench_function(
            &format!("ordered: 50 of 10,000 by three fields from the middle, their IDs, {name}"),
            |b| b.iter(|| black_box(items.ids(&page).unwrap().entries.len())),
        );
        let done = page.clone().eq("status", "done");
        c.bench_function(
            &format!("ordered: the same, of the 5,000 done ones, {name}"),
            |b| b.iter(|| black_box(items.ids(&done).unwrap().entries.len())),
        );
        let either = page.any_of([Condition::eq("status", "done"), Condition::eq("rank", 1)]);
        c.bench_function(
            &format!("ordered: the same, of those done or of one rank, {name}"),
            |b| b.iter(|| black_box(items.ids(&either).unwrap().entries.len())),
        );
    }
}

const SPRINT_TASKS: usize = 2_000;

/// What a sprint keeps of its tasks.
#[derive(Clone, Copy)]
enum SprintRules {
    Nothing,
    /// A derived field, by this expression.
    Derived(&'static str),
    /// Counts of its tasks by status, as aggregates (ADR-008).
    Aggregates,
}

/// A sprint of 2,000 tasks, each linked to it unless `linked` is false, and its tasks. Each task derives whether it's
/// done; the sprint keeps `rules`.
fn sprint(linked: bool, rules: SprintRules) -> (Database, Vec<ItemId>) {
    let mut sprint = KindSchema::new().field("name", FieldType::Scalar);
    match rules {
        SprintRules::Nothing => {}
        SprintRules::Derived(expression) => sprint = sprint.derived("summary", expression),
        SprintRules::Aggregates => {
            for status in ["todo", "in_progress", "in_review", "blocked", "done"] {
                let when = format!("item.fields.status == '{status}'");
                sprint = sprint.aggregate(status, Aggregate::count("task", "in").when(when));
            }
        }
    }
    let db = database(
        &SchemaChange::first()
            .kind(
                "task",
                KindSchema::new()
                    .field("status", FieldType::Scalar)
                    .field("title", FieldType::Scalar)
                    .link("in", ["sprint"])
                    .derived("done", "item.fields.status == 'done'"),
            )
            .kind("sprint", sprint),
    );
    let sprint = db
        .items()
        .create(&Kind::new("sprint"), &Change::new().set("name", "4"))
        .unwrap();
    let tasks = import(
        &db,
        (0..SPRINT_TASKS).map(|i| {
            let mut ops = vec![
                json!({"op": "set", "field": "status", "value": STATUSES[i % STATUSES.len()]}),
            ];
            if linked {
                ops.push(json!({"op": "link", "rel": "in", "target": sprint.to_string()}));
            }
            json!({"create": "task", "ops": ops})
        }),
    );
    (db, tasks)
}

fn writes(c: &mut Criterion) {
    let counts_done =
        SprintRules::Derived("size(neighbors.filter(n, n.item.fields.status == 'done'))");
    // (the case, whether the tasks are linked to the sprint, what the sprint keeps, the field each write changes)
    let cases = [
        (
            "no task linked to it",
            false,
            SprintRules::Nothing,
            "status",
        ),
        (
            "the sprint derives nothing",
            true,
            SprintRules::Nothing,
            "status",
        ),
        (
            "the sprint derives from itself",
            true,
            SprintRules::Derived("'Sprint ' + item.fields.name"),
            "status",
        ),
        (
            "the sprint counts its done tasks",
            true,
            counts_done,
            "status",
        ),
        // The sprint doesn't read a task's title, so it isn't derived again (SDB-44)
        (
            "the sprint counts its done tasks",
            true,
            counts_done,
            "title",
        ),
        // Five counts by status, each task's part kept in the index (ADR-008)
        (
            "the sprint keeps five counts as aggregates",
            true,
            SprintRules::Aggregates,
            "status",
        ),
    ];
    for (name, linked, rules, field) in cases {
        let (db, tasks) = sprint(linked, rules);
        let items = db.items();
        // Each write to the next task in turn: one task written over and over would measure its growing history
        let mut next =
            (0..).map(|n: usize| (tasks[n % tasks.len()], (n / tasks.len()).is_multiple_of(2)));
        c.bench_function(
            &format!("a {field} change of a task in a sprint of 2,000: {name}"),
            |b| {
                let read = || {
                    let (task, done) = next.next().unwrap();
                    (version(&db, task), task, done)
                };
                b.iter_batched(
                    read,
                    |(read_at, task, done)| {
                        let value = if done { "done" } else { "todo" };
                        items
                            .update(task, &read_at, &Change::new().set(field, value))
                            .unwrap();
                    },
                    BatchSize::PerIteration,
                );
            },
        );
    }
}

const DAY: i64 = 86_400_000;

/// 10,000 tasks in ten sprints, each done one with a `done` event at its day, grouped by its sprint (SDB-47)
fn events(c: &mut Criterion) {
    let db = database(
        &SchemaChange::first().kind(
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
        ),
    );
    for chunk in 0..ITEMS / 1_000 {
        import(
            &db,
            (0..1_000).map(|i| {
                let n = chunk * 1_000 + i;
                let day = i64::try_from(n % 100).unwrap();
                json!({"create": "task", "ops": [
                    {"op": "set", "field": "status", "value": STATUSES[n % STATUSES.len()]},
                    {"op": "set", "field": "sprint", "value": format!("S{}", n % 10)},
                    {"op": "set", "field": "done_at", "value": day * DAY},
                ]})
            }),
        );
    }
    let events = db.events();
    let day = Width::from_millis(NonZeroU64::new(DAY.unsigned_abs()).unwrap());
    c.bench_function("events: one sprint's done a day, of 5,000 in ten", |b| {
        let query = EventQuery::new().kind("done").group("S3");
        b.iter(|| black_box(events.count(&query, day).unwrap().len()));
    });
    c.bench_function("events: every sprint's done a day, of 5,000", |b| {
        let query = EventQuery::new().kind("done").by_group();
        b.iter(|| black_box(events.count(&query, day).unwrap().len()));
    });
    c.bench_function("events: every done one, of 5,000", |b| {
        let query = EventQuery::new().kind("done");
        b.iter(|| black_box(events.list(&query).unwrap().entries.len()));
    });
    c.bench_function("events: a page of 50 done ones from the middle", |b| {
        let half = u32::try_from(ITEMS / 4).unwrap();
        let query = EventQuery::new().kind("done").newest_first();
        let middle = events.list(&query.clone().limit(half)).unwrap().next;
        let query = query.limit(50).after(middle.unwrap());
        b.iter(|| black_box(events.list(&query).unwrap().entries.len()));
    });
    // What an application did without a group: every event of the kind, grouped by itself
    c.bench_function(
        "events: one sprint's, read whole and grouped by the caller",
        |b| {
            let query = EventQuery::new().kind("done");
            b.iter(|| {
                let mut days = std::collections::BTreeMap::<i64, u64>::new();
                for (_, event) in events.list(&query).unwrap() {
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

/// A read of one item and a write of one, in databases of 1,000 to 30,000 tasks: what every call costs before its own
/// work (bringing the store in line with its record, the sync schedule) doesn't grow with the database (SDB-59)
fn calls(c: &mut Criterion) {
    for size in [1_000, 10_000, 30_000] {
        let db = database(
            &SchemaChange::first()
                .kind("task", KindSchema::new().field("status", FieldType::Scalar)),
        );
        let mut ids = Vec::new();
        for _ in 0..size / 1_000 {
            ids.extend(import(
                &db,
                (0..1_000).map(|_| {
                    json!({"create": "task", "ops": [{"op": "set", "field": "status", "value": "todo"}]})
                }),
            ));
        }
        // Read from the end of the log, whatever the database holds (SDB-83)
        c.bench_function(&format!("the latest cursor, of {size} items"), |b| {
            b.iter(|| black_box(db.cursor().unwrap()));
        });
        let items = db.items();
        let one = [ids[ids.len() / 2]];
        c.bench_function(&format!("a read of one item, of {size}"), |b| {
            b.iter(|| black_box(items.show(&one).unwrap().count()));
        });
        // Each write to the next item in turn: one item written over and over would measure its growing history
        let mut next =
            (0..).map(|n: usize| (ids[n % ids.len()], (n / ids.len()).is_multiple_of(2)));
        c.bench_function(&format!("a write of one item, of {size}"), |b| {
            let read = || {
                let (id, done) = next.next().unwrap();
                (version(&db, id), id, done)
            };
            b.iter_batched(
                read,
                |(read_at, id, done)| {
                    let value = if done { "done" } else { "todo" };
                    items
                        .update(id, &read_at, &Change::new().set("status", value))
                        .unwrap();
                },
                BatchSize::PerIteration,
            );
        });
        // The database's record names every item a deletion set aside, restored or not
        db.delete().unwrap();
        c.bench_function(&format!("a read of one item, of {size} deleted"), |b| {
            b.iter(|| black_box(items.show(&one).unwrap().count()));
        });
        db.restore().unwrap();
        c.bench_function(
            &format!("a read of one item, of {size} deleted and restored"),
            |b| {
                b.iter(|| black_box(items.show(&one).unwrap().count()));
            },
        );
    }
}

/// Reads and a write of items written 10 times each, as a live task is: they cost what new items' do (SDB-81)
fn rewritten(c: &mut Criterion) {
    let db = database(
        &SchemaChange::first().kind("task", KindSchema::new().field("status", FieldType::Scalar)),
    );
    let ids = import(
        &db,
        (0..1_000).map(|_| {
            json!({"create": "task", "ops": [{"op": "set", "field": "status", "value": "todo"}]})
        }),
    );
    for round in 1..10 {
        import(
            &db,
            ids.iter().map(|id| {
                let status = format!("s{round}");
                json!({"update": id, "read_at": version(&db, *id), "ops": [{"op": "set", "field": "status", "value": status}]})
            }),
        );
    }
    let items = db.items();
    let one = [ids[500]];
    c.bench_function("a read of one item, written 10 times", |b| {
        b.iter(|| black_box(items.show(&one).unwrap().count()));
    });
    let page = Query::kind("task").limit(50);
    c.bench_function("page: 50 items, each written 10 times", |b| {
        b.iter(|| black_box(items.list(&page).unwrap().entries.len()));
    });
    let mut n = 0;
    c.bench_function("a write of one item, written 10 times or more", |b| {
        let read = || {
            n += 1;
            let id = ids[n % ids.len()];
            (id, version(&db, id), n)
        };
        b.iter_batched(
            read,
            |(id, read_at, n)| {
                let change = Change::new().set("status", format!("w{}", n % 7));
                items.update(id, &read_at, &change).unwrap();
            },
            BatchSize::PerIteration,
        );
    });
}

/// A write from the version before the latest, merged with it, beside one from the latest (ADR-016)
fn late_writes(c: &mut Criterion) {
    for (name, late) in [("the latest", false), ("the version before", true)] {
        let db = database(
            &SchemaChange::first().kind(
                "task",
                KindSchema::new()
                    .field("status", FieldType::Scalar)
                    .field("owner", FieldType::Scalar),
            ),
        );
        let ids = import(&db, (0..1_000).map(|_| json!({"create": "task"})));
        let items = db.items();
        let mut n = 0;
        c.bench_function(&format!("a write of one item from {name}"), |b| {
            let read = || {
                n += 1;
                let id = ids[n % ids.len()];
                let before = version(&db, id);
                let change = Change::new().set("status", format!("s{n}"));
                let latest = items.update(id, &before, &change).unwrap();
                (id, if late { before } else { latest }, n)
            };
            b.iter_batched(
                read,
                |(id, read_at, n)| {
                    let change = Change::new().set("owner", format!("o{n}"));
                    items.update(id, &read_at, &change).unwrap();
                },
                BatchSize::PerIteration,
            );
        });
    }
}

/// An item's history of 100 to 3,000 revisions: its cost grows with its length, no faster (SDB-65)
fn histories(c: &mut Criterion) {
    for revisions in [100, 1_000, 3_000] {
        let db = database(
            &SchemaChange::first()
                .kind("task", KindSchema::new().field("title", FieldType::Scalar)),
        );
        let items = db.items();
        let id = items
            .create(&Kind::new("task"), &Change::new().set("title", "0"))
            .unwrap();
        // Each with its own message, so no two are one revision
        let mut read_at = version(&db, id);
        for n in 1..revisions {
            let change = Change::new()
                .set("title", format!("title {n}"))
                .message(format!("write {n}"));
            read_at = items.update(id, &read_at, &change).unwrap();
        }
        let read = |query: &HistoryQuery| {
            let history = items.history(id, query).unwrap();
            history.revisions.entries.len()
        };
        let whole = HistoryQuery::new();
        assert_eq!(read(&whole), revisions);
        c.bench_function(
            &format!("the history of an item, {revisions} revisions"),
            |b| b.iter(|| black_box(read(&whole))),
        );
        let latest = HistoryQuery::new().newest_first().limit(20);
        c.bench_function(
            &format!("the latest 20 revisions of an item, of {revisions}"),
            |b| b.iter(|| black_box(read(&latest))),
        );
    }
}

criterion_group!(
    benches,
    queries,
    labels,
    ordered,
    writes,
    events,
    calls,
    rewritten,
    late_writes,
    histories
);
criterion_main!(benches);
