//! What the git integration tests share: clones of a bare remote under the system's temporary folder, and the
//! database `tasks` in each, opened as an application opens it, syncing only when the test asks.

#![allow(dead_code, reason = "each test file uses its own part")]

use std::path::{Path, PathBuf};
use std::process::Command;

use sidedb::{
    Change, Error, FieldType, Item, ItemId, Kind, KindSchema, SchemaChange, Settings, SyncMode,
    SyncReport, Value,
};
use sidedb::{Database, GitRepository, Repository, RepositoryOptions, SyncOptions};

pub const NAME: &str = "tasks";
pub const DATA_REF: &str = "refs/sidedb/db/tasks";

pub fn schema() -> SchemaChange {
    SchemaChange::first().kind(
        "task",
        KindSchema::new()
            .field("title", FieldType::Scalar)
            .field("status", FieldType::Scalar)
            .field("priority", FieldType::Scalar)
            .field("description", FieldType::Text)
            .index("status"),
    )
}

/// Runs git in `dir`, panicking with its stderr when it fails; returns its stdout
pub fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

/// Writes `script` as a program at `path`, from another process: one this process had open for writing could still be open
/// in a process another test starts just then, and Linux runs no file that is ("Text file busy").
pub fn write_program(path: &Path, script: &str) {
    #[cfg(unix)]
    {
        use std::io::Write;
        let mut writer = Command::new("sh")
            .args(["-c", "cat > \"$0\" && chmod 755 \"$0\""])
            .arg(path)
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = writer.stdin.take().unwrap();
        stdin.write_all(script.as_bytes()).unwrap();
        drop(stdin);
        assert!(writer.wait().unwrap().success(), "{}", path.display());
    }
    #[cfg(not(unix))]
    std::fs::write(path, script).unwrap();
}

/// A folder of the test's own, removed when dropped
pub struct Scratch(pub PathBuf);

impl Scratch {
    pub fn new(name: &str) -> Self {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("sidedb-git-{name}-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    pub fn bare(&self, name: &str) -> PathBuf {
        let path = self.0.join(name);
        std::fs::create_dir_all(&path).unwrap();
        git(&path, &["init", "--bare", "--quiet"]);
        path
    }

    /// A repository with no git user, as on a machine that has none: a sync needs none
    pub fn clone_dir(&self, name: &str) -> PathBuf {
        let path = self.0.join(name);
        std::fs::create_dir_all(&path).unwrap();
        git(&path, &["init", "--quiet"]);
        path
    }

    /// A repository with no git user whose `origin` is `remote`, which need not exist
    pub fn clone_of(&self, name: &str, remote: &Path) -> PathBuf {
        let path = self.clone_dir(name);
        git(
            &path,
            &["remote", "add", "origin", remote.to_str().unwrap()],
        );
        path
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The database `name` of the repository at `clone`, made when it has none, syncing only when asked from before
/// its first sync, with the schema of [`schema`].
pub fn open_named(clone: &Path, name: &str) -> Database {
    let db = open_without_schema(clone, name);
    db.schema().update(&schema()).unwrap();
    db
}

/// The database `name` as [`open_named`] opens it, with no schema of its own: one whose first sync has nothing to push.
pub fn open_without_schema(clone: &Path, name: &str) -> Database {
    let repo = GitRepository::open(&RepositoryOptions::new(clone)).unwrap();
    // Made here unless the clone has it: opening one it hasn't asks the remote whether it shares it
    let db = match repo.create(name) {
        Ok(db) => db,
        Err(Error::DatabaseExists(_)) => repo.database(name).unwrap(),
        Err(error) => panic!("{error}"),
    };
    db.update(&Settings::new().sync(SyncMode::Manual)).unwrap();
    db
}

/// The database `tasks` of the repository at `clone`, as [`open_named`] opens it.
pub fn open(clone: &Path) -> Database {
    open_named(clone, NAME)
}

pub fn sync(db: &Database) -> SyncReport {
    db.sync_with(&SyncOptions::new().now()).unwrap().unwrap()
}

pub fn create(db: &Database, change: &Change) -> ItemId {
    db.items().create(&Kind::new("task"), change).unwrap()
}

pub fn update(db: &Database, id: ItemId, change: &Change) {
    let read = item(db, id);
    db.items().update(id, read.version(), change).unwrap();
}

/// Creates a task with each title, all in one transaction; their IDs.
pub fn create_titled(db: &Database, titles: impl IntoIterator<Item = String>) -> Vec<ItemId> {
    let lines = json_lines(titles.into_iter().map(|title| {
        serde_json::json!({"create": "task", "ops": [{"op": "set", "field": "title", "value": title}]})
    }));
    db.items().import(&mut lines.as_bytes()).unwrap()
}

/// Sets `field` of each item to `value`, all in one transaction.
pub fn set_all(db: &Database, ids: &[ItemId], field: &str, value: &str) {
    let lines = json_lines(db.items().show(ids).unwrap().map(|read| {
        let read = read.unwrap();
        serde_json::json!({
            "update": read.id(),
            "read_at": read.version(),
            "ops": [{"op": "set", "field": field, "value": value}],
        })
    }));
    db.items().import(&mut lines.as_bytes()).unwrap();
}

/// The values, a JSON line each, as `Items::import` reads them.
pub fn json_lines(values: impl Iterator<Item = serde_json::Value>) -> String {
    values.map(|value| value.to_string() + "\n").collect()
}

/// The item, which the database holds.
pub fn item(db: &Database, id: ItemId) -> Item {
    db.items().show(&[id]).unwrap().next().unwrap().unwrap()
}

/// Whether the database holds the item.
pub fn holds(db: &Database, id: ItemId) -> bool {
    match db.items().show(&[id]).unwrap().next().unwrap() {
        Ok(_) => true,
        Err(Error::ItemNotFound(_)) => false,
        Err(error) => panic!("{error}"),
    }
}

pub fn field(db: &Database, id: ItemId, name: &str) -> Option<Value> {
    item(db, id).field(name).cloned()
}

/// The commit the remote's data ref names
pub fn remote_head(bare: &Path) -> String {
    git(bare, &["rev-parse", DATA_REF])
}
