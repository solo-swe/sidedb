//! Schema versions on a real store file (ADR-004): a file version 1 of an application wrote is read by version 2
//! through its lens, without a write; and a version 1 process on the same file as a version 2 one goes on writing, each
//! reading the other's writes at its own version.
//!
//! The second test runs its own binary again as the version 1 process, which reports what it read on stdout.

use std::path::{Path, PathBuf};
use std::process::Command;

use sidedb::{Change, FieldType, ItemId, KindSchema, Lens, Query, Schema, Store, Value};

const WRITER_ENV: &str = "SIDEDB_VERSIONS_WRITER";
const ITEM_ENV: &str = "SIDEDB_VERSIONS_ITEM";
const ITEMS: usize = 100;

fn version_1() -> Schema {
    Schema::new().kind(
        "task",
        KindSchema::new()
            .field("title", FieldType::Scalar)
            .field("owner", FieldType::Scalar)
            .index("owner"),
    )
}

/// Version 2 calls the owner an assignee, and adds a priority
fn version_2() -> Schema {
    version_1().lens(
        Lens::new()
            .rename_field("task", "owner", "assignee")
            .add_field("task", "priority", FieldType::Scalar, Some(4.into())),
    )
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("sidedb-versions-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn scalar(text: &str) -> Value {
    Value::Scalar(text.into())
}

#[test]
fn a_file_version_1_wrote_is_read_at_version_2_and_never_rewritten() {
    let dir = scratch("open");
    let path = dir.join("store");
    let ids = {
        let mut store = Store::open(&path, version_1()).unwrap();
        store
            .put_all((0..ITEMS).map(|n| {
                Change::create("task")
                    .set("title", format!("task {n}"))
                    .set("owner", ["ada", "bob"][n % 2])
            }))
            .unwrap()
    };
    let histories = |store: &Store| -> Vec<usize> {
        ids.iter()
            .map(|id| store.history(*id).unwrap().unwrap().commits.len())
            .collect()
    };

    let store = Store::open(&path, version_2()).unwrap();
    // Every item read at version 2, by its new names, and found through the index by them
    let ada = store
        .query(&Query::kind("task").eq("assignee", "ada"))
        .unwrap();
    assert_eq!(ada.len(), ITEMS / 2);
    for id in &ids {
        let item = store.get(*id).unwrap().unwrap();
        assert_eq!(item.field("owner"), None);
        assert!(item.field("assignee").is_some());
        assert_eq!(item.field("priority"), Some(&Value::Scalar(4.into())));
        assert_eq!(item.schema_version(), version_1().version());
    }
    // Opening wrote no item: each has its one commit still
    assert!(histories(&store).iter().all(|n| *n == 1));
    drop(store);

    // Version 1 opens it again, and reads it as it wrote it
    let store = Store::open(&path, version_1()).unwrap();
    assert_eq!(
        store
            .query(&Query::kind("task").eq("owner", "bob"))
            .unwrap()
            .len(),
        ITEMS / 2
    );
    drop(store);
    std::fs::remove_dir_all(dir).unwrap();
}

/// The version 1 process: runs only when the test below starts it; prints what it reads, writes, and reads again
#[test]
#[ignore = "run by two_processes_at_two_versions_share_one_file, never alone"]
fn version_1_writer() {
    let (Ok(path), Ok(id)) = (std::env::var(WRITER_ENV), std::env::var(ITEM_ENV)) else {
        return;
    };
    let id: ItemId = id.parse().unwrap();
    let mut store = Store::open(&path, version_1()).unwrap();
    let read = store.get(id).unwrap().unwrap();
    println!("read owner {:?}", read.field("owner"));
    store.put(Change::update(id).set("owner", "cy")).unwrap();
    println!("written");
}

/// Starts the version 1 process on `path`, writing `id`; what it printed
fn run_version_1(path: &Path, id: ItemId) -> String {
    let output = Command::new(std::env::current_exe().unwrap())
        .args([
            "version_1_writer",
            "--exact",
            "--ignored",
            "--nocapture",
            "-q",
        ])
        .env(WRITER_ENV, path)
        .env(ITEM_ENV, id.to_string())
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn two_processes_at_two_versions_share_one_file() {
    let dir = scratch("shared");
    let path = dir.join("store");
    let id = {
        let mut store = Store::open(&path, version_1()).unwrap();
        store
            .put(Change::create("task").set("owner", "ada"))
            .unwrap()
    };
    // Version 2 opens the file and writes the item by its own name; version 1 reads that write by its name
    let mut store = Store::open(&path, version_2()).unwrap();
    store
        .put(Change::update(id).set("assignee", "bob"))
        .unwrap();
    let printed = run_version_1(&path, id);
    assert!(
        printed.contains(r#"read owner Some(Scalar(String("bob")))"#),
        "{printed}"
    );
    assert!(printed.contains("written"), "{printed}");
    // And version 2, still open, reads version 1's write at once, by its own name
    let item = store.get(id).unwrap().unwrap();
    assert_eq!(item.field("assignee"), Some(&scalar("cy")));
    assert_eq!(item.schema_version(), version_1().version());
    drop(store);
    // The index follows the version that opens the file
    let store = Store::open(&path, version_2()).unwrap();
    assert_eq!(
        store
            .query(&Query::kind("task").eq("assignee", "cy"))
            .unwrap(),
        [id]
    );
    drop(store);
    std::fs::remove_dir_all(dir).unwrap();
}
