//! The `sidedb` binary on real git, run as a user runs it (design §4.4): databases synced to a bare remote by
//! `GitTransport`, then listed and exported from clones, one of which never synced.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use sidedb::{Change, FieldType, GitTransport, ItemId, KindSchema, Schema, Store};

const DATA_REF: &str = "refs/app/data";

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
        let path = self.0.join(name);
        std::fs::create_dir_all(&path).unwrap();
        git(&path, &["init", "--quiet"]);
        git(
            &path,
            &["remote", "add", "origin", self.remote().to_str().unwrap()],
        );
        path
    }

    /// Syncs items with these titles to `data_ref` through a clone of its own; their IDs.
    fn database(&self, data_ref: &str, titles: &[&str]) -> Vec<ItemId> {
        let name = data_ref.replace('/', "-");
        let clone = self.clone_dir(&format!("writer-{name}"));
        let schema =
            Schema::new().kind("task", KindSchema::new().field("title", FieldType::Scalar));
        let mut store = Store::in_memory(schema).unwrap();
        let ids = titles
            .iter()
            .map(|title| {
                store
                    .put(Change::create("task").set("title", *title))
                    .unwrap()
            })
            .collect();
        let mut transport = GitTransport::new(&clone, "origin", data_ref)
            .unwrap()
            .with_author("sidedb test", "test@example.invalid");
        store.sync(&mut transport).unwrap();
        ids
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The IDs in an export, in its order.
fn exported(json: &str) -> Vec<ItemId> {
    json.lines()
        .filter_map(|line| line.strip_prefix("{\"id\":\"")?.get(..36)?.parse().ok())
        .collect()
}

#[test]
fn a_clone_that_never_synced_lists_and_exports_the_remotes_database_and_writes_no_ref() {
    let scratch = Scratch::new("one");
    let ids = scratch.database(DATA_REF, &["First", "Second"]);
    let clone = scratch.clone_dir("reader");

    // No application opened a database in this clone: listdbs lists none, the shared refs aside
    let listed = sidedb(&clone, &["listdbs"]);
    assert!(listed.status.success(), "{}", stderr(&listed));
    assert_eq!(stdout(&listed), "");
    assert_eq!(stderr(&listed), "no database in this repository\n");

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

    // One item, then both named, with --db
    let one = sidedb(&clone, &["export", "--json", &ids[1].to_string()]);
    assert_eq!(exported(&stdout(&one)), [ids[1]]);
    let both = sidedb(
        &clone,
        &[
            "export",
            "--json",
            "--db",
            DATA_REF,
            &ids[1].to_string(),
            &ids[0].to_string(),
        ],
    );
    assert_eq!(exported(&stdout(&both)), ids);

    // Read and never written: no ref, no sidedb folder
    assert_eq!(git(&clone, &["for-each-ref"]), "");
    assert!(!clone.join(".git/sidedb").exists());
}

#[test]
fn an_id_the_database_doesnt_hold_fails_naming_it_and_prints_nothing() {
    let scratch = Scratch::new("missing");
    let ids = scratch.database(DATA_REF, &["First"]);
    let clone = scratch.clone_dir("reader");
    let missing = "0190f0e0-1111-7000-8000-000000000001";
    let output = sidedb(&clone, &["export", "--json", &ids[0].to_string(), missing]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        stderr(&output),
        format!("Error: exporting refs/app/data: no item {missing}\n")
    );
    assert_eq!(stdout(&output), "");
}

#[test]
fn offline_the_clones_copy_from_its_last_sync_is_read() {
    let scratch = Scratch::new("offline");
    scratch.database(DATA_REF, &["First"]);
    let clone = scratch.clone_dir("reader");
    // Never synced: no copy
    let output = sidedb(&clone, &["export", "--json", "--offline"]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(stdout(&output), "");
    assert_eq!(
        stderr(&output),
        "Error: no database among the clone's copy of origin's refs, as its last sync left them (without --offline, the remote is read)\n"
    );
    // The writer's clone synced: its copy is read, under the remote's name for the ref
    let writer = scratch.0.join("writer-refs-app-data");
    let output = sidedb(
        &writer,
        &["export", "--json", "--offline", "--db", DATA_REF],
    );
    assert_eq!(exported(&stdout(&output)).len(), 1, "{}", stderr(&output));
    let output = sidedb(&writer, &["log", "--offline"]);
    assert_eq!(stdout(&output).lines().count(), 1, "{}", stderr(&output));
}

#[test]
fn several_databases_need_db_and_other_refs_are_no_databases() {
    let scratch = Scratch::new("several");
    let first = scratch.database(DATA_REF, &["A"]);
    let second = scratch.database("refs/other/data", &["B", "C"]);
    // A branch, and a ref of another tree: no database
    let work = scratch.clone_dir("work");
    git(
        &work,
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.invalid",
            "commit",
            "--allow-empty",
            "--quiet",
            "-m",
            "x",
        ],
    );
    git(
        &work,
        &[
            "push",
            "--quiet",
            "origin",
            "HEAD:refs/heads/main",
            "HEAD:refs/misc/notes",
        ],
    );
    let clone = scratch.clone_dir("reader");

    let output = sidedb(&clone, &["export", "--json"]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        stderr(&output),
        "Error: the refs of origin hold several databases, refs/app/data, refs/other/data: name one with --db\n"
    );
    assert_eq!(stdout(&output), "");

    for (data_ref, ids) in [(DATA_REF, &first), ("refs/other/data", &second)] {
        let output = sidedb(&clone, &["export", "--json", "--db", data_ref]);
        assert!(output.status.success(), "{}", stderr(&output));
        assert_eq!(&exported(&stdout(&output)), ids);
    }

    let output = sidedb(&clone, &["export", "--json", "--db", "refs/misc/notes"]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        stderr(&output),
        "Error: no database refs/misc/notes among the refs of origin: there are refs/app/data, refs/other/data\n"
    );
}

#[test]
fn a_remote_without_a_database_says_so() {
    let scratch = Scratch::new("none");
    let clone = scratch.clone_dir("reader");
    let output = sidedb(&clone, &["export", "--json"]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        stderr(&output),
        "Error: no database among the refs of origin\n"
    );
}

#[test]
fn another_folder_and_another_remote_are_named_by_argument() {
    let scratch = Scratch::new("args");
    scratch.database(DATA_REF, &["First"]);
    let clone = scratch.clone_dir("reader");
    git(&clone, &["remote", "rename", "origin", "upstream"]);
    // Run from elsewhere, with -C; the remote named by --remote
    let output = sidedb(
        &scratch.0,
        &[
            "-C",
            clone.to_str().unwrap(),
            "export",
            "--json",
            "--remote",
            "upstream",
        ],
    );
    assert_eq!(exported(&stdout(&output)).len(), 1, "{}", stderr(&output));
    // A remote by URL works the same
    let url = scratch.remote();
    let output = sidedb(&clone, &["log", "--remote", url.to_str().unwrap()]);
    assert_eq!(stdout(&output).lines().count(), 1, "{}", stderr(&output));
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

/// A database three syncs wrote, and a clone that never synced to read it from.
struct SyncedHistory {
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
    let schema = Schema::new().kind("task", KindSchema::new().field("title", FieldType::Scalar));
    let mut store = Store::in_memory(schema).unwrap();
    let sync = |store: &mut Store, message: &str| {
        let mut transport = GitTransport::new(&writer, "origin", DATA_REF)
            .unwrap()
            .with_author("Ada", "ada@example.com")
            .with_message(message);
        store.sync(&mut transport).unwrap();
    };
    let a = store
        .put(Change::create("task").set("title", "A1"))
        .unwrap();
    sync(&mut store, "first sync");
    let b = store
        .put(Change::create("task").set("title", "B1"))
        .unwrap();
    store.put(Change::update(a).set("title", "A2")).unwrap();
    sync(&mut store, "second sync");
    store.put(Change::update(b).set("title", "B2")).unwrap();
    sync(&mut store, "third sync");
    let commits: Vec<String> = git(&scratch.remote(), &["rev-list", DATA_REF])
        .lines()
        .map(str::to_owned)
        .collect();
    assert_eq!(commits.len(), 3, "a commit per sync");
    let mut at_second = [(a, "A2"), (b, "B1")];
    at_second.sort();
    let reader = scratch.clone_dir("reader");
    SyncedHistory {
        scratch,
        writer,
        reader,
        commits,
        at_second: at_second.iter().map(|(_, title)| *title).collect(),
    }
}

#[test]
fn the_log_lists_each_sync_newest_first() {
    // `_scratch` keeps the folders until the test ends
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
    let limited = sidedb(&reader, &["log", "--db", DATA_REF, "--limit", "1"]);
    assert_eq!(stdout(&limited).lines().count(), 1);
}

#[test]
fn export_at_reads_a_commit_or_a_tag_as_it_was() {
    let SyncedHistory {
        scratch,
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

    // At a tag on the remote, lightweight and annotated, fetched without writing a ref
    git(&scratch.remote(), &["tag", "v1", first]);
    git(
        &scratch.remote(),
        &[
            &IDENTITY[..],
            &["tag", "-a", "-m", "before the rename", "v2", second],
        ]
        .concat(),
    );
    for (tag, want) in [("v1", vec!["A1"]), ("v2", want_second.clone())] {
        let output = sidedb(&reader, &["export", "--json", "--at", tag]);
        assert!(output.status.success(), "{tag}: {}", stderr(&output));
        assert_eq!(titles(&stdout(&output)), want, "{tag}");
    }
    assert_eq!(git(&reader, &["for-each-ref"]), "", "no ref written");

    // Offline, a tag in the clone
    git(&writer, &["tag", "local-v1", first]);
    let output = sidedb(
        &writer,
        &["export", "--json", "--at", "local-v1", "--offline"],
    );
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(titles(&stdout(&output)), ["A1"]);
}

#[test]
fn export_at_refuses_what_isnt_the_databases_past() {
    let SyncedHistory {
        scratch: _scratch,
        writer,
        reader,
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
    git(
        &writer,
        &[
            "push",
            "--quiet",
            "origin",
            &format!("{not_a_database}:refs/tags/no-store"),
        ],
    );
    let cases = [
        ("v9", "v9: no such commit or tag".to_owned()),
        ("abcdef12", "abcdef12: no such commit or tag".to_owned()),
        // Not in the reader's clone yet: unknown
        (
            not_a_database.as_str(),
            format!("{not_a_database}: no such commit or tag"),
        ),
        (
            "no-store",
            "no-store: its tree holds no sidedb store (store.json)".to_owned(),
        ),
        // Fetched with the tag: known, and outside the database's history
        (
            not_a_database.as_str(),
            format!("{not_a_database}: the commit isn't in refs/app/data's history"),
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
        let output = sidedb(&reader, &["export", "--json", &format!("--at={rev}")]);
        assert_eq!(output.status.code(), Some(1), "{rev}");
        assert_eq!(
            stderr(&output),
            format!("Error: reading refs/app/data: {why}\n"),
            "{rev}"
        );
        assert_eq!(stdout(&output), "", "{rev}");
    }
}

#[test]
fn a_folder_that_isnt_a_clone_or_a_remote_that_isnt_there_fails_with_gits_message() {
    let scratch = Scratch::new("fails");
    let clone = scratch.clone_dir("reader");
    git(
        &clone,
        &[
            "remote",
            "set-url",
            "origin",
            scratch.0.join("gone.git").to_str().unwrap(),
        ],
    );
    let output = sidedb(&clone, &["export", "--json"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(
        stderr(&output).starts_with("Error: reading the refs of origin: git ls-remote: "),
        "{}",
        stderr(&output)
    );
    let output = sidedb(&scratch.0, &["log", "--offline"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(
        stderr(&output).starts_with("Error: reading the clone's copy of origin's refs"),
        "{}",
        stderr(&output)
    );
    // The database commands need a clone too, and say so with git's message
    for args in [
        &["listdbs"][..],
        &["deletedb", "tasks"],
        &["restoredb", "tasks"],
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

fn task_schema() -> Schema {
    Schema::new().kind("task", KindSchema::new().field("title", FieldType::Scalar))
}

/// The application in a clone: its `tasks` database, synced through origin.
fn app(clone: &Path) -> Store {
    Store::open_in_repository(clone, "tasks", task_schema()).unwrap()
}

fn sync_app(clone: &Path) -> Store {
    let mut store = app(clone);
    let mut transport = GitTransport::new(clone, "origin", DATA_REF)
        .unwrap()
        .with_author("sidedb test", "test@example.invalid");
    store.sync(&mut transport).unwrap();
    store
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
    let mut store = app(&a);
    for title in ["one", "two"] {
        store
            .put(Change::create("task").set("title", title))
            .unwrap();
    }
    drop(store);
    sync_app(&a);
    sync_app(&b);

    let listed = sidedb(&a, &["listdbs"]);
    assert_eq!(stdout(&listed), "tasks\t2 items\n", "{}", stderr(&listed));

    let deleted = sidedb(&a, &["deletedb", "tasks"]);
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
    let again = sidedb(&a, &["deletedb", "tasks"]);
    assert_eq!(again.status.code(), Some(1));
    assert_eq!(
        stderr(&again),
        "Error: deleting tasks: database tasks is deleted already: restore it, or write to it\n"
    );
    assert_eq!(titles_in(&app(&a)), Vec::<String>::new());

    // The application's next sync deletes it in the other clone too
    sync_app(&a);
    assert_eq!(titles_in(&sync_app(&b)), Vec::<String>::new());
    assert_eq!(
        stdout(&sidedb(&b, &["listdbs", "--include-deleted"])),
        "tasks\tdeleted\t2 items to restore\n"
    );

    // Restored from the other clone, and back in both after their syncs
    let restored = sidedb(&b, &["restoredb", "tasks"]);
    assert_eq!(
        stdout(&restored),
        "restored tasks: 2 items back\n",
        "{}",
        stderr(&restored)
    );
    assert_eq!(stdout(&sidedb(&b, &["listdbs"])), "tasks\t2 items\n");
    assert_eq!(titles_in(&sync_app(&b)), ["one", "two"]);
    assert_eq!(titles_in(&sync_app(&a)), ["one", "two"]);

    let again = sidedb(&b, &["restoredb", "tasks"]);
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
fn wrong_arguments_print_the_usage() {
    let cases: [&[&str]; 5] = [
        &[],
        &["export"],
        &["export", "--yaml"],
        &["export", "--json", "not-an-id"],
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
    for flag in [
        "--json",
        "--db <REF>",
        "[ID]...",
        "--offline",
        "--remote <REMOTE>",
        "-C <FOLDER>",
    ] {
        assert!(help.contains(flag), "{flag}: {help}");
    }
    let main_help = stdout(&sidedb(Path::new("."), &["--help"]));
    for command in ["listdbs", "deletedb", "restoredb", "export", "log"] {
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
