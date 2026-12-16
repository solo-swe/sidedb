//! Syncs over git with a local bare remote, 1,000 items (design §3.2, S10): `cargo bench --bench sync`. It needs git
//! and works in a folder of its own under the system's temporary folder. A push and the other replica's pull are
//! measured for 1, 20 and 1,000 changed items, and a sync with nothing new. The numbers are for the design; that a
//! sync's cost follows its change is tested in `tests/git_costs.rs`, on what it writes.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use criterion::{BenchmarkId, Criterion, criterion_group, criterion_main};
use sidedb::{Change, FieldType, GitTransport, ItemId, KindSchema, Schema, Store};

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
    let store = Store::open(dir.join(format!("{name}.sqlite")), schema).unwrap();
    let transport = GitTransport::new(&clone, bare.to_str().unwrap(), "refs/sidedb-bench/data")
        .unwrap()
        .with_author("sidedb bench", "bench@example.invalid");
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

criterion_group!(benches, syncs);
criterion_main!(benches);
