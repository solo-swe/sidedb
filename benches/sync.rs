//! Syncs over git with a local bare remote, 1,000 items (design §3.2, S10): `cargo bench --bench sync`. It needs git
//! and works in a folder of its own under the system's temporary folder. A push and the other replica's pull are
//! measured for 1, 20 and 1,000 changed items, and a sync with nothing new. The numbers are for the design; that a
//! sync's cost follows its change is tested in `tests/git_costs.rs`, on what it writes.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use criterion::{BenchmarkId, Criterion, criterion_group, criterion_main};
use sidedb::{Change, FieldType, GitTransport, ItemId, KindSchema, Query, Schema, Store};

const ITEMS: usize = 1_000;

/// A folder of the benchmark's own, removed when dropped
struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn git_init(path: &Path, bare: bool) {
    std::fs::create_dir_all(path).unwrap();
    let mut command = Command::new("git");
    command.current_dir(path).args(["init", "--quiet"]);
    if bare {
        command.arg("--bare");
    }
    assert!(command.status().unwrap().success(), "git init");
}

fn replica(dir: &Path, name: &str, bare: &Path) -> (Store, GitTransport) {
    let schema = Schema::new().kind(
        "task",
        KindSchema::new()
            .field("title", FieldType::Scalar)
            .field("status", FieldType::Scalar),
    );
    let clone = dir.join(name);
    git_init(&clone, false);
    let store = Store::open(dir.join(format!("store-{name}")), schema).unwrap();
    let transport =
        GitTransport::new(&clone, bare.to_str().unwrap(), "refs/sidedb-bench/data").unwrap();
    (store, transport)
}

fn syncs(c: &mut Criterion) {
    let scratch =
        Scratch(std::env::temp_dir().join(format!("sidedb-bench-{}", std::process::id())));
    let bare = scratch.0.join("remote.git");
    git_init(&bare, true);
    let (mut a, mut to_a) = replica(&scratch.0, "a", &bare);
    let (mut b, mut to_b) = replica(&scratch.0, "b", &bare);
    let changes: Vec<Change> = (0..ITEMS)
        .map(|n| Change::create("task").set("title", format!("Item {n}")))
        .collect();
    let ids: Vec<ItemId> = a.put_all(changes).unwrap();
    a.sync(&mut to_a).unwrap();
    b.sync(&mut to_b).unwrap();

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
                    let changes: Vec<Change> = ids[..count]
                        .iter()
                        .map(|id| Change::update(*id).set("status", format!("s{round}")))
                        .collect();
                    a.put_all(changes).unwrap();
                    let start = Instant::now();
                    a.sync(&mut to_a).unwrap();
                    took += start.elapsed();
                    b.sync(&mut to_b).unwrap();
                }
                took
            });
        });
        group.bench_with_input(BenchmarkId::new("pull", count), &count, |bench, &count| {
            bench.iter_custom(|iterations| {
                let mut took = Duration::ZERO;
                for _ in 0..iterations {
                    round += 1;
                    let changes: Vec<Change> = ids[..count]
                        .iter()
                        .map(|id| Change::update(*id).set("status", format!("s{round}")))
                        .collect();
                    a.put_all(changes).unwrap();
                    a.sync(&mut to_a).unwrap();
                    let start = Instant::now();
                    b.sync(&mut to_b).unwrap();
                    took += start.elapsed();
                }
                took
            });
        });
    }
    group.bench_function("nothing new", |bench| {
        bench.iter(|| b.sync(&mut to_b).unwrap());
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
        git_init(&bare, true);
        let (mut a, to_a) = replica(&dir, "a", &bare);
        let changes: Vec<Change> = (0..FIRST)
            .map(|n| Change::create("task").set("title", format!("Item {n}")))
            .collect();
        a.put_all(changes).unwrap();
        (dir, bare, a, to_a)
    };
    group.bench_function("push", |bench| {
        bench.iter_custom(|iterations| {
            let mut took = Duration::ZERO;
            for _ in 0..iterations {
                let (dir, _, mut a, mut to_a) = fresh();
                let start = Instant::now();
                a.sync(&mut to_a).unwrap();
                took += start.elapsed();
                drop((a, to_a));
                let _ = std::fs::remove_dir_all(dir);
            }
            took
        });
    });
    group.bench_function("pull into a new clone", |bench| {
        bench.iter_custom(|iterations| {
            let mut took = Duration::ZERO;
            for _ in 0..iterations {
                let (dir, bare, mut a, mut to_a) = fresh();
                a.sync(&mut to_a).unwrap();
                let (mut b, mut to_b) = replica(&dir, "b", &bare);
                let start = Instant::now();
                b.sync(&mut to_b).unwrap();
                took += start.elapsed();
                assert_eq!(b.query(&Query::kind("task")).unwrap().len(), FIRST);
                drop((a, to_a, b, to_b));
                let _ = std::fs::remove_dir_all(dir);
            }
            took
        });
    });
    group.finish();
}

criterion_group!(benches, syncs, first_syncs);
criterion_main!(benches);
