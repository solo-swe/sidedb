//! The `sidedb` binary on real git, run as a user runs it (ADR-006): clones whose application opened a database by name
//! and synced it through a bare remote, then read, written, logged, deleted, restored and synced from the command. Every
//! command works on the clone's copy, which syncs when a sync is due, inside the library, unless it is manual.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::Value as Json;
use sidedb::{
    Change, Error, FieldType, ItemId, Kind, KindSchema, Query, Scalar, SchemaChange, Settings,
    SyncMode, Value,
};
use sidedb::{Database, GitRepository, Repository, RepositoryOptions, SyncOptions};

const NAME: &str = "tasks";
const DATA_REF: &str = "refs/sidedb/db/tasks";

fn sidedb(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_sidedb"))
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap()
}

/// Runs the command, which must succeed; its stdout.
fn ok(dir: &Path, args: &[&str]) -> String {
    let output = sidedb(dir, args);
    assert!(output.status.success(), "{args:?}: {}", stderr(&output));
    stdout(&output)
}

/// Runs the command, which must fail with exit code 1; its stderr.
fn fails(dir: &Path, args: &[&str]) -> String {
    let output = sidedb(dir, args);
    assert_eq!(
        output.status.code(),
        Some(1),
        "{args:?}: {}",
        stdout(&output)
    );
    stderr(&output)
}

