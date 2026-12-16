//! Measures syncs over git, for refreshing the design's numbers (§3.2, S10): a push and a pull of 1,000 new items,
//! then 1, 20 and 1,000 changed, and a sync with nothing new. `cargo run --release --example measure_sync`; it needs
//! git, works in a folder of its own under the system's temporary folder, prints the times and checks nothing. That a
//! sync's cost follows its change is tested in `tests/git_costs.rs`, on what it writes.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use sidedb::{Change, FieldType, GitTransport, ItemId, KindSchema, Schema, Store};

const ITEMS: usize = 1_000;

fn timed<T>(f: impl FnOnce() -> T) -> (T, Duration) {
    let start = Instant::now();
    let value = f();
    (value, start.elapsed())
}

fn git_init(path: &Path, bare: bool) -> std::io::Result<()> {
    std::fs::create_dir_all(path)?;
    let mut command = Command::new("git");
    command.current_dir(path).args(["init", "--quiet"]);
    if bare {
        command.arg("--bare");
    }
    let status = command.status()?;
    if status.success() {
        Ok(())
    } else {
        Err(std::io::Error::other(format!("git init: {status}")))
    }
}

fn replica(
    dir: &Path,
    name: &str,
    bare: &Path,
) -> Result<(Store, GitTransport), Box<dyn std::error::Error>> {
    let schema = Schema::new().kind(
        "task",
        KindSchema::new()
            .field("title", FieldType::Scalar)
            .field("status", FieldType::Scalar),
    );
    let clone = dir.join(name);
    git_init(&clone, false)?;
    let store = Store::open(dir.join(format!("{name}.sqlite")), schema)?;
    let remote = bare.to_str().ok_or("a temporary folder that isn't UTF-8")?;
    let transport = GitTransport::new(&clone, remote, "refs/sidedb-measure/data")?
        .with_author("sidedb measure", "measure@example.invalid");
    Ok((store, transport))
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dir: PathBuf = std::env::temp_dir().join(format!("sidedb-measure-{}", std::process::id()));
    let bare = dir.join("remote.git");
    git_init(&bare, true)?;
    let (mut a, mut to_a) = replica(&dir, "a", &bare)?;
    let (mut b, mut to_b) = replica(&dir, "b", &bare)?;

    let changes: Vec<Change> = (0..ITEMS)
        .map(|n| Change::create("task").set("title", format!("Item {n}")))
        .collect();
    let ids: Vec<ItemId> = a.put_all(changes)?;
    let (_, push) = timed(|| a.sync(&mut to_a));
    let (_, pull) = timed(|| b.sync(&mut to_b));
    println!("{ITEMS} new items: push {push:?}, pull into an empty store {pull:?}");

    for count in [1, 20, ITEMS] {
        let changes: Vec<Change> = ids[..count]
            .iter()
            .map(|id| Change::update(*id).set("status", format!("s{count}")))
            .collect();
        a.put_all(changes)?;
        let (pushed, push) = timed(|| a.sync(&mut to_a));
        let (pulled, pull) = timed(|| b.sync(&mut to_b));
        println!(
            "{count} changed of {ITEMS}: push {push:?} ({} items), pull {pull:?} ({} items)",
            pushed?.pushed.len(),
            pulled?.pulled.len()
        );
    }

    let (_, quiet) = timed(|| b.sync(&mut to_b));
    println!("nothing new: {quiet:?}");
    std::fs::remove_dir_all(dir)?;
    Ok(())
}
