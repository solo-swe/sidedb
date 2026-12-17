//! The `sidedb` binary on real git, run as a user runs it (design §4.4): clones whose application opened a database by
//! name and synced it through a bare remote, then listed, exported, logged, deleted, restored and synced from the
//! command. Every command reads the clone's copy; it syncs first when a sync is due, unless the clone says manual.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use sidedb::{Change, EventRule, FieldType, GitTransport, ItemId, KindSchema, Lens, Schema, Store};

const NAME: &str = "tasks";
const DATA_REF: &str = "refs/sidedb/db/tasks";

fn sidedb(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_sidedb"))
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap()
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
}

/// Sets the clone to sync the database `name` only when asked.
fn manual(clone: &Path, name: &str) {
    git(clone, &["config", &format!("sidedb.{name}.sync"), "manual"]);
}

/// The commit the remote's ref for the database names, empty when it has none.
fn remote_head(scratch: &Scratch) -> String {
    git(
        &scratch.remote(),
        &["for-each-ref", "--format=%(objectname)", DATA_REF],
    )
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn task_schema() -> Schema {
    Schema::new().kind("task", KindSchema::new().field("title", FieldType::Scalar))
}

/// The application in a clone: its database `name`.
fn app(clone: &Path, name: &str) -> Store {
    Store::open_in_repository(clone, name, task_schema()).unwrap()
}

/// Adds tasks with these titles to the database `name` of `clone`, unsynced; their IDs.
fn add(clone: &Path, name: &str, titles: &[&str]) -> Vec<ItemId> {
    let mut store = app(clone, name);
    titles
        .iter()
        .map(|title| {
            store
                .put(Change::create("task").set("title", *title))
                .unwrap()
        })
        .collect()
}

/// The application's sync of the database `name`, through the clone's `origin`, with `message`.
fn sync(clone: &Path, name: &str, message: &str) -> Store {
    let mut store = app(clone, name);
    let mut transport = GitTransport::for_database(clone, name)
        .unwrap()
        .with_message(message);
    store.sync(&mut transport).unwrap();
    store
}

/// The IDs in an export, in its order.
fn exported(json: &str) -> Vec<ItemId> {
    json.lines()
        .filter_map(|line| line.strip_prefix("{\"id\":\"")?.get(..36)?.parse().ok())
        .collect()
}

/// The title each exported item has, in the export's order.
fn titles(json: &str) -> Vec<String> {
    json.lines()
        .filter_map(|line| {
            let rest = &line[line.find("\"title\":\"")? + 9..];
            Some(rest[..rest.find('"')?].to_owned())
        })
        .collect()
}

#[test]
fn export_reads_the_clones_own_database_unsynced_writes_included_and_writes_nothing() {
    let scratch = Scratch::new("export");
    let clone = scratch.clone_dir("clone");
    // Syncing only when asked: what is read is the clone's copy alone
    manual(&clone, NAME);
    let ids = add(&clone, NAME, &["First", "Second"]);
    let refs_before = git(&clone, &["for-each-ref"]);

    // Every item, without --db: the only database
    let all = sidedb(&clone, &["export", "--json"]);
    assert!(all.status.success(), "{}", stderr(&all));
    let json = stdout(&all);
    assert_eq!(exported(&json), ids);
    assert!(
        json.starts_with("{\"sidedb_export\":1,\"items\":["),
        "{json}"
    );
    assert!(json.contains("\"fields\":{\"title\":\"Second\"}"), "{json}");
    assert!(json.ends_with("]}\n"), "{json}");

    // One item, then both named in another order, with --db: in creation order
    let one = sidedb(&clone, &["export", "--json", &ids[1].to_string()]);
    assert_eq!(exported(&stdout(&one)), [ids[1]]);
    let both = sidedb(
        &clone,
        &[
            "export",
            "--json",
            "--db",
            NAME,
            &ids[1].to_string(),
            &ids[0].to_string(),
        ],
    );
    assert_eq!(exported(&stdout(&both)), ids);

    // An ID the database doesn't hold fails, naming it, and prints nothing
    let missing = "0190f0e0-1111-7000-8000-000000000001";
    let output = sidedb(&clone, &["export", "--json", &ids[0].to_string(), missing]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        stderr(&output),
        format!("Error: exporting tasks: no item {missing}\n")
    );
    assert_eq!(stdout(&output), "");

    // Run from elsewhere, with -C
    let output = sidedb(
        &scratch.0,
        &["-C", clone.to_str().unwrap(), "export", "--json"],
    );
    assert_eq!(exported(&stdout(&output)), ids, "{}", stderr(&output));

    // Read, never written: no ref, nothing pushed, the working tree clean
    assert_eq!(git(&clone, &["for-each-ref"]), refs_before);
    assert_eq!(git(&scratch.remote(), &["for-each-ref"]), "");
    assert_eq!(git(&clone, &["status", "--porcelain", "--ignored"]), "");
}

#[test]
fn several_databases_need_db_and_a_clone_without_one_says_so() {
    let scratch = Scratch::new("several");
    let clone = scratch.clone_dir("clone");
    let tasks = add(&clone, NAME, &["A"]);
    let notes = add(&clone, "notes", &["B", "C"]);

    let output = sidedb(&clone, &["export", "--json"]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        stderr(&output),
        "Error: this repository has several databases, notes, tasks: name one with --db\n"
    );
    assert_eq!(stdout(&output), "");
    for (name, ids) in [(NAME, &tasks), ("notes", &notes)] {
        let output = sidedb(&clone, &["export", "--json", "--db", name]);
        assert!(output.status.success(), "{}", stderr(&output));
        assert_eq!(&exported(&stdout(&output)), ids);
    }
    let output = sidedb(&clone, &["export", "--json", "--db", "ghost"]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        stderr(&output),
        "Error: opening ghost: no database ghost in this repository\n"
    );

    let empty = scratch.clone_dir("empty");
    for args in [&["export", "--json"][..], &["log"]] {
        let output = sidedb(&empty, args);
        assert_eq!(output.status.code(), Some(1), "{args:?}");
        assert_eq!(
            stderr(&output),
            "Error: no database in this repository\n",
            "{args:?}"
        );
    }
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
    let a = add(&writer, NAME, &["A1"])[0];
    sync(&writer, NAME, "first sync");
    let mut store = app(&writer, NAME);
    let b = store
        .put(Change::create("task").set("title", "B1"))
        .unwrap();
    store.put(Change::update(a).set("title", "A2")).unwrap();
    drop(store);
    sync(&writer, NAME, "second sync");
    app(&writer, NAME)
        .put(Change::update(b).set("title", "B2"))
        .unwrap();
    sync(&writer, NAME, "third sync");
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
fn the_log_lists_each_sync_newest_first_from_the_clones_last_sync() {
    let SyncedHistory {
        scratch: _scratch,
        reader,
        commits,
        ..
    } = synced_history("log");
    let (first, second) = (commits[2].as_str(), commits[1].as_str());
    let log = sidedb(&reader, &["log"]);
    assert!(log.status.success(), "{}", stderr(&log));
    let lines: Vec<Vec<String>> = stdout(&log)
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
    let limited = sidedb(&reader, &["log", "--db", NAME, "--limit", "1"]);
    assert_eq!(stdout(&limited).lines().count(), 1);
}

#[test]
fn a_database_that_never_synced_has_no_shared_history_yet() {
    let scratch = Scratch::new("unsynced");
    let clone = scratch.clone_dir("clone");
    manual(&clone, NAME);
    add(&clone, NAME, &["A"]);
    for args in [&["log"][..], &["export", "--json", "--at", "v1"]] {
        let output = sidedb(&clone, args);
        assert_eq!(output.status.code(), Some(1), "{args:?}");
        assert_eq!(
            stderr(&output),
            "Error: tasks hasn't synced yet: there is no shared history to read\n",
            "{args:?}"
        );
    }
}

#[test]
fn export_at_reads_a_commit_or_a_tag_of_the_clone_as_it_was() {
    let SyncedHistory {
        scratch: _scratch,
        writer,
        reader,
        commits,
        at_second: want_second,
    } = synced_history("export-at");
    let (first, second) = (commits[2].as_str(), commits[1].as_str());
    // At a commit, by its full ID and abbreviated: the items as they were then
    for (rev, want) in [(first, vec!["A1"]), (&second[..10], want_second.clone())] {
        let output = sidedb(&reader, &["export", "--json", "--at", rev]);
        assert!(output.status.success(), "{rev}: {}", stderr(&output));
        assert_eq!(titles(&stdout(&output)), want, "{rev}");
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
    for (tag, want) in [("v1", vec!["A1"]), ("v2", want_second)] {
        let output = sidedb(&writer, &["export", "--json", "--at", tag]);
        assert!(output.status.success(), "{tag}: {}", stderr(&output));
        assert_eq!(titles(&stdout(&output)), want, "{tag}");
    }
}

#[test]
fn export_at_refuses_what_isnt_the_databases_past() {
    let SyncedHistory {
        scratch: _scratch,
        writer,
        ..
    } = synced_history("export-at-refused");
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
        ("v9", "v9: no such commit or tag".to_owned()),
        ("abcdef12", "abcdef12: no such commit or tag".to_owned()),
        (
            "no-store",
            "no-store: its tree holds no sidedb store (store.json)".to_owned(),
        ),
        (
            not_a_database.as_str(),
            format!("{not_a_database}: the commit isn't in {DATA_REF}'s history"),
        ),
        (
            "v1^{tree}",
            "v1^{tree}: neither a commit ID nor a valid tag name".to_owned(),
        ),
        // A valid tag name to git, which only ever sees it as `refs/tags/--upload-pack=x`, never as an option
        (
            "--upload-pack=x",
            "--upload-pack=x: no such commit or tag".to_owned(),
        ),
    ];
    for (rev, why) in cases {
        // `--at=`, so a value that starts with `--` is the value
        let output = sidedb(&writer, &["export", "--json", &format!("--at={rev}")]);
        assert_eq!(output.status.code(), Some(1), "{rev}");
        assert_eq!(
            stderr(&output),
            format!("Error: reading tasks at {rev}: {why}\n"),
            "{rev}"
        );
        assert_eq!(stdout(&output), "", "{rev}");
    }
}

#[test]
fn a_folder_that_isnt_a_clone_fails_with_gits_message() {
    let scratch = Scratch::new("fails");
    for args in [
        &["listdbs"][..],
        &["deletedb", NAME],
        &["restoredb", NAME],
        &["export", "--json", "--db", NAME],
        &["log", "--db", NAME],
    ] {
        let output = sidedb(&scratch.0, args);
        assert_eq!(output.status.code(), Some(1), "{args:?}");
        assert!(
            stderr(&output).contains("not a git repository"),
            "{args:?}: {}",
            stderr(&output)
        );
    }
}

fn titles_in(store: &Store) -> Vec<String> {
    let mut titles: Vec<String> = store
        .query(&sidedb::Query::kind("task"))
        .unwrap()
        .into_iter()
        .filter_map(|id| match store.get(id).unwrap()?.field("title") {
            Some(sidedb::Value::Scalar(sidedb::Scalar::String(title))) => Some(title.clone()),
            _ => None,
        })
        .collect();
    titles.sort();
    titles
}

#[test]
fn a_database_is_listed_deleted_and_restored_by_name_and_sync_carries_both() {
    let scratch = Scratch::new("deletedb");
    let (a, b) = (scratch.clone_dir("a"), scratch.clone_dir("b"));
    add(&a, NAME, &["one", "two"]);
    sync(&a, NAME, "sync");
    sync(&b, NAME, "sync");

    let listed = sidedb(&a, &["listdbs"]);
    assert_eq!(stdout(&listed), "tasks\t2 items\n", "{}", stderr(&listed));

    let deleted = sidedb(&a, &["deletedb", NAME]);
    assert!(deleted.status.success(), "{}", stderr(&deleted));
    assert_eq!(
        stdout(&deleted),
        "deleted tasks: 2 items set aside; `sidedb restoredb tasks` brings them back\n"
    );
    // Deleted: listed only when asked for
    let listed = sidedb(&a, &["listdbs"]);
    assert_eq!(stdout(&listed), "");
    assert_eq!(stderr(&listed), "no database in this repository\n");
    let listed = sidedb(&a, &["listdbs", "--include-deleted"]);
    assert_eq!(stdout(&listed), "tasks\tdeleted\t2 items to restore\n");
    let again = sidedb(&a, &["deletedb", NAME]);
    assert_eq!(again.status.code(), Some(1));
    assert_eq!(
        stderr(&again),
        "Error: deleting tasks: database tasks is deleted already: restore it, or write to it\n"
    );
    assert_eq!(titles_in(&app(&a, NAME)), Vec::<String>::new());

    // The application's next sync deletes it in the other clone too
    sync(&a, NAME, "sync");
    assert_eq!(titles_in(&sync(&b, NAME, "sync")), Vec::<String>::new());
    assert_eq!(
        stdout(&sidedb(&b, &["listdbs", "--include-deleted"])),
        "tasks\tdeleted\t2 items to restore\n"
    );

    // Restored from the other clone, and back in both after their syncs
    let restored = sidedb(&b, &["restoredb", NAME]);
    assert_eq!(
        stdout(&restored),
        "restored tasks: 2 items back\n",
        "{}",
        stderr(&restored)
    );
    assert_eq!(stdout(&sidedb(&b, &["listdbs"])), "tasks\t2 items\n");
    assert_eq!(titles_in(&sync(&b, NAME, "sync")), ["one", "two"]);
    assert_eq!(titles_in(&sync(&a, NAME, "sync")), ["one", "two"]);

    let again = sidedb(&b, &["restoredb", NAME]);
    assert_eq!(
        stderr(&again),
        "Error: restoring tasks: database tasks isn't deleted: there is nothing to restore\n"
    );
    let unknown = sidedb(&b, &["deletedb", "ghost"]);
    assert_eq!(unknown.status.code(), Some(1));
    assert_eq!(
        stderr(&unknown),
        "Error: deleting ghost: no database ghost in this repository\n"
    );
    // The working tree never saw any of it
    assert_eq!(git(&a, &["status", "--porcelain", "--ignored"]), "");
}

#[test]
fn setschema_adds_a_version_that_sync_shares_and_each_application_reads_at_its_own() {
    let scratch = Scratch::new("setschema");
    let (a, b) = (scratch.clone_dir("a"), scratch.clone_dir("b"));
    add(&a, NAME, &["one"]);
    sync(&a, NAME, "sync");
    sync(&b, NAME, "sync");
    let file = scratch.0.join("rename.json");
    std::fs::write(
        &file,
        r#"{"lens": [{"op": "rename_field", "kind": "task", "from": "title", "to": "name"}]}"#,
    )
    .unwrap();

    let set = sidedb(&a, &["setschema", NAME, file.to_str().unwrap()]);
    assert!(set.status.success(), "{}", stderr(&set));
    let said = stdout(&set);
    assert!(
        said.starts_with("set the schema of tasks: version ")
            && said.ends_with(", shared by its next sync\n"),
        "{said}"
    );
    // The database reads at the new version; the application at its own
    let json = stdout(&sidedb(&a, &["export", "--json"]));
    assert!(json.contains("\"fields\":{\"name\":\"one\"}"), "{json}");
    assert_eq!(titles_in(&app(&a, NAME)), ["one"]);
    // The application's next sync shares it
    sync(&a, NAME, "sync");
    sync(&b, NAME, "sync");
    let json = stdout(&sidedb(&b, &["export", "--json"]));
    assert!(json.contains("\"fields\":{\"name\":\"one\"}"), "{json}");

    // The same lens again starts from the new version, which has no title
    let again = sidedb(&b, &["setschema", NAME, file.to_str().unwrap()]);
    assert_eq!(again.status.code(), Some(1));
    assert!(
        stderr(&again).starts_with("Error: changing the schema of tasks: "),
        "{}",
        stderr(&again)
    );
    let missing = sidedb(&b, &["setschema", NAME, "missing.json"]);
    assert!(
        stderr(&missing).starts_with("Error: reading missing.json: "),
        "{}",
        stderr(&missing)
    );
    std::fs::write(&file, "{}").unwrap();
    let malformed = sidedb(&b, &["setschema", NAME, file.to_str().unwrap()]);
    assert!(
        stderr(&malformed).contains("a schema change is either kinds, or a lens"),
        "{}",
        stderr(&malformed)
    );
    assert_eq!(git(&a, &["status", "--porcelain", "--ignored"]), "");
}

#[test]
fn setschema_adds_derived_fields_that_every_store_derives_and_refuses_a_bad_expression() {
    let scratch = Scratch::new("derive");
    let (a, b) = (scratch.clone_dir("a"), scratch.clone_dir("b"));
    let ids = add(&a, NAME, &["one", "three"]);
    let file = scratch.0.join("derive.json");
    let lens = r#"{"lens": [
        {"op": "derive", "kind": "task", "field": "length", "expression": "size(item.fields.title)"},
        {"op": "add_event", "kind": "task", "event": "named", "when": "true", "time": "size(item.fields.title)", "subject": "item.fields.title"}
    ]}"#;
    std::fs::write(&file, lens).unwrap();

    // A bad expression is refused, saying which and why, and nothing is written
    std::fs::write(
        scratch.0.join("bad.json"),
        r#"{"lens": [{"op": "derive", "kind": "task", "field": "length", "expression": "size(item.fields.title"}]}"#,
    )
    .unwrap();
    let bad = sidedb(
        &a,
        &[
            "setschema",
            NAME,
            scratch.0.join("bad.json").to_str().unwrap(),
        ],
    );
    assert_eq!(bad.status.code(), Some(1));
    assert!(
        stderr(&bad).contains("the lens's operation 0 is refused: length: "),
        "{}",
        stderr(&bad)
    );

    let set = sidedb(&a, &["setschema", NAME, file.to_str().unwrap()]);
    assert!(set.status.success(), "{}", stderr(&set));
    sync(&a, NAME, "sync");
    sync(&b, NAME, "sync");
    // In the other clone, a store at the database's head derives with no code of the application's
    let stored = Store::open_in_repository(&b, NAME, Schema::stored()).unwrap();
    let lengths: Vec<_> = ids
        .iter()
        .map(|id| stored.derived(*id).unwrap()["length"].clone())
        .collect();
    assert_eq!(lengths, [3_i64.into(), 5_i64.into()]);
    let events = stored.events(&sidedb::EventQuery::new()).unwrap();
    // And an application whose code has the same lens is at the same version, and derives the same
    let same = Lens::new()
        .derive_as("task", "length", "size(item.fields.title)")
        .add_event(
            "task",
            "named",
            EventRule::new("true", "size(item.fields.title)").subject("item.fields.title"),
        );
    let with_lens = Store::open_in_repository(&b, NAME, task_schema().lens(same)).unwrap();
    assert_eq!(with_lens.schema_version(), stored.schema_version());
    for id in &ids {
        assert_eq!(
            with_lens.derived(*id).unwrap(),
            stored.derived(*id).unwrap()
        );
    }
    assert_eq!(
        with_lens.events(&sidedb::EventQuery::new()).unwrap(),
        events
    );
    assert_eq!(events.len(), 2);
    drop((stored, with_lens));

    // The command prints them with each item when asked
    let exported = sidedb(&b, &["export", "--json", "--derived", &ids[0].to_string()]);
    assert!(exported.status.success(), "{}", stderr(&exported));
    assert!(
        stdout(&exported).contains(
            r#""derived":{"fields":{"length":3},"events":[{"event":"named","time":3,"subject":"one","group":null,"actor":null}]}"#
        ),
        "{}",
        stdout(&exported)
    );
    assert!(!stdout(&sidedb(&b, &["export", "--json"])).contains("\"derived\""));
}

