//! Schema versions on a real database file (ADR-004): a database version 1 of an application wrote is read by version
//! 2 through its lens, without a write; and a version 1 process on the same file as a version 2 one goes on writing,
//! each reading the other's writes at its own version.
//!
//! Each version of the application ensures its chain of schema changes (`schema.update`, which changes nothing for a
//! version stored) and works at its own version (`db.at_schema`). The second test runs its own binary again as the
//! version 1 process, which reports what it read on stdout.

use std::path::{Path, PathBuf};
use std::process::Command;

use sidedb::{
    Change, Error, FieldType, HistoryQuery, ItemId, Kind, KindSchema, Lens, Query, SchemaChange,
    Settings, SyncMode, Value, VersionId,
};
use sidedb::{Database, GitRepository, Repository, RepositoryOptions};

const WRITER_ENV: &str = "SIDEDB_VERSIONS_WRITER";
const ITEM_ENV: &str = "SIDEDB_VERSIONS_ITEM";
const ITEMS: usize = 100;
const NAME: &str = "tasks";

fn version_1() -> SchemaChange {
    SchemaChange::first().kind(
        "task",
        KindSchema::new()
            .field("title", FieldType::Scalar)
            .field("owner", FieldType::Scalar)
            .index("owner"),
    )
}

/// Version 2 calls the owner an assignee, and adds a priority
fn version_2(from: VersionId) -> SchemaChange {
    SchemaChange::new(
        Lens::new()
            .rename_field("task", "owner", "assignee")
            .add_field("task", "priority", FieldType::Scalar, Some(4.into())),
    )
    .parent(from)
}

/// The database `tasks` of the clone, made by the first open, syncing only when asked
fn database(clone: &Path) -> Database {
    let repo = GitRepository::open(&RepositoryOptions::new(clone)).unwrap();
    let db = match repo.create(NAME) {
        Ok(db) => db,
        Err(Error::DatabaseExists(_)) => repo.database(NAME).unwrap(),
        Err(error) => panic!("{error}"),
    };
    db.update(&Settings::new().sync(SyncMode::Manual)).unwrap();
    db
}

/// The database as version 1 of the application opens it: its chain ensured, at its own version; and that version
fn open_1(clone: &Path) -> (Database, VersionId) {
    let db = database(clone);
    let v1 = db.schema().update(&version_1()).unwrap();
    (db.at_schema(&v1).unwrap(), v1)
}

/// The database as version 2 opens it: its chain ensured, at its own version, the head
fn open_2(clone: &Path) -> Database {
    let db = database(clone);
    let v1 = db.schema().update(&version_1()).unwrap();
    let v2 = db.schema().update(&version_2(v1)).unwrap();
    db.at_schema(&v2).unwrap()
}

/// A clone of the test's own
fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("sidedb-versions-{name}-{}", std::process::id()));
    let clone = dir.join("clone");
    std::fs::create_dir_all(&clone).unwrap();
    let init = Command::new("git")
        .current_dir(&clone)
        .args(["init", "--quiet"])
        .status()
        .unwrap();
    assert!(init.success());
    clone
}

fn scalar(text: &str) -> Value {
    Value::Scalar(text.into())
}

fn count(db: &Database, query: &Query) -> usize {
    db.items().list(query).unwrap().entries.len()
}

