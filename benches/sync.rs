//! Syncs over git with a local bare remote, 1,000 items (design §3.2, S10): `cargo bench --bench sync`. It needs git
//! and works in a folder of its own under the system's temporary folder. A push and the other replica's pull are
//! measured for 1, 20 and 1,000 changed items, and a sync with nothing new. The numbers are for the design; that a
//! sync's cost follows its change is tested in `tests/git_costs.rs`, on what it writes.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use criterion::{BenchmarkId, Criterion, criterion_group, criterion_main};
use sidedb::{Database, GitRepository, Repository, RepositoryOptions, SyncOptions};
use sidedb::{FieldType, ItemId, KindSchema, Query, SchemaChange, Settings, SyncMode};

const ITEMS: usize = 1_000;

/// A folder of the benchmark's own, removed when dropped
struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn git(path: &Path, args: &[&str]) {
    let status = Command::new("git")
        .current_dir(path)
        .args(args)
        .status()
        .unwrap();
    assert!(status.success(), "git {args:?}");
}

/// A clone whose `origin` is `bare`, and its database `bench`, syncing only when the benchmark says
fn replica(dir: &Path, name: &str, bare: &Path) -> Database {
    let clone = dir.join(name);
    std::fs::create_dir_all(&clone).unwrap();
    git(&clone, &["init", "--quiet"]);
    git(&clone, &["remote", "add", "origin", bare.to_str().unwrap()]);
    let repo = GitRepository::open(&RepositoryOptions::new(&clone)).unwrap();
    let db = repo.create("bench").unwrap();
    db.update(&Settings::new().sync(SyncMode::Manual)).unwrap();
    db.schema()
        .update(
            &SchemaChange::first().kind(
                "task",
                KindSchema::new()
                    .field("title", FieldType::Scalar)
                    .field("status", FieldType::Scalar),
            ),
        )
        .unwrap();
    db
}

fn sync(db: &Database) {
    db.sync_with(&SyncOptions::new().now()).unwrap();
}

/// Creates `count` tasks in one transaction; their IDs
fn create(db: &Database, count: usize) -> Vec<ItemId> {
    let lines: String = (0..count)
        .map(|n| {
            let ops =
                serde_json::json!([{"op": "set", "field": "title", "value": format!("Item {n}")}]);
            serde_json::json!({"create": "task", "ops": ops}).to_string() + "\n"
        })
        .collect();
    db.items().import(&mut lines.as_bytes()).unwrap()
}

/// Sets each item's status in one transaction
fn set_status(db: &Database, ids: &[ItemId], status: &str) {
    let items = db.items().show(ids).unwrap();
    let lines: String = items
        .map(|item| {
            let item = item.unwrap();
            let ops = serde_json::json!([{"op": "set", "field": "status", "value": status}]);
            let update =
                serde_json::json!({"update": item.id(), "read_at": item.version(), "ops": ops});
            update.to_string() + "\n"
        })
        .collect();
    db.items().import(&mut lines.as_bytes()).unwrap();
}

fn syncs(c: &mut Criterion) {
    let scratch =
        Scratch(std::env::temp_dir().join(format!("sidedb-bench-{}", std::process::id())));
    let bare = scratch.0.join("remote.git");
    std::fs::create_dir_all(&bare).unwrap();
    git(&bare, &["init", "--quiet", "--bare"]);
    let a = replica(&scratch.0, "a", &bare);
    let b = replica(&scratch.0, "b", &bare);
    let ids = create(&a, ITEMS);
    sync(&a);
    sync(&b);
    // a again, so b's own first push (its schema's record) is behind both
    sync(&a);

    let mut group = c.benchmark_group("a sync of 1,000 items");
    group.sample_size(10);
    let mut round = 0_u64;
    for count in [1, 20, ITEMS] {
        // Each iteration changes `count` items on a (not measured), then measures a's push and b's pull of them
        group.bench_with_input(BenchmarkId::new("push", count), &count, |bench, &count| {
            bench.iter_custom(|iterations| {
                let mut took = Duration::ZERO;
                for _ in 0..iterations {
                    round += 1;
                    set_status(&a, &ids[..count], &format!("s{round}"));
                    let start = Instant::now();
                    sync(&a);
                    took += start.elapsed();
                    sync(&b);
                }
                took
            });
        });
        group.bench_with_input(BenchmarkId::new("pull", count), &count, |bench, &count| {
            bench.iter_custom(|iterations| {
                let mut took = Duration::ZERO;
                for _ in 0..iterations {
                    round += 1;
                    set_status(&a, &ids[..count], &format!("s{round}"));
                    sync(&a);
                    let start = Instant::now();
                    sync(&b);
                    took += start.elapsed();
                }
                took
            });
        });
    }
    group.bench_function("nothing new", |bench| {
        bench.iter(|| sync(&b));
    });
    group.finish();
}

const FIRST: usize = 10_000;

/// A database's first sync (SDB-42): its first push of 10,000 items to an empty remote, and a new clone's first pull
/// of them. Each iteration starts from new replicas and a new remote; only the sync is measured.
fn first_syncs(c: &mut Criterion) {
    let scratch =
        Scratch(std::env::temp_dir().join(format!("sidedb-bench-first-{}", std::process::id())));
    let mut group = c.benchmark_group("a first sync of 10,000 items");
    group.sample_size(10);
    let mut round = 0_u64;
    // A replica holding the items, unsynced, and an empty remote: not measured
    let mut fresh = || {
        round += 1;
        let dir = scratch.0.join(round.to_string());
        let bare = dir.join("remote.git");
        std::fs::create_dir_all(&bare).unwrap();
        git(&bare, &["init", "--quiet", "--bare"]);
        let a = replica(&dir, "a", &bare);
        create(&a, FIRST);
        (dir, bare, a)
    };
    group.bench_function("push", |bench| {
        bench.iter_custom(|iterations| {
            let mut took = Duration::ZERO;
            for _ in 0..iterations {
                let (dir, _, a) = fresh();
                let start = Instant::now();
                sync(&a);
                took += start.elapsed();
                drop(a);
                let _ = std::fs::remove_dir_all(dir);
            }
            took
        });
    });
    group.bench_function("pull into a new clone", |bench| {
        bench.iter_custom(|iterations| {
            let mut took = Duration::ZERO;
            for _ in 0..iterations {
                let (dir, bare, a) = fresh();
                sync(&a);
                let b = replica(&dir, "b", &bare);
                let start = Instant::now();
                sync(&b);
                took += start.elapsed();
                assert_eq!(b.items().count(&Query::kind("task")).unwrap(), FIRST);
                drop((a, b));
                let _ = std::fs::remove_dir_all(dir);
            }
            took
        });
    });
    group.finish();
}

criterion_group!(benches, syncs, first_syncs);
criterion_main!(benches);