#[test]
fn sync_shares_a_database_between_clones_with_no_application_syncing() {
    let scratch = Scratch::new("sync");
    let (a, b) = (scratch.clone_dir("a"), scratch.clone_dir("b"));
    manual(&a, NAME);
    add(&a, NAME, &["one", "two"]);

    // Pushed by name; then taken by a clone that never had it, by syncing every database
    let pushed = sidedb(&a, &["sync", NAME]);
    assert_eq!(
        stdout(&pushed),
        "synced tasks: 0 items in, 2 items out\n",
        "{}",
        stderr(&pushed)
    );
    let taken = sidedb(&b, &["sync"]);
    assert_eq!(
        stdout(&taken),
        "synced tasks: 2 items in, 0 items out\n",
        "{}",
        stderr(&taken)
    );
    assert_eq!(stdout(&sidedb(&b, &["listdbs"])), "tasks\t2 items\n");
    // The application indexes what the command merged when it opens, and its write goes out with the next command:
    // a write no sync pushed is due at once
    let mut store = app(&b, NAME);
    assert_eq!(titles_in(&store), ["one", "two"]);
    store
        .put(Change::create("task").set("title", "three"))
        .unwrap();
    drop(store);
    let before = remote_head(&scratch);
    let listed = sidedb(&b, &["listdbs"]);
    assert_eq!(stdout(&listed), "tasks\t3 items\n");
    assert_eq!(stderr(&listed), "");
    assert_ne!(remote_head(&scratch), before);
    let pulled = sidedb(&a, &["sync"]);
    assert_eq!(stdout(&pulled), "synced tasks: 1 item in, 0 items out\n");
    assert_eq!(titles_in(&app(&a, NAME)), ["one", "three", "two"]);
    assert_eq!(git(&a, &["status", "--porcelain", "--ignored"]), "");
}

