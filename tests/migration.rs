//! Schema versions on a real store file (design §2.6): a file written by version 1 of an application, opened by
//! version 2, is migrated once; and a version 1 process on the same file as a version 2 one writes a migrated item only
//! when version 2 is writable from 1.
//!
//! The second test runs its own binary again as the version 1 process, which reports what its write did on stdout.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use sidedb::{
    Change, DerivedData, FieldType, Hook, Item, ItemId, KindSchema, Neighbor, Query, Schema, Store,
    Value,
};

const WRITER_ENV: &str = "SIDEDB_MIGRATION_WRITER";
const ITEM_ENV: &str = "SIDEDB_MIGRATION_ITEM";
const ITEMS: usize = 300;

fn task(version: u32) -> KindSchema {
    let kind = KindSchema::new()
        .field("title", FieldType::Scalar)
        .field("owner", FieldType::Scalar)
        .index("owner")
        .version(version);
    if version < 2 {
        kind
    } else {
        kind.field("assignee", FieldType::Scalar).index("assignee")
    }
}

/// Version 2's step: `assignee` follows `owner` (it copies: version 1 may still be running)
#[derive(Debug)]
struct CopyOwner {
    calls: Arc<AtomicUsize>,
}

impl Hook for CopyOwner {
    fn version(&self) -> &'static str {
        "1"
    }

    fn derive(&self, _: &Item, _: &[Neighbor]) -> DerivedData {
        DerivedData::new()
    }

    fn migrate(&self, item: &Item, to: u32) -> Option<Change> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let owner = item.field("owner")?;
        let Value::Scalar(scalar) = owner else {
            return None;
        };
        (to == 2 && item.field("assignee") != Some(owner))
            .then(|| Change::update(item.id()).set("assignee", scalar.clone()))
    }
}

fn version_1() -> Schema {
    Schema::new().kind("task", task(1))
}

/// Version 2, writable from 1 or not; and the count of its step's calls
fn version_2(writable_from_1: bool) -> (Schema, Arc<AtomicUsize>) {
    let calls = Arc::new(AtomicUsize::new(0));
    let kind = if writable_from_1 {
        task(2).writable_from(1)
    } else {
        task(2)
    };
    let hook = CopyOwner {
        calls: Arc::clone(&calls),
    };
    (Schema::new().kind("task", kind).hook(hook), calls)
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("sidedb-migration-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// The index's versions, read past the store: its database's name in the folder is sidedb's own, no API, and this
/// test follows it when it changes
fn index_versions(path: &Path) -> Vec<i64> {
    let conn = rusqlite::Connection::open(path.join("0")).unwrap();
    let mut statement = conn.prepare("SELECT version FROM item_index").unwrap();
    statement
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
}

#[test]
fn a_file_version_1_wrote_is_migrated_once_when_version_2_opens_it() {
    let dir = scratch("open");
    let path = dir.join("store");
    {
        let mut store = Store::open(&path, version_1()).unwrap();
        store
            .put_all((0..ITEMS).map(|n| {
                Change::create("task")
                    .set("title", format!("task {n}"))
                    .set("owner", ["ada", "bob"][n % 2])
            }))
            .unwrap();
    }
    assert!(index_versions(&path).iter().all(|v| *v == 1));

    let (schema, calls) = version_2(false);
    let store = Store::open(&path, schema).unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), ITEMS);
    // Every item at version 2, in the new shape, and found through the new index
    let ada = store
        .query(&Query::kind("task").eq("assignee", "ada"))
        .unwrap();
    assert_eq!(ada.len(), ITEMS / 2);
    for id in store.query(&Query::kind("task")).unwrap() {
        let item = store.get(id).unwrap().unwrap();
        assert_eq!(item.schema_version(), 2);
        assert_eq!(item.field("assignee"), item.field("owner"));
    }
    drop(store);
    assert!(index_versions(&path).iter().all(|v| *v == 2));

    // A second open finds nothing to do
    let (schema, calls) = version_2(false);
    drop(Store::open(&path, schema).unwrap());
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    std::fs::remove_dir_all(dir).unwrap();
}

/// The version 1 process: runs only when the test below starts it; writes the item and prints what happened
#[test]
#[ignore = "run by two_processes_at_two_versions_share_one_file, never alone"]
fn version_1_writer() {
    let (Ok(path), Ok(id)) = (std::env::var(WRITER_ENV), std::env::var(ITEM_ENV)) else {
        return;
    };
    let id: ItemId = id.parse().unwrap();
    let mut store = Store::open(&path, version_1()).unwrap();
    // It reads the migrated item, whatever it may write
    assert_eq!(store.get(id).unwrap().unwrap().schema_version(), 2);
    match store.put(Change::update(id).set("owner", "cy")) {
        Ok(_) => println!("written"),
        Err(e) => println!("refused: {e}"),
    }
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
    for writable in [false, true] {
        let dir = scratch(if writable { "writable" } else { "refused" });
        let path = dir.join("store");
        let id = {
            let mut store = Store::open(&path, version_1()).unwrap();
            store
                .put(Change::create("task").set("owner", "ada"))
                .unwrap()
        };
        // Version 2 opens the file, migrates it, and stays open while version 1 writes
        let (schema, _) = version_2(writable);
        let store = Store::open(&path, schema).unwrap();
        let printed = run_version_1(&path, id);
        let item = store.get(id).unwrap().unwrap();
        drop(store);
        if writable {
            assert!(printed.contains("written"), "{printed}");
            assert_eq!(item.field("owner"), Some(&Value::Scalar("cy".into())));
            // A write on the same file is no merge: the open store's steps don't see it yet
            assert_eq!(item.field("assignee"), Some(&Value::Scalar("ada".into())));
            // Version 2's next open runs them again from version 1, which wrote it (design §2.6, SDB-37)
            let (schema, calls) = version_2(writable);
            let store = Store::open(&path, schema).unwrap();
            assert_eq!(calls.load(Ordering::SeqCst), 1);
            let item = store.get(id).unwrap().unwrap();
            assert_eq!(item.field("assignee"), Some(&Value::Scalar("cy".into())));
        } else {
            assert!(
                printed.contains(&format!(
                    "refused: item {id} is a task at version 2, writable from version 2: this application's task is version 1; upgrade it to change the item"
                )),
                "{printed}"
            );
            assert_eq!(item.field("owner"), Some(&Value::Scalar("ada".into())));
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
}