fn stdout(output: &Output) -> String {
    String::from_utf8(output.stdout.clone()).unwrap()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// Runs git in `dir`, panicking with its stderr when it fails; returns its stdout.
fn git(dir: &Path, args: &[&str]) -> String {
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

/// A folder of the test's own, removed when dropped: a bare remote and the clones of it.
struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("sidedb-cli-{name}-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(dir.join("remote.git")).unwrap();
        git(&dir.join("remote.git"), &["init", "--bare", "--quiet"]);
        Self(dir)
    }

    fn remote(&self) -> PathBuf {
        self.0.join("remote.git")
    }

    /// A clone with the remote as `origin`.
    fn clone_dir(&self, name: &str) -> PathBuf {
        let path = self.solo_dir(name);
        git(
            &path,
            &["remote", "add", "origin", self.remote().to_str().unwrap()],
        );
        path
    }

    /// A repository with no remote, with a git user of its own: the command records it as the author of each item it
    /// writes.
    fn solo_dir(&self, name: &str) -> PathBuf {
        let path = self.0.join(name);
        std::fs::create_dir_all(&path).unwrap();
        git(&path, &["init", "--quiet"]);
        git(&path, &["config", "user.name", "Ada"]);
        git(&path, &["config", "user.email", "ada@example.com"]);
        path
    }

    /// A file of the test's own, holding `text`; its path as text.
    fn file(&self, name: &str, text: &str) -> String {
        let path = self.0.join(name);
        std::fs::write(&path, text).unwrap();
        path.to_str().unwrap().to_owned()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The commit the remote's ref for the database names, empty when it has none.
fn remote_head(scratch: &Scratch) -> String {
    git(
        &scratch.remote(),
        &["for-each-ref", "--format=%(objectname)", DATA_REF],
    )
}

fn task_schema() -> SchemaChange {
    SchemaChange::first().kind("task", KindSchema::new().field("title", FieldType::Scalar))
}

/// The database `name` of a clone, made when the clone has none.
fn open(clone: &Path, name: &str) -> Database {
    let repo = GitRepository::open(&RepositoryOptions::new(clone)).unwrap();
    match repo.database(name) {
        Ok(db) => db,
        Err(Error::DatabaseNotFound(_)) => repo.create(name).unwrap(),
        Err(error) => panic!("{error}"),
    }
}

/// The application in a clone: its database `name`, with its schema.
fn app(clone: &Path, name: &str) -> Database {
    let db = open(clone, name);
    db.schema().update(&task_schema()).unwrap();
    db
}

/// The application's database `name`, syncing only when asked from before its first sync: what it writes stays in
/// the clone.
fn manual(clone: &Path, name: &str) -> Database {
    let db = open(clone, name);
    db.update(&Settings::new().sync(SyncMode::Manual)).unwrap();
    db.schema().update(&task_schema()).unwrap();
    db
}

/// Adds tasks with these titles to `db`; their IDs.
fn add(db: &Database, titles: &[&str]) -> Vec<ItemId> {
    titles
        .iter()
        .map(|title| {
            db.items()
                .create(&Kind::new("task"), &Change::new().set("title", *title))
                .unwrap()
        })
        .collect()
}

fn rename(db: &Database, id: ItemId, title: &str) {
    let read = db.items().show(&[id]).unwrap().next().unwrap().unwrap();
    db.items()
        .update(id, read.version(), &Change::new().set("title", title))
        .unwrap();
}

/// The version `item show` gives the item of the database `tasks`.
fn version(clone: &Path, id: &str) -> String {
    let shown = ok(clone, &["item", "show", "--db", NAME, "--json", id]);
    json_lines(&shown)[0]["version"]
        .as_str()
        .unwrap()
        .to_owned()
}

/// `item update` of the item as it is now, in the database `tasks`; what it prints.
fn update(clone: &Path, id: &str, flags: &[&str]) -> String {
    let read_at = version(clone, id);
    let update = ["item", "update", "--db", NAME, id, "--read-at", &read_at];
    ok(clone, &[&update[..], flags].concat())
}

/// The application's sync of the database `name`, through the clone's `origin`, with `message`.
fn sync(clone: &Path, name: &str, message: &str) -> Database {
    let db = app(clone, name);
    db.sync_with(&SyncOptions::new().now().message(message))
        .unwrap();
    db
}

fn titles_in(db: &Database) -> Vec<String> {
    let mut titles: Vec<String> = db
        .items()
        .list(&Query::kind("task"))
        .unwrap()
        .into_iter()
        .filter_map(|item| match item.field("title") {
            Some(Value::Scalar(Scalar::String(title))) => Some(title.clone()),
            _ => None,
        })
        .collect();
    titles.sort();
    titles
}

/// Each line's JSON.
fn json_lines(out: &str) -> Vec<Json> {
    out.lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

/// The IDs of the items an `item list --json` printed, in its order.
fn ids(out: &str) -> Vec<ItemId> {
    json_lines(out)
        .iter()
        .map(|item| item["id"].as_str().unwrap().parse().unwrap())
        .collect()
}

/// The title of each item an `item list --json` printed, in its order.
fn titles(out: &str) -> Vec<String> {
    json_lines(out)
        .iter()
        .map(|item| item["fields"]["title"].as_str().unwrap().to_owned())
        .collect()
}

#[test]
fn items_are_read_from_the_clones_own_copy_a_line_or_a_json_object_each() {
    let scratch = Scratch::new("read");
    let clone = scratch.clone_dir("clone");
    let ids_written = add(&manual(&clone, NAME), &["First", "Second\ttab"]);
    let refs_before = git(&clone, &["for-each-ref"]);

    let json = ok(&clone, &["item", "list", "--db", NAME, "--json"]);
    assert_eq!(ids(&json), ids_written);
    assert_eq!(titles(&json), ["First", "Second\ttab"]);
    let first = &json_lines(&json)[0];
    assert_eq!(first["created_by"]["email"], "ada@example.com");
    assert_eq!(first["derived"], serde_json::json!({}));
    // A line each: the ID, the kind, the scalars, a tab in a value escaped
    assert_eq!(
        ok(&clone, &["item", "list", "--db", NAME]),
        format!(
            "{}\ttask\ttitle=\"First\"\n{}\ttask\ttitle=\"Second\\ttab\"\n",
            ids_written[0], ids_written[1]
        )
    );
    // Shown in full, in the order named
    let shown = ok(
        &clone,
        &[
            "item",
            "show",
            "--db",
            NAME,
            &ids_written[1].to_string(),
            &ids_written[0].to_string(),
        ],
    );
    let starts: Vec<&str> = shown.lines().filter(|l| l.starts_with("id: ")).collect();
    assert_eq!(
        starts,
        [
            format!("id: {}", ids_written[1]),
            format!("id: {}", ids_written[0])
        ]
    );
    assert!(shown.contains("\ncreated: "), "{shown}");
    // An ID the database doesn't hold fails, naming it
    let missing = "0190f0e0-1111-7000-8000-000000000001";
    assert_eq!(
        fails(&clone, &["item", "show", "--db", NAME, missing]),
        format!("Error: no item {missing}\n")
    );
    // Run from elsewhere, with --repo
    let elsewhere = ok(
        &scratch.0,
        &[
            "--repo",
            clone.to_str().unwrap(),
            "item",
            "list",
            "--db",
            NAME,
            "--json",
        ],
    );
    assert_eq!(ids(&elsewhere), ids_written);

    // A manual database's reads push nothing; the working tree is never touched
    assert_eq!(git(&clone, &["for-each-ref"]), refs_before);
    assert_eq!(git(&scratch.remote(), &["for-each-ref"]), "");
    assert_eq!(git(&clone, &["status", "--porcelain", "--ignored"]), "");
}

#[test]
fn a_database_is_named_with_db_or_the_clones_default_and_never_guessed() {
    let scratch = Scratch::new("default");
    let solo = scratch.solo_dir("solo");
    add(&app(&solo, NAME), &["A"]);
    let notes = add(&app(&solo, "notes"), &["B", "C"]);
    let unnamed = "Error: name a database, or set a default one (sidedb db set-default <name>)\n";
    assert_eq!(fails(&solo, &["item", "list"]), unnamed);
    assert_eq!(
        fails(&solo, &["item", "list", "--db", "ghost"]),
        "Error: no database ghost in this repository\n"
    );

    ok(&solo, &["db", "set-default", "notes"]);
    assert_eq!(ok(&solo, &["db", "show-default"]), "notes\n");
    assert_eq!(ids(&ok(&solo, &["item", "list", "--json"])), notes);
    assert_eq!(
        fails(&solo, &["db", "set-default", "ghost"]),
        "Error: no database ghost in this repository\n"
    );
    ok(&solo, &["db", "clear-default"]);
    assert_eq!(ok(&solo, &["db", "show-default"]), "no default database\n");
    assert_eq!(ok(&solo, &["db", "show-default", "--json"]), "null\n");
    assert_eq!(fails(&solo, &["item", "list"]), unnamed);

    // Deleting the default database clears it
    ok(&solo, &["db", "set-default", NAME]);
    assert_eq!(
        ok(&solo, &["db", "delete"]),
        "deleted: 1 item(s) set aside; db restore brings them back\n"
    );
    assert_eq!(ok(&solo, &["db", "show-default"]), "no default database\n");
    assert_eq!(ok(&solo, &["db", "list"]), "notes\t2 items\n");
}

/// A database three syncs of one clone wrote, and a second clone that synced it once at the end.
struct SyncedHistory {
    /// Removes the folders when dropped: a test binds it, so they last until the test ends.
    scratch: Scratch,
    writer: PathBuf,
    reader: PathBuf,
    /// The ref's commits, newest first.
    commits: Vec<String>,
    /// The titles of the second sync's items, in ID order.
    at_second: Vec<&'static str>,
}

const IDENTITY: [&str; 4] = ["-c", "user.name=Ada", "-c", "user.email=ada@example.com"];

/// Three syncs: an item, A1; a second, B1, and the first renamed A2; the second renamed B2.
fn synced_history(name: &str) -> SyncedHistory {
    let scratch = Scratch::new(name);
    let writer = scratch.clone_dir("writer");
    let db = manual(&writer, NAME);
    let a = add(&db, &["A1"])[0];
    db.sync_with(&SyncOptions::new().now().message("first sync"))
        .unwrap();
    let b = add(&db, &["B1"])[0];
    rename(&db, a, "A2");
    db.sync_with(&SyncOptions::new().now().message("second sync"))
        .unwrap();
    rename(&db, b, "B2");
    db.sync_with(&SyncOptions::new().now().message("third sync"))
        .unwrap();
    drop(db);
    let commits: Vec<String> = git(&scratch.remote(), &["rev-list", DATA_REF])
        .lines()
        .map(str::to_owned)
        .collect();
    assert_eq!(commits.len(), 3, "a commit per sync");
    let mut at_second = [(a, "A2"), (b, "B1")];
    at_second.sort();
    let reader = scratch.clone_dir("reader");
    sync(&reader, NAME, "reader's sync");
    SyncedHistory {
        scratch,
        writer,
        reader,
        commits,
        at_second: at_second.iter().map(|(_, title)| *title).collect(),
    }
}

#[test]
fn the_log_lists_each_sync_newest_first_and_at_reads_one_or_a_tag_as_it_was() {
    let SyncedHistory {
        scratch: _scratch,
        writer,
        reader,
        commits,
        at_second,
    } = synced_history("log");
    let (first, second) = (commits[2].as_str(), commits[1].as_str());
    let lines: Vec<Vec<String>> = ok(&reader, &["log", "--db", NAME])
        .lines()
        .map(|line| line.split('\t').map(str::to_owned).collect())
        .collect();
    let summary: Vec<(&str, &str, &str, &str)> = lines
        .iter()
        .map(|l| (l[0].as_str(), l[2].as_str(), l[3].as_str(), l[4].as_str()))
        .collect();
    assert_eq!(
        summary,
        [
            (
                commits[0].as_str(),
                "Ada <ada@example.com>",
                "1 item",
                "third sync"
            ),
            (second, "Ada <ada@example.com>", "2 items", "second sync"),
            (first, "Ada <ada@example.com>", "1 item", "first sync"),
        ]
    );
    assert!(lines[0][1].ends_with(" UTC"), "{:?}", lines[0]);
    // A page at a time: where the rest starts comes last
    let limited = ok(&reader, &["log", "--db", NAME, "--limit", "2"]);
    let limited: Vec<&str> = limited.lines().collect();
    assert_eq!(limited.len(), 3, "{limited:?}");
    let next = limited[2].strip_prefix("next\t").unwrap();
    let json = json_lines(&ok(
        &reader,
        &["log", "--db", NAME, "--limit", "2", "--json"],
    ));
    assert_eq!(json[2], serde_json::json!({ "next": next }));
    let rest = ok(&reader, &["log", "--db", NAME, "--after", next]);
    assert!(rest.starts_with(first), "{rest}");
    assert_eq!(rest.lines().count(), 1, "{rest}");

    // At a commit, by its full ID and abbreviated: the items as they were then
    for (rev, want) in [(first, vec!["A1"]), (&second[..10], at_second.clone())] {
        let out = ok(
            &reader,
            &["item", "list", "--db", NAME, "--json", "--at", rev],
        );
        assert_eq!(titles(&out), want, "{rev}");
    }
    // At a tag in the clone, lightweight and annotated
    git(&writer, &["tag", "v1", first]);
    git(
        &writer,
        &[
            &IDENTITY[..],
            &["tag", "-a", "-m", "before the rename", "v2", second],
        ]
        .concat(),
    );
    for (tag, want) in [("v1", vec!["A1"]), ("v2", at_second)] {
        let out = ok(
            &writer,
            &["item", "list", "--db", NAME, "--json", "--at", tag],
        );
        assert_eq!(titles(&out), want, "{tag}");
    }
    // Set back to the first sync, as a change of its own: A2 back to A1, B created since, deleted
    let reverted = ok(&writer, &["db", "revert", "--db", NAME, "--to", "v1"]);
    assert_eq!(reverted, "1 item set back; 1 item deleted, created since\n");
    assert_eq!(titles_in(&app(&writer, NAME)), ["A1"]);
}

#[test]
fn at_refuses_what_isnt_the_databases_past() {
    let SyncedHistory {
        scratch: _scratch,
        writer,
        ..
    } = synced_history("at-refused");
    // An unknown tag or commit, a commit outside the history, a tag on a tree that isn't a database, and a name git
    // refuses
    let empty_tree = git(&writer, &["hash-object", "-t", "tree", "-w", "--stdin"]);
    let not_a_database = git(
        &writer,
        &[
            &IDENTITY[..],
            &["commit-tree", "-m", "no store", &empty_tree],
        ]
        .concat(),
    );
    git(&writer, &["tag", "no-store", &not_a_database]);
    let cases = [
        ("v9", "v9: no such sync or tag".to_owned()),
        ("abcdef12", "abcdef12: no such sync or tag".to_owned()),
        (
            "no-store",
            "no-store: its tree holds no sidedb store (store.json)".to_owned(),
        ),
        (
            not_a_database.as_str(),
            format!("{not_a_database}: the revision isn't in {DATA_REF}'s history"),
        ),
        (
            "v1^{tree}",
            "v1^{tree}: neither a sync's ID nor a valid tag name".to_owned(),
        ),
        // A valid tag name to git, which only ever sees it as `refs/tags/--upload-pack=x`, never as an option
        (
            "--upload-pack=x",
            "--upload-pack=x: no such sync or tag".to_owned(),
        ),
    ];
    for (rev, why) in cases {
        // `--at=`, so a value that starts with `--` is the value
        let output = sidedb(
            &writer,
            &["item", "list", "--db", NAME, &format!("--at={rev}")],
        );
        assert_eq!(output.status.code(), Some(1), "{rev}");
        assert_eq!(stderr(&output), format!("Error: {why}\n"), "{rev}");
        assert_eq!(stdout(&output), "", "{rev}");
    }
}

#[test]
fn a_folder_that_isnt_a_clone_fails_with_gits_message() {
    let scratch = Scratch::new("fails");
    for args in [
        &["db", "list"][..],
        &["db", "delete", "--db", NAME],
        &["item", "list", "--db", NAME],
        &["log", "--db", NAME],
    ] {
        let said = fails(&scratch.0, args);
        assert!(said.contains("not a git repository"), "{args:?}: {said}");
    }
}

#[test]
fn a_database_is_listed_deleted_and_restored_by_name_and_sync_carries_both() {
    let scratch = Scratch::new("delete");
    let (a, b) = (scratch.clone_dir("a"), scratch.clone_dir("b"));
    add(&manual(&a, NAME), &["one", "two"]);
    sync(&a, NAME, "sync");
    sync(&b, NAME, "sync");
    for clone in [&a, &b] {
        ok(clone, &["db", "update", "--db", NAME, "--sync", "manual"]);
    }
    assert_eq!(ok(&a, &["db", "list"]), "tasks\t2 items\n");

    assert_eq!(
        ok(&a, &["db", "delete", "--db", NAME]),
        "deleted: 2 item(s) set aside; db restore brings them back\n"
    );
    // Deleted: listed only when asked for
    assert_eq!(ok(&a, &["db", "list"]), "");
    assert_eq!(
        ok(&a, &["db", "list", "--include-deleted"]),
        "tasks\tdeleted\t2 items to restore\n"
    );
    assert_eq!(
        fails(&a, &["db", "delete", "--db", NAME]),
        "Error: database tasks is deleted already: restore it, or write to it\n"
    );

    // Its next sync deletes it in the other clone too
    ok(&a, &["sync", "--db", NAME]);
    ok(&b, &["sync"]);
    assert_eq!(
        ok(&b, &["db", "list", "--include-deleted"]),
        "tasks\tdeleted\t2 items to restore\n"
    );

    // Restored from the other clone, and back in both after their syncs
    assert_eq!(
        ok(&b, &["db", "restore", "--db", NAME]),
        "restored: 2 item(s) back\n"
    );
    assert_eq!(ok(&b, &["db", "list"]), "tasks\t2 items\n");
    ok(&b, &["sync"]);
    ok(&a, &["sync"]);
    assert_eq!(titles_in(&app(&a, NAME)), ["one", "two"]);
    assert_eq!(
        fails(&b, &["db", "restore", "--db", NAME]),
        "Error: database tasks isn't deleted: there is nothing to restore\n"
    );
    assert_eq!(
        fails(&b, &["db", "delete", "--db", "ghost"]),
        "Error: no database ghost in this repository\n"
    );
    // The working tree never saw any of it
    assert_eq!(git(&a, &["status", "--porcelain", "--ignored"]), "");
}

#[test]
fn a_schema_version_the_command_adds_syncs_and_each_reader_reads_at_its_own() {
    let scratch = Scratch::new("schema");
    let (a, b) = (scratch.clone_dir("a"), scratch.clone_dir("b"));
    add(&manual(&a, NAME), &["one"]);
    sync(&a, NAME, "sync");
    sync(&b, NAME, "sync");
    let v1 = ok(&a, &["schema", "list", "--db", NAME]);
    let v1 = v1.split('\t').next().unwrap().to_owned();
    let file = scratch.file(
        "rename.json",
        r#"{"lens": [{"op": "rename_field", "kind": "task", "from": "title", "to": "name"}]}"#,
    );

    let v2 = ok(&a, &["schema", "update", "--db", NAME, &file]);
    assert_eq!(v2.trim().len(), 32, "{v2}");
    assert_eq!(
        ok(&a, &["schema", "list", "--db", NAME]),
        format!("{v1}\tfirst\n{}\tfrom {v1}\thead\n", v2.trim())
    );
    // The database reads at the new version; a reader at its own reads the old names
    let json = ok(&a, &["item", "list", "--db", NAME, "--json"]);
    assert_eq!(
        json_lines(&json)[0]["fields"],
        serde_json::json!({"name": "one"})
    );
    let old = ok(
        &a,
        &[
            "item",
            "list",
            "--db",
            NAME,
            "--json",
            "--schema-version",
            &v1,
        ],
    );
    assert_eq!(titles(&old), ["one"]);
    let shown = ok(&a, &["schema", "show", "--db", NAME, "--version", &v1]);
    assert!(shown.contains("\"title\": \"scalar\""), "{shown}");
    // Its next sync shares it
    ok(&a, &["sync", "--db", NAME]);
    ok(&b, &["sync", "--db", NAME]);
    let json = ok(&b, &["item", "list", "--db", NAME, "--json"]);
    assert_eq!(
        json_lines(&json)[0]["fields"],
        serde_json::json!({"name": "one"})
    );

    // The same lens again starts from the new version, which has no title
    assert!(fails(&b, &["schema", "update", "--db", NAME, &file]).starts_with("Error: "));
    let missing = fails(&b, &["schema", "update", "--db", NAME, "missing.json"]);
    assert!(missing.starts_with("Error: "), "{missing}");
    let empty = scratch.file("empty.json", "{}");
    let malformed = fails(&b, &["schema", "update", "--db", NAME, &empty]);
    assert!(
        malformed.contains("a schema change is either kinds, or a lens"),
        "{malformed}"
    );
    assert_eq!(git(&a, &["status", "--porcelain", "--ignored"]), "");
}

#[test]
fn derived_fields_and_events_the_command_adds_are_derived_by_every_clone() {
    let scratch = Scratch::new("derive");
    let (a, b) = (scratch.clone_dir("a"), scratch.clone_dir("b"));
    let ids = add(&manual(&a, NAME), &["one", "three"]);
    // A bad expression is refused, saying which and why, and nothing is written
    let bad = scratch.file(
        "bad.json",
        r#"{"lens": [{"op": "derive", "kind": "task", "field": "length", "expression": "size(item.fields.title"}]}"#,
    );
    let refused = fails(&a, &["schema", "update", "--db", NAME, &bad]);
    assert!(
        refused.contains("the lens's operation 0 is refused: length: "),
        "{refused}"
    );

    let file = scratch.file(
        "derive.json",
        r#"{"lens": [
            {"op": "derive", "kind": "task", "field": "length", "expression": "size(item.fields.title)"},
            {"op": "add_event", "kind": "task", "event": "named", "when": "true", "time": "size(item.fields.title) * 86400000", "subject": "item.fields.title"}
        ]}"#,
    );
    ok(&a, &["schema", "update", "--db", NAME, &file]);
    ok(&a, &["sync", "--db", NAME]);
    sync(&b, NAME, "sync");
    // In the other clone: with each item, and as events
    let shown = ok(
        &b,
        &["item", "show", "--db", NAME, "--json", &ids[0].to_string()],
    );
    assert_eq!(
        json_lines(&shown)[0]["derived"],
        serde_json::json!({"length": 3})
    );
    assert_eq!(
        ok(&b, &["event", "list", "--db", NAME]),
        format!(
            "{}\t1970-01-04 00:00:00 UTC\tnamed\t-\t-\tone\n{}\t1970-01-06 00:00:00 UTC\tnamed\t-\t-\tthree\n",
            ids[0], ids[1]
        )
    );
    assert_eq!(
        ok(
            &b,
            &[
                "event",
                "count",
                "--db",
                NAME,
                "--width",
                "2d",
                "--from",
                "1970-01-05"
            ]
        ),
        "1970-01-05 00:00:00 UTC\t1\n"
    );

    // One of them, the newest first, and the one after it
    let list = |flags: &[&str]| {
        let list = ["event", "list", "--db", NAME, "--newest-first"];
        ok(&b, &[&list[..], &["--limit", "1"], flags].concat())
    };
    let first = list(&[]);
    let (event, next) = first.trim_end().split_once("\nnext\t").unwrap();
    assert_eq!(
        event,
        format!("{}\t1970-01-06 00:00:00 UTC\tnamed\t-\t-\tthree", ids[1])
    );
    assert_eq!(
        list(&["--after", next]),
        format!("{}\t1970-01-04 00:00:00 UTC\tnamed\t-\t-\tone\n", ids[0])
    );
    let json = json_lines(&list(&["--json"]));
    assert_eq!(json.len(), 2);
    assert_eq!(json[0]["item"], ids[1].to_string());
    assert_eq!(json[0]["event"]["subject"], "three");
    assert_eq!(json[1], serde_json::json!({ "next": next }));
}

#[test]
fn sync_shares_a_database_between_clones_and_a_write_is_pushed_before_the_command_exits() {
    let scratch = Scratch::new("sync");
    let (a, b) = (scratch.clone_dir("a"), scratch.clone_dir("b"));
    add(&manual(&a, NAME), &["one", "two"]);

    // Pushed by name; then taken by a clone that never had it, by syncing every database
    assert_eq!(
        ok(&a, &["sync", "--db", NAME, "--message", "from a"]),
        "synced: 0 items in, 2 items out\n"
    );
    assert_eq!(
        git(&scratch.remote(), &["log", "-1", "--format=%s", DATA_REF]),
        "from a"
    );
    assert_eq!(ok(&b, &["db", "list"]), "tasks\tshared, not synced yet\n");
    assert_eq!(ok(&b, &["sync"]), "synced tasks: 2 items in, 0 items out\n");
    assert_eq!(ok(&b, &["db", "list"]), "tasks\t2 items\n");
    // A write on a scheduled database is pushed before the command exits
    let before = remote_head(&scratch);
    ok(
        &b,
        &[
            "item",
            "create",
            "task",
            "--db",
            NAME,
            "--set",
            "title=three",
        ],
    );
    assert_ne!(remote_head(&scratch), before);
    assert_eq!(ok(&a, &["sync"]), "synced tasks: 1 item in, 0 items out\n");
    assert_eq!(titles_in(&app(&a, NAME)), ["one", "three", "two"]);
    let json = json_lines(&ok(&a, &["sync", "--json"]));
    assert_eq!(json[0]["name"], "tasks");
    assert_eq!(json[0]["report"]["pulled"], serde_json::json!([]));
    assert_eq!(git(&a, &["status", "--porcelain", "--ignored"]), "");
}

#[test]
fn each_clone_writes_as_its_git_user_and_history_shows_who_changed_what() {
    let scratch = Scratch::new("history");
    let (a, b) = (scratch.clone_dir("a"), scratch.clone_dir("b"));
    git(&b, &["config", "user.name", "Bob"]);
    git(&b, &["config", "user.email", "bob@example.com"]);
    let id = add(&manual(&a, NAME), &["one"])[0];
    ok(&a, &["sync", "--db", NAME]);
    ok(&b, &["sync", "--db", NAME]);
    // Bob's clone keeps his email out of the database
    let shown = ok(
        &b,
        &[
            "db",
            "update",
            "--db",
            NAME,
            "--sync",
            "manual",
            "--author-mode",
            "name-only",
        ],
    );
    assert!(
        shown.contains("\nauthor mode: writes record the author's name only\n"),
        "{shown}"
    );
    update(
        &b,
        &id.to_string(),
        &[
            "--set",
            "title=one, renamed",
            "--message",
            "rename\u{1b}[2J it",
        ],
    );
    ok(&b, &["sync", "--db", NAME]);
    ok(&a, &["sync", "--db", NAME]);

    // Each clone reads the same: Ada created it, Bob changed it last
    for clone in [&a, &b] {
        let lines: Vec<Vec<String>> =
            ok(clone, &["item", "history", "--db", NAME, &id.to_string()])
                .lines()
                .map(|line| line.split('\t').map(str::to_owned).collect())
                .collect();
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(
            lines[0][0].contains(':') && lines[0][1].ends_with(" UTC"),
            "{:?}",
            lines[0]
        );
        assert_eq!(lines[0][2..], ["Ada <ada@example.com>", "title", ""]);
        // The message's control characters, escaped
        assert_eq!(lines[1][2..], ["Bob", "title", "rename\\u{1b}[2J it"]);
        let item = &json_lines(&ok(
            clone,
            &["item", "show", "--db", NAME, "--json", &id.to_string()],
        ))[0];
        assert_eq!(
            item["created_by"],
            serde_json::json!({"name": "Ada", "email": "ada@example.com"})
        );
        assert_eq!(
            item["last_updated_by"],
            serde_json::json!({"name": "Bob", "email": null})
        );
    }
    // An item the database doesn't hold
    let missing = "0190f0e0-1111-7000-8000-000000000001";
    assert_eq!(
        fails(&a, &["item", "history", "--db", NAME, missing]),
        format!("Error: no item {missing}\n")
    );
}

#[test]
fn a_clash_is_listed_the_same_in_every_clone_and_settled_from_any() {
    let scratch = Scratch::new("clash");
    let (a, b) = (scratch.clone_dir("a"), scratch.clone_dir("b"));
    git(&b, &["config", "user.name", "Bob"]);
    let id = add(&manual(&a, NAME), &["one"])[0].to_string();
    ok(&a, &["sync", "--db", NAME]);
    ok(&b, &["sync", "--db", NAME]);
    ok(&b, &["db", "update", "--db", NAME, "--sync", "manual"]);
    for (clone, title) in [(&a, "title=by Ada"), (&b, "title=by Bob")] {
        update(clone, &id, &["--set", title]);
    }
    ok(&a, &["sync", "--db", NAME]);
    assert_eq!(
        ok(&b, &["sync", "--db", NAME]),
        "synced: 1 item in, 1 item out; 1 new clash to settle (sidedb clash list)\n"
    );
    ok(&a, &["sync", "--db", NAME]);

    let list = ["clash", "list", "--db", NAME];
    let shown = ok(&a, &list);
    assert_eq!(ok(&b, &list), shown);
    for part in [
        "\ttitle\tkept \"by ",
        "\"by Ada\" by Ada <",
        "\"by Bob\" by Bob <",
    ] {
        assert!(shown.contains(part), "{shown}");
    }
    let [clash] = &json_lines(&ok(&a, &[&list[..], &["--json"]].concat()))[..] else {
        panic!("{shown}");
    };
    let clash = clash["id"].as_str().unwrap();
    assert!(shown.starts_with(&format!("{clash}\t{id}\t")), "{shown}");

    let settle = ["clash", "settle", "--db", NAME, clash, "--value", "by both"];
    assert_eq!(ok(&a, &settle), "");
    assert_eq!(ok(&a, &list), "");
    assert!(fails(&a, &settle).contains("clash"));
    ok(&a, &["sync", "--db", NAME]);
    ok(&b, &["sync", "--db", NAME]);
    assert_eq!(ok(&b, &list), "");
    assert_eq!(titles_in(&manual(&b, NAME)), ["by both"]);
}

#[test]
fn a_database_syncs_when_due_unless_manual_and_a_failure_shows_in_its_status() {
    let scratch = Scratch::new("due");
    let clone = scratch.clone_dir("clone");
    let schema = scratch.file("schema.json", r#"{"kinds": {"task": {}}}"#);
    ok(&clone, &["db", "create", NAME, "--schema", &schema]);
    // Once synced, or failed, none is due again however long the test takes
    ok(
        &clone,
        &[
            "db",
            "update",
            "--db",
            NAME,
            "--sync-every",
            "10000d",
            "--backoff-cap",
            "10000d",
        ],
    );
    // Never synced: due, so the first command syncs it
    ok(&clone, &["db", "list"]);
    let head = remote_head(&scratch);
    assert_ne!(head, "");

    // Manual: a write waits for `sidedb sync`
    ok(&clone, &["db", "update", "--db", NAME, "--sync", "manual"]);
    ok(&clone, &["item", "create", "task", "--db", NAME]);
    ok(&clone, &["item", "list", "--db", NAME]);
    assert_eq!(remote_head(&scratch), head);
    assert_eq!(
        ok(&clone, &["sync"]),
        "synced tasks: 0 items in, 1 item out\n"
    );
    assert_ne!(remote_head(&scratch), head);

    // A remote that fails
    let gone = scratch.0.join("gone.git");
    git(
        &clone,
        &[
            "config",
            &format!("sidedb.{NAME}.remote"),
            gone.to_str().unwrap(),
        ],
    );
    // A sync only when due says so and doesn't fail; then none is due for a while
    ok(&clone, &["item", "create", "task", "--db", NAME]);
    let when_due = ["sync", "--if-due", "--db", NAME];
    let output = sidedb(&clone, &when_due);
    assert!(output.status.success(), "{}", stderr(&output));
    assert!(
        stderr(&output).starts_with("not synced: tasks: git ls-remote: "),
        "{}",
        stderr(&output)
    );
    assert_eq!(ok(&clone, &when_due), "synced: 0 items in, 0 items out\n");
    // Any other command goes on with the clone's copy, and status says why
    ok(
        &clone,
        &["db", "update", "--db", NAME, "--sync", "scheduled"],
    );
    let output = sidedb(&clone, &["item", "create", "task", "--db", NAME]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(stderr(&output), "");
    let status = ok(&clone, &["status", "--db", NAME]);
    let fields: Vec<&str> = status.trim_end().split('\t').collect();
    assert!(fields[1].starts_with("synced "), "{fields:?}");
    assert!(
        fields[2].starts_with("failed ") && fields[2].contains(" UTC (1 in a row): git "),
        "{fields:?}"
    );
    assert!(fields[3].starts_with("next sync "), "{fields:?}");
    assert_eq!(fields[4], "writes not shared yet");
    // Asked for, it fails
    let failed = fails(&clone, &["sync", "--db", NAME]);
    assert!(failed.starts_with("Error: git ls-remote: "), "{failed}");
}

#[test]
fn status_shows_each_database_syncing_and_syncs_nothing() {
    let scratch = Scratch::new("status");
    let clone = scratch.clone_dir("clone");
    add(&manual(&clone, NAME), &["one"]);
    let line = ok(&clone, &["status"]);
    assert_eq!(
        line,
        "tasks\tnever synced\tsyncs when asked (sidedb sync)\twrites not shared yet\n"
    );
    assert_eq!(remote_head(&scratch), "");
    ok(&clone, &["sync"]);
    let fields: Vec<String> = ok(&clone, &["status"])
        .trim_end()
        .split('\t')
        .map(str::to_owned)
        .collect();
    assert!(
        fields[1].starts_with("synced ") && fields[1].ends_with(" UTC"),
        "{fields:?}"
    );
    assert_eq!(fields[2..], ["syncs when asked (sidedb sync)"]);
    let json = json_lines(&ok(&clone, &["status", "--json"]));
    assert_eq!(json[0]["schedule"], "when_asked");
    assert_eq!(json[0]["pending_writes"], false);

    // A repository with nothing to sync with, by name; a database it doesn't hold; one with none
    let solo = scratch.solo_dir("solo");
    add(&app(&solo, NAME), &["one"]);
    assert_eq!(
        ok(&solo, &["status", "--db", NAME]),
        "tasks\tnever synced\tcan't sync (sidedb sync says why)\twrites not shared yet\n"
    );
    assert_eq!(
        fails(&solo, &["status", "--db", "ghost"]),
        "Error: no database ghost in this repository\n"
    );
    assert_eq!(ok(&scratch.solo_dir("empty"), &["status"]), "");
}

#[test]
fn doctor_fails_for_an_error_and_not_for_a_warning_and_changes_nothing() {
    let scratch = Scratch::new("doctor");
    let clone = scratch.clone_dir("clone");
    assert_eq!(ok(&clone, &["doctor"]), "");
    add(&manual(&clone, NAME), &["one", "two"]);
    drop(manual(&clone, "notes"));
    let sound = |name, count| {
        format!(
            "{name}: sound\n  checked  file, schema, {count} documents, {} items' index, 0 links, sync, clashes\n",
            count - 1
        )
    };
    assert_eq!(ok(&clone, &["doctor", "--db", NAME]), sound(NAME, 3));
    let reports = json_lines(&ok(&clone, &["doctor", "--json"]));
    let named: Vec<_> = reports.iter().map(|report| &report["database"]).collect();
    assert_eq!(named, ["notes", NAME]);
    assert!(reports.iter().all(|report| report["sound"] == true));
    assert_eq!(remote_head(&scratch), "", "it syncs nothing");

    std::fs::rename(scratch.remote(), scratch.0.join("moved.git")).unwrap();
    fails(&clone, &["sync", "--db", NAME]);
    let warned = ok(&clone, &["doctor", "--db", NAME]);
    let warning = "tasks: sound, 1 warning\n  warning  sync       failed 1 time in a row, last at ";
    assert!(warned.starts_with(warning), "{warned}");

    let stores = std::fs::read_dir(clone.join(".git/sidedb")).unwrap();
    for store in stores {
        let database = store.unwrap().path().join("0");
        if std::fs::read(&database).is_ok_and(|bytes| bytes.starts_with(b"SQLite")) {
            std::fs::write(&database, "not a database").unwrap();
        }
    }
    let output = sidedb(&clone, &["doctor"]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(stdout(&output).matches(": 1 error\n").count(), 2);
    assert_eq!(stderr(&output), "");
    let named = sidedb(&clone, &["doctor", "--db", NAME, "--json"]);
    assert_eq!(named.status.code(), Some(1));
    let report = &json_lines(&stdout(&named))[0];
    assert_eq!(report["findings"][0]["check"], "file");
    assert_eq!(
        fails(&clone, &["doctor", "--db", "ghost"]),
        "Error: no database ghost in this repository\n"
    );
}

#[test]
fn a_repository_without_its_remote_syncs_nothing_and_says_so_when_asked() {
    let scratch = Scratch::new("solo");
    let solo = scratch.solo_dir("solo");
    add(&app(&solo, NAME), &["one"]);
    assert_eq!(ok(&solo, &["db", "list"]), "tasks\t1 item\n");
    let why = "tasks can't sync: this clone has no remote origin (`git config sidedb.tasks.remote` names another)";
    assert_eq!(
        fails(&solo, &["sync"]),
        format!("Error: syncing tasks: {why}\n")
    );
    assert_eq!(
        fails(&solo, &["sync", "--db", NAME]),
        format!("Error: {why}\n")
    );
    // A name neither the clone nor its remote has, which makes none
    let clone = scratch.clone_dir("clone");
    assert_eq!(
        fails(&clone, &["sync", "--db", "ghost"]),
        "Error: no database ghost in this repository\n"
    );
    assert_eq!(ok(&clone, &["db", "list"]), "");
}

/// A repository with no remote whose default database, `tasks`, the command created with a schema of every field
/// type.
fn items_repository(scratch: &Scratch) -> PathBuf {
    let solo = scratch.solo_dir("solo");
    let schema = scratch.file(
        "schema.json",
        r#"{"kinds": {"task": {"fields": {"title": "scalar", "status": "scalar", "body": "text", "tags": "list", "votes": "counter"}, "links": {"blocks": ["task"]}, "index": ["status"], "search": ["title"]}}}"#,
    );
    ok(&solo, &["db", "create", NAME, "--schema", &schema]);
    ok(&solo, &["db", "set-default", NAME]);
    solo
}

/// Creates a task with these flags; its ID.
fn create(solo: &Path, flags: &[&str]) -> String {
    let created = ok(solo, &[&["item", "create", "task"][..], flags].concat());
    created.trim().to_owned()
}

#[test]
fn item_ids_and_item_count_are_of_what_item_list_lists_a_line_each_or_json() {
    let scratch = Scratch::new("ids");
    let solo = items_repository(&scratch);
    assert_eq!(ok(&solo, &["item", "ids"]), "");
    assert_eq!(ok(&solo, &["item", "count"]), "0\n");
    let first = create(&solo, &["--set", "status=open"]);
    let second = create(&solo, &["--set", "status=done"]);
    let deleted = create(&solo, &["--set", "status=done"]);
    ok(&solo, &["item", "delete", &deleted]);
    assert_eq!(
        ok(&solo, &["item", "ids", "--order", "created:desc"]),
        format!("{second}\n{first}\n")
    );
    assert_eq!(
        json_lines(&ok(
            &solo,
            &[
                "item",
                "ids",
                "--json",
                "--eq",
                "status=done",
                "--include-deleted"
            ]
        )),
        [Json::from(second), Json::from(deleted)]
    );
    assert_eq!(ok(&solo, &["item", "count"]), "2\n");
    assert_eq!(
        ok(&solo, &["item", "count", "--json", "--limit", "1"]),
        "1\n"
    );
    assert_eq!(
        ok(&solo, &["item", "count", "--eq", "status=blocked"]),
        "0\n"
    );

    // By status, with one that has none
    create(&solo, &[]);
    let by = |flags: &[&str]| {
        let count = ["item", "count", "--kind", "task", "--by", "status"];
        ok(&solo, &[&count[..], flags].concat())
    };
    assert_eq!(by(&[]), "\"done\"\t1\n\"open\"\t1\nnone\t1\n");
    let first = by(&["--limit", "1"]);
    let next = first
        .strip_prefix("\"done\"\t1\nnext\t")
        .unwrap()
        .trim_end();
    assert_eq!(
        json_lines(&by(&["--json", "--after", next])),
        [
            serde_json::json!({"value": "open", "count": 1}),
            serde_json::json!({"value": null, "count": 1}),
        ]
    );
    let refused = fails(&solo, &["item", "count", "--kind", "task", "--by", "title"]);
    assert!(refused.contains("no count by title"), "{refused}");
}

#[test]
fn a_limited_item_list_prints_where_the_rest_starts() {
    let scratch = Scratch::new("limited");
    let solo = items_repository(&scratch);
    for json in [&[][..], &["--json"]] {
        let list = [&["item", "list", "--limit", "2"], json].concat();
        assert_eq!(ok(&solo, &list), "");
    }
    let refused = fails(&solo, &["item", "list", "--limit", "0"]);
    assert!(refused.contains("limit is at least 1"), "{refused}");
    let ids: Vec<String> = (0..3).map(|_| create(&solo, &[])).collect();

    let first = ok(&solo, &["item", "list", "--limit", "2"]);
    let lines: Vec<&str> = first.lines().collect();
    assert_eq!(lines.len(), 3, "{first}");
    assert!(lines[0].starts_with(&ids[0]) && lines[1].starts_with(&ids[1]));
    let next = lines[2].strip_prefix("next\t").unwrap();

    let last = ok(&solo, &["item", "list", "--limit", "2", "--after", next]);
    assert!(last.starts_with(&ids[2]), "{last}");
    assert_eq!(last.lines().count(), 1, "{last}");
    assert_eq!(
        ok(&solo, &["item", "ids", "--after", next]),
        format!("{}\n", ids[2])
    );
    assert_eq!(ok(&solo, &["item", "count", "--after", next]), "1\n");

    // As JSON, a line each, the position's the last; the IDs' list goes on the same way
    let json = json_lines(&ok(&solo, &["item", "list", "--limit", "2", "--json"]));
    assert_eq!(json.len(), 3);
    assert_eq!(json[1]["id"], ids[1].as_str());
    assert_eq!(json[2], serde_json::json!({ "next": next }));
    assert_eq!(
        ok(&solo, &["item", "ids", "--limit", "2"]),
        format!("{}\n{}\nnext\t{next}\n", ids[0], ids[1])
    );
}

#[test]
fn a_limited_item_search_prints_where_the_rest_starts() {
    let scratch = Scratch::new("search");
    let solo = items_repository(&scratch);
    let ids: Vec<String> = (0..3)
        .map(|_| create(&solo, &["--set", "title=sign in"]))
        .collect();
    let search = |flags: &[&str]| {
        let search = ["item", "search", "sign", "--limit", "2"];
        ok(&solo, &[&search[..], flags].concat())
    };

    let first = search(&[]);
    let lines: Vec<&str> = first.lines().collect();
    assert_eq!(lines.len(), 3, "{first}");
    assert!(lines[0].starts_with(&ids[0]) && lines[1].starts_with(&ids[1]));
    let next = lines[2].strip_prefix("next\t").unwrap();
    let json = json_lines(&search(&["--json"]));
    assert_eq!(json.len(), 3);
    assert_eq!(json[2], serde_json::json!({ "next": next }));

    let last = search(&["--after", next]);
    assert!(last.starts_with(&ids[2]), "{last}");
    assert_eq!(last.lines().count(), 1, "{last}");
    let refused = fails(&solo, &["item", "search", "in", "--after", next]);
    assert!(refused.contains("another search's matches"), "{refused}");

    let of_tasks = search(&["--kind", "task"]);
    assert_eq!(of_tasks.lines().count(), 3, "{of_tasks}");
    assert_eq!(search(&["--kind", "note"]), "");
}

#[test]
fn a_limited_item_history_prints_where_the_rest_starts() {
    let scratch = Scratch::new("history-pages");
    let solo = items_repository(&scratch);
    let id = create(&solo, &["--set", "title=1"]);
    for title in ["2", "3"] {
        let (set, message) = (format!("title={title}"), format!("to {title}"));
        update(&solo, &id, &["--set", &set, "--message", &message]);
    }
    let history = |flags: &[&str]| ok(&solo, &[&["item", "history", &id], flags].concat());
    let whole = history(&[]);
    let whole: Vec<&str> = whole.lines().collect();
    assert_eq!(whole.len(), 3, "{whole:?}");

    let page = ["--newest-first", "--limit", "2"];
    let first = history(&page);
    let lines: Vec<&str> = first.lines().collect();
    assert_eq!(lines[..2], [whole[2], whole[1]]);
    let next = lines[2].strip_prefix("next\t").unwrap();
    // As JSON, one object for the revisions, and the same last line
    let json = json_lines(&history(&[&page[..], &["--json"]].concat()));
    assert_eq!(json.len(), 2);
    assert_eq!(json[0]["revisions"].as_array().unwrap().len(), 2);
    assert_eq!(json[0]["trimmed"], false);
    assert_eq!(json[1], serde_json::json!({ "next": next }));

    let last = history(&["--newest-first", "--after", next]);
    assert_eq!(last, format!("{}\n", whole[0]));
    let refused = fails(&solo, &["item", "history", &id, "--after", next]);
    assert!(refused.contains("newest first"), "{refused}");
}

#[test]
fn item_commands_write_link_query_and_delete_through_their_methods() {
    let scratch = Scratch::new("items");
    let solo = items_repository(&scratch);
    let shown = ok(&solo, &["db", "show"]);
    assert!(
        shown.starts_with("name: tasks\nitems: 0\nreplica: "),
        "{shown}"
    );

    let page = create(
        &solo,
        &["--set", "title=Sign-in page", "--set", "status=open"],
    );
    let form = create(
        &solo,
        &[
            "--set",
            "title=Sign-in form",
            "--set-text",
            "body=Hello",
            "--insert-text",
            "body@5=, world",
            "--delete-text",
            "body@0+1",
            "--push",
            "tags=ui",
            "--increment",
            "votes=2",
            "--link",
            &format!("blocks={page}"),
            "--message",
            "made",
        ],
    );
    let item = &json_lines(&ok(&solo, &["item", "show", "--json", &form]))[0];
    assert_eq!(
        item["fields"],
        serde_json::json!({"title": "Sign-in form", "body": "ello, world", "tags": ["ui"], "votes": 2.0})
    );
    let link = item["links"][0]["id"].as_str().unwrap().to_owned();
    assert_eq!(
        ok(&solo, &["item", "links", &page, "--direction", "in"]),
        format!("{link}\tblocks\t{form}\t{page}\n")
    );
    assert_eq!(
        ok(&solo, &["item", "links", &page, "--direction", "out"]),
        ""
    );
    update(&solo, &form, &["--unlink", &link, "--set", "status=done"]);
    assert_eq!(ok(&solo, &["item", "links", &page]), "");

    assert_eq!(
        ids(&ok(
            &solo,
            &["item", "list", "--json", "--eq", "status=done"]
        )),
        [form.parse::<ItemId>().unwrap()]
    );
    let either = ["--any-of", "status=done,blocked", "--any-of", "status"];
    assert_eq!(
        ids(&ok(
            &solo,
            &[&["item", "list", "--json"][..], &either].concat()
        )),
        [form.parse::<ItemId>().unwrap()]
    );
    let latest = json_lines(&ok(
        &solo,
        &[
            "item",
            "list",
            "--json",
            "--is-in",
            "status=open,done",
            "--order",
            "created:desc",
            "--limit",
            "1",
        ],
    ));
    assert_eq!(latest.len(), 2);
    assert_eq!(latest[0]["id"], form.as_str());
    assert!(latest[1]["next"].is_string(), "{}", latest[1]);
    assert_eq!(
        titles(&ok(&solo, &["item", "search", "--json", "page"])),
        ["Sign-in page"]
    );

    ok(&solo, &["item", "delete", &page, "--message", "gone"]);
    assert_eq!(ok(&solo, &["item", "list", "--json"]).lines().count(), 1);
    assert_eq!(
        ok(&solo, &["item", "list", "--json", "--include-deleted"])
            .lines()
            .count(),
        2
    );
    ok(&solo, &["item", "restore", &page]);
    assert_eq!(ok(&solo, &["item", "list", "--json"]).lines().count(), 2);
}

#[test]
fn an_update_names_the_version_it_read_and_is_refused_when_the_two_disagree() {
    let scratch = Scratch::new("read-at");
    let solo = items_repository(&scratch);
    let id = create(&solo, &["--set", "title=Sign-in"]);
    let read_at = version(&solo, &id);
    let update_from = |version: &str, set: &str| {
        sidedb(
            &solo,
            &["item", "update", &id, "--read-at", version, "--set", set],
        )
    };
    let written = update_from(&read_at, "title=Log-in");
    assert!(written.status.success(), "{}", stderr(&written));
    // What it prints is the version it wrote, for the next one
    assert_eq!(stdout(&written).trim(), version(&solo, &id));
    let full = ok(&solo, &["item", "show", &id]);
    assert!(
        full.contains(&format!("\nversion: {}", stdout(&written))),
        "{full}"
    );

    let refused = update_from(&read_at, "title=Enter");
    assert_eq!(refused.status.code(), Some(1));
    assert_eq!(
        stderr(&refused),
        format!(
            "Error: item {id} was changed since it was read, and the update disagrees on title: read it again\n"
        )
    );
    assert!(update_from(&read_at, "status=done").status.success());
    let shown = ok(&solo, &["item", "show", "--json", &id]);
    assert_eq!(
        json_lines(&shown)[0]["fields"],
        serde_json::json!({"status": "done", "title": "Log-in"})
    );

    assert!(stderr(&update_from("1:2", "title=x")).contains("has no version 1:2 here"));
    let without = sidedb(&solo, &["item", "update", &id, "--set", "title=x"]);
    assert_eq!(without.status.code(), Some(2));
    assert!(stderr(&without).contains("--read-at"));
}

#[test]
fn item_history_import_and_the_changes_feed_go_through_their_methods() {
    let scratch = Scratch::new("history-import");
    let solo = items_repository(&scratch);
    let page = create(&solo, &["--set", "title=Sign-in page"]);
    let form = create(&solo, &["--set", "title=Sign-in form"]);
    update(&solo, &form, &["--set", "status=done"]);

    // Set back to its first commit, by the ID its history gives
    let history = ok(&solo, &["item", "history", &form]);
    let first = history
        .lines()
        .next()
        .unwrap()
        .split('\t')
        .next()
        .unwrap()
        .to_owned();
    assert_eq!(history.lines().count(), 2, "{history}");
    assert_eq!(
        ok(&solo, &["item", "revert", &form, "--to", &first]),
        "1 item set back\n"
    );
    let item = &json_lines(&ok(&solo, &["item", "show", "--json", &form]))[0];
    assert_eq!(item["fields"]["status"], Json::Null);
    ok(&solo, &["item", "trim", &form]);

    // Changes as JSON lines, all in one transaction
    let read_at = version(&solo, &page);
    let changes = scratch.file(
        "changes.jsonl",
        &format!(
            "{{\"create\": \"task\", \"ops\": [{{\"op\": \"set\", \"field\": \"title\", \"value\": \"Imported\"}}]}}\n\n{{\"update\": \"{page}\", \"read_at\": \"{read_at}\", \"ops\":[{{\"op\": \"set\", \"field\": \"status\", \"value\": \"done\"}}]}}\n"
        ),
    );
    let imported = ok(&solo, &["item", "import", &changes]);
    let imported: Vec<&str> = imported.lines().collect();
    assert_eq!(imported.len(), 2);
    assert_eq!(imported[1], page);
    let bad = scratch.file("bad.jsonl", "{\"create\": \"task\"}\nnot json\n");
    let refused = fails(&solo, &["item", "import", &bad]);
    assert!(
        refused.starts_with("Error: not a change at line 2: "),
        "{refused}"
    );
    assert_eq!(ok(&solo, &["item", "list", "--json"]).lines().count(), 3);

    // The changes feed: every item after a reset, then what changed after its cursor
    let feed = json_lines(&ok(&solo, &["changes", "--json"]));
    assert_eq!(feed[0]["update"], "reset");
    assert_eq!(feed.len(), 4);
    let cursor = feed[3]["cursor"].as_str().unwrap().to_owned();
    update(&solo, &page, &["--set", "title=Renamed"]);
    let after = json_lines(&ok(&solo, &["changes", "--json", "--since", &cursor]));
    assert_eq!(after.len(), 1);
    assert_eq!(after[0]["update"], "item");
    assert_eq!(after[0]["item"]["fields"]["title"], "Renamed");
    assert_eq!(after[0]["sources"], serde_json::json!(["write"]));

    // Malformed flags are the library's errors
    assert_eq!(
        fails(&solo, &["item", "create", "task", "--set", "title"]),
        "Error: expected FIELD=VALUE, not \"title\"\n"
    );
    assert_eq!(
        fails(
            &solo,
            &["item", "list", "--created-between", "today..later"]
        ),
        "Error: expected a time: milliseconds since the Unix epoch, or YYYY-MM-DD[THH:MM[:SS]][Z] in UTC, not \"today\"\n"
    );
    assert_eq!(
        fails(&solo, &["db", "update", "--sync-every", "1s"]),
        "Error: invalid sync policy: an interval of 1s is under the 5s allowed\n"
    );
    assert_eq!(
        fails(&solo, &["db", "create", NAME]),
        "Error: database tasks exists already\n"
    );
}

#[test]
fn wrong_arguments_print_the_usage() {
    let cases: [&[&str]; 7] = [
        &[],
        &["item"],
        &["item", "list", "--yaml"],
        &["item", "show"],
        &["export", "--json"],
        &["listdbs"],
        &["db", "update", "--sync", "often"],
    ];
    for args in cases {
        let output = sidedb(Path::new("."), args);
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        // clap's error, then the usage or a pointer to --help
        let said = stderr(&output);
        assert!(
            said.contains("Usage: sidedb") || said.contains("--help"),
            "{args:?}: {said}"
        );
        assert_eq!(output.stdout.len(), 0, "{args:?}");
    }
}

#[test]
fn help_and_version_are_printed() {
    let main_help = ok(Path::new("."), &["--help"]);
    for command in [
        "db", "item", "schema", "event", "sync", "status", "log", "changes",
    ] {
        assert!(
            main_help.contains(&format!("\n  {command} ")),
            "{command}: {main_help}"
        );
    }
    for flag in ["--repo <PATH>", "--author <AUTHOR>", "--json"] {
        assert!(main_help.contains(flag), "{flag}: {main_help}");
    }
    let list_help = ok(Path::new("."), &["item", "list", "--help"]);
    for flag in [
        "--db <NAME>",
        "--at <REVISION>",
        "--schema-version <VERSION>",
        "--kind <KIND>",
        "--eq <FIELD=VALUE>",
        "--is-in <FIELD=A,B>",
        "--any-of <FIELD[=A,B]>",
        "--created-by <WHO>",
        "--created-between <START..END>",
        "--order <ORDER>",
        "--limit <N>",
        "--include-deleted",
    ] {
        assert!(list_help.contains(flag), "{flag}: {list_help}");
    }
    let create_help = ok(Path::new("."), &["item", "create", "--help"]);
    for flag in [
        "--set <FIELD=VALUE>",
        "--insert-text <FIELD@POSITION=TEXT>",
        "--unlink <LINK>",
        "--message <TEXT>",
    ] {
        assert!(create_help.contains(flag), "{flag}: {create_help}");
    }
    let version = sidedb(Path::new("."), &["--version"]);
    assert!(version.status.success());
    assert_eq!(
        stdout(&version),
        format!("sidedb {}\n", env!("CARGO_PKG_VERSION"))
    );
}