#[test]
fn a_database_version_1_wrote_is_read_at_version_2_and_never_rewritten() {
    let clone = scratch("open");
    let (ids, v1) = {
        let (db, v1) = open_1(&clone);
        let changes: String = (0..ITEMS)
            .map(|n| {
                let owner = ["ada", "bob"][n % 2];
                let ops = serde_json::json!([
                    {"op": "set", "field": "title", "value": format!("task {n}")},
                    {"op": "set", "field": "owner", "value": owner},
                ]);
                serde_json::json!({"create": "task", "ops": ops}).to_string() + "\n"
            })
            .collect();
        (db.items().import(&mut changes.as_bytes()).unwrap(), v1)
    };
    let histories = |db: &Database| -> Vec<usize> {
        ids.iter()
            .map(|id| db.items().history(*id, &HistoryQuery::new()).unwrap())
            .map(|history| history.revisions.entries.len())
            .collect()
    };

    let db = open_2(&clone);
    // Every item read at version 2, by its new names, and found through the index by them
    assert_eq!(
        count(&db, &Query::kind("task").eq("assignee", "ada")),
        ITEMS / 2
    );
    for item in db.items().show(&ids).unwrap() {
        let item = item.unwrap();
        assert_eq!(item.field("owner"), None);
        assert!(item.field("assignee").is_some());
        assert_eq!(item.field("priority"), Some(&Value::Scalar(4.into())));
        assert_eq!(item.schema_version(), Some(&v1));
    }
    // Opening wrote no item: each has its one commit still
    assert!(histories(&db).iter().all(|n| *n == 1));
    drop(db);

    // Version 1 opens it again, and reads it as it wrote it
    let (db, _) = open_1(&clone);
    assert_eq!(
        count(&db, &Query::kind("task").eq("owner", "bob")),
        ITEMS / 2
    );
    drop(db);
    std::fs::remove_dir_all(clone.parent().unwrap()).unwrap();
}

/// The version 1 process: runs only when the test below starts it; prints what it reads, writes, and reads again
#[test]
#[ignore = "run by two_processes_at_two_versions_share_one_file, never alone"]
fn version_1_writer() {
    let (Ok(clone), Ok(id)) = (std::env::var(WRITER_ENV), std::env::var(ITEM_ENV)) else {
        return;
    };
    let id: ItemId = id.parse().unwrap();
    let (db, _) = open_1(Path::new(&clone));
    let read = db.items().show(&[id]).unwrap().next().unwrap().unwrap();
    println!("read owner {:?}", read.field("owner"));
    db.items()
        .update(id, read.version(), &Change::new().set("owner", "cy"))
        .unwrap();
    println!("written");
}

/// Starts the version 1 process on `clone`, writing `id`; what it printed
fn run_version_1(clone: &Path, id: ItemId) -> String {
    let output = Command::new(std::env::current_exe().unwrap())
        .args([
            "version_1_writer",
            "--exact",
            "--ignored",
            "--nocapture",
            "-q",
        ])
        .env(WRITER_ENV, clone)
        .env(ITEM_ENV, id.to_string())
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn two_processes_at_two_versions_share_one_file() {
    let clone = scratch("shared");
    let (id, v1) = {
        let (db, v1) = open_1(&clone);
        let id = db
            .items()
            .create(&Kind::new("task"), &Change::new().set("owner", "ada"))
            .unwrap();
        (id, v1)
    };
    // Version 2 opens the database and writes the item by its own name; version 1 reads that write by its name
    let db = open_2(&clone);
    let read = db.items().show(&[id]).unwrap().next().unwrap().unwrap();
    db.items()
        .update(id, read.version(), &Change::new().set("assignee", "bob"))
        .unwrap();
    let printed = run_version_1(&clone, id);
    assert!(
        printed.contains(r#"read owner Some(Scalar(String("bob")))"#),
        "{printed}"
    );
    assert!(printed.contains("written"), "{printed}");
    // And version 2, still open, reads version 1's write at once, by its own name
    let item = db.items().show(&[id]).unwrap().next().unwrap().unwrap();
    assert_eq!(item.field("assignee"), Some(&scalar("cy")));
    assert_eq!(item.schema_version(), Some(&v1));
    drop(db);
    // The index follows the version that opens the database
    let db = open_2(&clone);
    let found: Vec<ItemId> = db
        .items()
        .list(&Query::kind("task").eq("assignee", "cy"))
        .unwrap()
        .into_iter()
        .map(|item| item.id())
        .collect();
    assert_eq!(found, [id]);
    drop(db);
    std::fs::remove_dir_all(clone.parent().unwrap()).unwrap();
}