#[test]
fn each_clone_writes_as_its_git_user_and_history_shows_who_changed_what() {
    let scratch = Scratch::new("history");
    let (a, b) = (scratch.clone_dir("a"), scratch.clone_dir("b"));
    git(&b, &["config", "user.name", "Bob"]);
    git(&b, &["config", "user.email", "bob@example.com"]);
    // Bob's clone keeps his email out of the database
    git(&b, &["config", "sidedb.tasks.author", "name-only"]);
    manual(&a, NAME);
    manual(&b, NAME);
    let id = add(&a, NAME, &["one"])[0];
    assert!(sidedb(&a, &["sync", NAME]).status.success());
    assert!(sidedb(&b, &["sync", NAME]).status.success());
    let mut store = app(&b, NAME);
    store
        .put(
            Change::update(id)
                .set("title", "one, renamed")
                .message("rename\u{1b}[2J it"),
        )
        .unwrap();
    let item = store.get(id).unwrap().unwrap();
    assert_eq!(item.created_by().map(|a| a.name.as_str()), Some("Ada"));
    assert_eq!(item.last_updated_by(), Some(&sidedb::Author::new("Bob")));
    drop(store);
    assert!(sidedb(&b, &["sync", NAME]).status.success());
    assert!(sidedb(&a, &["sync", NAME]).status.success());

    // Each clone reads the same: Ada created it, Bob changed it last
    for clone in [&a, &b] {
        let history = sidedb(clone, &["history", &id.to_string()]);
        assert!(history.status.success(), "{}", stderr(&history));
        let lines: Vec<Vec<String>> = stdout(&history)
            .lines()
            .map(|line| line.split('\t').map(str::to_owned).collect())
            .collect();
        assert_eq!(lines.len(), 2, "{}", stdout(&history));
        assert!(lines[0][0].ends_with(" UTC"), "{:?}", lines[0]);
        assert_eq!(lines[0][1..], ["Ada <ada@example.com>", "title", ""]);
        // The message's control characters, escaped
        assert_eq!(lines[1][1..], ["Bob", "title", "rename\\u{1b}[2J it"]);
        let json = stdout(&sidedb(clone, &["export", "--json", &id.to_string()]));
        assert!(
            json.contains(r#""created_by":{"name":"Ada","email":"ada@example.com"},"created_at":"#),
            "{json}"
        );
        assert!(
            json.contains(r#""last_updated_by":{"name":"Bob","email":null},"last_updated_at":"#),
            "{json}"
        );
    }
    // An item the database doesn't hold
    let missing = sidedb(&a, &["history", "0190f0e0-1111-7000-8000-000000000001"]);
    assert!(!missing.status.success());
    assert!(
        stderr(&missing).contains("tasks has no item"),
        "{}",
        stderr(&missing)
    );
}

#[test]
fn a_command_syncs_when_due_unless_told_manual_and_a_failure_only_warns() {
    let scratch = Scratch::new("due");
    let clone = scratch.clone_dir("clone");
    add(&clone, NAME, &["one"]);
    // Never synced: due, before the listing
    let listed = sidedb(&clone, &["listdbs"]);
    assert_eq!(stdout(&listed), "tasks\t1 item\n", "{}", stderr(&listed));
    let head = remote_head(&scratch);
    assert_ne!(head, "");

    // Manual: a write waits for `sidedb sync`
    manual(&clone, NAME);
    add(&clone, NAME, &["two"]);
    sidedb(&clone, &["export", "--json"]);
    sidedb(&clone, &["listdbs"]);
    assert_eq!(remote_head(&scratch), head);
    let synced = sidedb(&clone, &["sync"]);
    assert_eq!(stdout(&synced), "synced tasks: 0 items in, 1 item out\n");
    assert_ne!(remote_head(&scratch), head);

    // A remote that fails: the command warns, and goes on with the clone's copy
    git(
        &clone,
        &["config", "--unset", &format!("sidedb.{NAME}.sync")],
    );
    let gone = scratch.0.join("gone.git");
    git(
        &clone,
        &[
            "config",
            &format!("sidedb.{NAME}.remote"),
            gone.to_str().unwrap(),
        ],
    );
    add(&clone, NAME, &["three"]);
    let listed = sidedb(&clone, &["listdbs"]);
    assert!(listed.status.success());
    assert_eq!(stdout(&listed), "tasks\t3 items\n");
    let warned = stderr(&listed);
    assert!(
        warned.starts_with("warning: tasks didn't sync: git ")
            && warned.ends_with("; it syncs again when due\n"),
        "{warned}"
    );
    // Backing off: the next command doesn't try again at once, and says nothing
    let listed = sidedb(&clone, &["listdbs"]);
    assert_eq!(stderr(&listed), "");
    // Asked for, it fails
    let failed = sidedb(&clone, &["sync", NAME]);
    assert_eq!(failed.status.code(), Some(1));
    assert!(
        stderr(&failed).starts_with("Error: syncing tasks: git ls-remote: "),
        "{}",
        stderr(&failed)
    );
}

/// The tab-separated fields of `status`'s one line, its trailing newline checked.
fn status_fields(clone: &Path) -> Vec<String> {
    let shown = sidedb(clone, &["status"]);
    assert!(shown.status.success(), "{}", stderr(&shown));
    assert_eq!(stderr(&shown), "");
    let out = stdout(&shown);
    assert_eq!(out.matches('\n').count(), 1, "{out}");
    out.trim_end().split('\t').map(str::to_owned).collect()
}

#[test]
fn status_shows_the_last_sync_a_failure_since_and_writes_waiting_and_syncs_nothing() {
    let scratch = Scratch::new("status");
    let clone = scratch.clone_dir("clone");
    add(&clone, NAME, &["one"]);
    // Never synced, the write waiting; and showing it synced nothing
    let fields = status_fields(&clone);
    assert_eq!(fields[..2], ["tasks", "never synced"], "{fields:?}");
    assert!(fields[2].starts_with("next sync "), "{fields:?}");
    assert_eq!(fields[3], "writes not shared yet");
    assert_eq!(fields.len(), 4);
    assert_eq!(remote_head(&scratch), "");

    // Synced: nothing waiting
    sidedb(&clone, &["sync"]);
    let fields = status_fields(&clone);
    assert!(
        fields[1].starts_with("synced ") && fields[1].ends_with(" UTC"),
        "{fields:?}"
    );
    assert!(fields[2].starts_with("next sync "), "{fields:?}");
    assert_eq!(fields.len(), 3);

    // Its remote gone: a command's sync fails, and status says when, how often and what git said; the remote's path
    // is git's own message, not a field of status
    let gone = scratch.0.join("gone.git");
    git(
        &clone,
        &[
            "config",
            &format!("sidedb.{NAME}.remote"),
            gone.to_str().unwrap(),
        ],
    );
    add(&clone, NAME, &["two"]);
    let listed = sidedb(&clone, &["listdbs"]);
    assert!(stderr(&listed).starts_with("warning: tasks didn't sync: "));
    let fields = status_fields(&clone);
    assert!(fields[1].starts_with("synced "), "{fields:?}");
    assert!(
        fields[2].starts_with("failed ") && fields[2].contains(" UTC (1 in a row): git "),
        "{fields:?}"
    );
    assert!(fields[3].starts_with("next sync "), "{fields:?}");
    assert_eq!(fields[4], "writes not shared yet");
    assert_eq!(fields.len(), 5);

    // Synced only when asked
    manual(&clone, NAME);
    assert_eq!(status_fields(&clone)[3], "syncs when asked (sidedb sync)");

    // A repository with nothing to sync with, by name
    let solo = scratch.solo_dir("solo");
    add(&solo, NAME, &["one"]);
    let shown = sidedb(&solo, &["status", "--db", NAME]);
    assert_eq!(
        stdout(&shown),
        "tasks\tnever synced\tcan't sync (sidedb sync says why)\twrites not shared yet\n"
    );
    // A database the clone doesn't hold, and a clone with none
    let ghost = sidedb(&solo, &["status", "--db", "ghost"]);
    assert_eq!(ghost.status.code(), Some(1));
    assert!(
        stderr(&ghost).starts_with("Error: reading how ghost syncs: "),
        "{}",
        stderr(&ghost)
    );
    let empty = scratch.solo_dir("empty");
    let shown = sidedb(&empty, &["status"]);
    assert!(shown.status.success());
    assert_eq!(
        (stdout(&shown), stderr(&shown)),
        (String::new(), "no database in this repository\n".to_owned())
    );
}

#[test]
fn a_repository_without_its_remote_syncs_nothing_and_says_so_when_asked() {
    let scratch = Scratch::new("solo");
    let solo = scratch.solo_dir("solo");
    add(&solo, NAME, &["one"]);
    // Every other command works as before, silently
    let listed = sidedb(&solo, &["listdbs"]);
    assert_eq!(stdout(&listed), "tasks\t1 item\n");
    assert_eq!(stderr(&listed), "");
    let synced = sidedb(&solo, &["sync"]);
    assert_eq!(synced.status.code(), Some(1));
    assert_eq!(
        stderr(&synced),
        "Error: syncing tasks: tasks can't sync: this clone has no remote origin (`git config sidedb.tasks.remote` names another)\n"
    );
    let empty = scratch.solo_dir("empty");
    let synced = sidedb(&empty, &["sync"]);
    assert_eq!(
        stderr(&synced),
        "Error: no database in this repository, and none shared by the one it syncs with\n"
    );
    // A name neither the clone nor its remote has
    let clone = scratch.clone_dir("clone");
    let ghost = sidedb(&clone, &["sync", "ghost"]);
    assert_eq!(ghost.status.code(), Some(1));
    assert_eq!(
        stderr(&ghost),
        "Error: syncing ghost: no database ghost in this repository, and none shared by the one it syncs with\n"
    );
    // ...and makes none
    assert_eq!(stdout(&sidedb(&clone, &["listdbs"])), "");
}

#[test]
fn wrong_arguments_print_the_usage() {
    let cases: [&[&str]; 6] = [
        &[],
        &["export"],
        &["export", "--yaml"],
        &["export", "--json", "not-an-id"],
        &["export", "--json", "--remote", "origin"],
        &["import", "--json"],
    ];
    for args in cases {
        let output = sidedb(Path::new("."), args);
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        // clap's error, then the usage or a pointer to --help
        let said = stderr(&output);
        assert!(
            said.starts_with("error: ") || said.starts_with("A git repository's"),
            "{args:?}: {said}"
        );
        assert!(
            said.contains("Usage: sidedb") || said.contains("--help"),
            "{args:?}: {said}"
        );
        assert_eq!(output.stdout.len(), 0, "{args:?}");
    }
}

#[test]
fn help_and_version_are_printed() {
    let help = stdout(&sidedb(Path::new("."), &["export", "--help"]));
    for flag in ["--json", "--db <NAME>", "[ID]...", "-C <FOLDER>"] {
        assert!(help.contains(flag), "{flag}: {help}");
    }
    for gone in ["--offline", "--remote"] {
        assert!(!help.contains(gone), "{gone}: {help}");
    }
    let main_help = stdout(&sidedb(Path::new("."), &["--help"]));
    for command in ["listdbs", "deletedb", "restoredb", "export", "log", "sync"] {
        assert!(main_help.contains(command), "{command}: {main_help}");
    }
    let listdbs_help = stdout(&sidedb(Path::new("."), &["listdbs", "--help"]));
    assert!(listdbs_help.contains("--include-deleted"), "{listdbs_help}");
    let export_help = stdout(&sidedb(Path::new("."), &["export", "--help"]));
    assert!(
        export_help.contains("--at <COMMIT or TAG>"),
        "{export_help}"
    );
    let log_help = stdout(&sidedb(Path::new("."), &["log", "--help"]));
    assert!(log_help.contains("--limit <N>"), "{log_help}");
    let version = sidedb(Path::new("."), &["--version"]);
    assert!(version.status.success());
    assert_eq!(
        stdout(&version),
        format!("sidedb {}\n", env!("CARGO_PKG_VERSION"))
    );
}
