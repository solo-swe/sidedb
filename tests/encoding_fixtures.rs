//! The encoding policy (S8, design §4.3): documents and a database file written by each pinned Loro version are kept
//! in `tests/fixtures/loro-<version>/`, and every later sidedb must read them as they were written.
//!
//! A document is read as a sync takes it from another replica: a remote's commit holds it where the git transport
//! stores one, and a new clone's database syncs it in. A database file is read as the one a clone keeps.
//!
//! When `loro` is upgraded, write the new version's fixtures with
//! `cargo test --test encoding_fixtures -- --ignored write_fixtures_for_the_pinned_loro`, and commit them: the older
//! folders stay, and must still read.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use loro::{ExportMode, LoroDoc};
use sidedb::{
    Change, Error, FieldType, Item, ItemId, Kind, KindSchema, Lens, Query, Scalar, SchemaChange,
    Settings, SyncMode,
};
use sidedb::{Database, GitRepository, Repository, RepositoryOptions, SyncOptions};

const NAME: &str = "fixture";
const DATA_REF: &str = "refs/sidedb/db/fixture";

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

fn schema() -> SchemaChange {
    SchemaChange::first().kind(
        "task",
        KindSchema::new()
            .field("title", FieldType::Scalar)
            .field("estimate", FieldType::Scalar)
            .field("done", FieldType::Scalar)
            .field("tags", FieldType::Scalar)
            .field("meta", FieldType::Scalar)
            .field("status", FieldType::Scalar)
            .field("description", FieldType::Text)
            .field("notes", FieldType::List)
            .field("votes", FieldType::Counter)
            .link("depends_on", ["task"])
            .index("status")
            .search("description"),
    )
}

/// Runs git in `dir` with `input` on its stdin, panicking with its stderr when it fails; returns its stdout
fn git_bytes(dir: &Path, args: &[&str], input: &[u8]) -> Vec<u8> {
    use std::io::Write as _;
    let mut child = Command::new("git")
        .current_dir(dir)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(input).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    output.stdout
}

fn git(dir: &Path, args: &[&str]) -> String {
    String::from_utf8(git_bytes(dir, args, b""))
        .unwrap()
        .trim()
        .to_owned()
}

/// A folder of the test's own, removed when dropped
struct Work(PathBuf);

impl Work {
    fn new(name: &str) -> Self {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "sidedb-fixture-{name}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn repository(&self, name: &str, bare: bool) -> PathBuf {
        let path = self.0.join(name);
        std::fs::create_dir_all(&path).unwrap();
        let mut args = vec!["init", "--quiet"];
        if bare {
            args.push("--bare");
        }
        git(&path, &args);
        path
    }

    /// A clone whose `origin` is `remote`, or with none
    fn clone(&self, name: &str, remote: Option<&Path>) -> PathBuf {
        let path = self.repository(name, false);
        if let Some(remote) = remote {
            git(
                &path,
                &["remote", "add", "origin", remote.to_str().unwrap()],
            );
        }
        path
    }
}

impl Drop for Work {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The clone's database `fixture`, made by the first open, syncing only when asked, at the fixtures' schema
fn open(clone: &Path) -> Database {
    let repo = GitRepository::open(&RepositoryOptions::new(clone)).unwrap();
    let db = match repo.create(NAME) {
        Ok(db) => db,
        Err(Error::DatabaseExists(_)) => repo.database(NAME).unwrap(),
        Err(error) => panic!("{error}"),
    };
    db.update(&Settings::new().sync(SyncMode::Manual)).unwrap();
    db.schema().update(&schema()).unwrap();
    db
}

fn sync(db: &Database) -> sidedb::SyncReport {
    db.sync_with(&SyncOptions::new().now()).unwrap().unwrap()
}

fn create(db: &Database, change: &Change) -> ItemId {
    db.items().create(&Kind::new("task"), change).unwrap()
}

fn get(db: &Database, id: ItemId) -> Item {
    db.items().show(&[id]).unwrap().next().unwrap().unwrap()
}

/// An item as sidedb reads it, one line per part, in a fixed order
fn dump(item: &Item) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "id {}", item.id());
    let _ = writeln!(out, "kind {}", item.kind());
    let _ = writeln!(out, "deleted {}", item.is_deleted());
    // Only for an item that records a version (ADR-004), so the fixtures written before versions read as they were
    if let Some(version) = item.schema_version() {
        let _ = writeln!(out, "schema {version}");
    }
    let fields: BTreeMap<&str, String> = item
        .fields()
        .map(|(name, value)| (name, format!("{value:?}")))
        .collect();
    for (name, value) in fields {
        let _ = writeln!(out, "field {name} {value}");
    }
    let links: BTreeMap<String, String> = item
        .links()
        .map(|(id, link)| (id.to_string(), format!("{link:?}")))
        .collect();
    for (id, link) in links {
        let _ = writeln!(out, "link {id} {link}");
    }
    out
}

/// Every item of `db`, deleted ones too, in creation order
fn dump_database(db: &Database) -> String {
    db.items()
        .list(&Query::all().with_deleted())
        .unwrap()
        .entries
        .iter()
        .map(dump)
        .collect()
}

/// Where the git transport stores the document of `id`, in the remote's tree
fn document_path(id: ItemId) -> String {
    let name = id.to_string();
    format!("items/{}/{name}.loro", &name[name.len() - 2..])
}

/// Pushes to `bare` a commit holding `bytes` as the document of `id`, as a replica's sync would have stored it
fn push_document(work: &Work, bare: &Path, id: ItemId, bytes: &[u8]) {
    let build = work.clone("build", None);
    let index = work.0.join("build-index");
    let index = index.to_str().unwrap();
    // Git with a throwaway index of its own
    let with_index = |args: &[&str]| {
        let output = Command::new("git")
            .current_dir(&build)
            .env("GIT_INDEX_FILE", index)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    };
    let store = String::from_utf8(git_bytes(
        &build,
        &["hash-object", "-w", "--stdin"],
        br#"{"format":1,"fan_out":2}"#,
    ))
    .unwrap();
    let document =
        String::from_utf8(git_bytes(&build, &["hash-object", "-w", "--stdin"], bytes)).unwrap();
    for (blob, path) in [
        (store.trim(), "store.json".to_owned()),
        (document.trim(), document_path(id)),
    ] {
        with_index(&[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("100644,{blob},{path}"),
        ]);
    }
    let tree = with_index(&["write-tree"]);
    let commit = git(
        &build,
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.invalid",
            "commit-tree",
            &tree,
            "-m",
            "a fixture",
        ],
    );
    git(
        &build,
        &[
            "push",
            "--quiet",
            bare.to_str().unwrap(),
            &format!("{commit}:{DATA_REF}"),
        ],
    );
}

/// Reads a document as a sync takes it from another replica: from a remote's commit, checked, then merged into a new
/// clone's database
fn read_document(id: ItemId, bytes: &[u8]) -> Item {
    let work = Work::new("document");
    let bare = work.repository("remote.git", true);
    push_document(&work, &bare, id, bytes);
    let db = open(&work.clone("reader", Some(&bare)));
    assert_eq!(sync(&db).refused, [], "{id}");
    get(&db, id)
}

/// The SQLite file of the clone's one database: sidedb's own name for it (`0`), in a folder of its own under
/// `.git/sidedb`, no API. The fixtures keep a database's file as it was written, so these tests follow the name when it
/// changes.
fn database_file(clone: &Path) -> PathBuf {
    let mut folders = vec![clone.join(".git").join("sidedb")];
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                folders.push(path);
            } else if path.file_name().is_some_and(|name| name == "0") {
                return path;
            }
        }
    }
    panic!("no database in {}", clone.display())
}

/// Every item of a database file, read as a clone's database whose file it is
fn read_database_file(file: &Path) -> String {
    let work = Work::new("store");
    let clone = work.clone("clone", None);
    // The database's folder, made by its first open, then its file replaced by the fixture
    drop(open(&clone));
    let kept = database_file(&clone);
    std::fs::copy(file, &kept).unwrap();
    dump_database(&open(&clone))
}

/// What a fixture's `.txt` says, whatever line endings a checkout gave it
fn expected(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap().replace("\r\n", "\n")
}

/// Reads every fixture of `dir`, each as it was written; how many it read
fn check_fixtures(dir: &Path) -> usize {
    let mut cases = 0;
    for file in std::fs::read_dir(dir).unwrap() {
        let file = file.unwrap().path();
        let txt = file.with_extension("txt");
        match file.extension().and_then(|e| e.to_str()) {
            Some("loro") => {
                let want = expected(&txt);
                let id: ItemId = want
                    .lines()
                    .next()
                    .unwrap()
                    .strip_prefix("id ")
                    .unwrap()
                    .parse()
                    .unwrap();
                let got = dump(&read_document(id, &std::fs::read(&file).unwrap()));
                assert_eq!(got, want, "{}", file.display());
            }
            Some("sqlite") => {
                assert_eq!(
                    read_database_file(&file),
                    expected(&txt),
                    "{}",
                    file.display()
                );
            }
            _ => continue,
        }
        cases += 1;
    }
    cases
}

#[test]
fn every_pinned_loros_fixtures_read_as_they_were_written() {
    let mut versions = Vec::new();
    for entry in std::fs::read_dir(fixtures()).unwrap() {
        let dir = entry.unwrap().path();
        let name = dir.file_name().unwrap().to_string_lossy().into_owned();
        let Some(version) = name.strip_prefix("loro-") else {
            continue;
        };
        versions.push(version.to_owned());
        let cases = check_fixtures(&dir);
        assert!(cases >= 5, "{name} has {cases} fixtures");
    }
    // The pinned version's own fixtures are there: an upgrade writes them
    assert!(
        versions.iter().any(|v| v == loro::LORO_VERSION),
        "no fixtures for the pinned Loro {}: run the ignored write_fixtures_for_the_pinned_loro",
        loro::LORO_VERSION
    );
}

#[test]
fn the_fixtures_this_sidedb_writes_read_as_written() {
    let work = Work::new("round-trip");
    let dir = work.0.join("loro-now");
    write_fixtures(&dir);
    write_versioned_fixture(&dir);
    assert_eq!(check_fixtures(&dir), 6);
}

/// The document of `id` in the remote's last commit
fn document_in(bare: &Path, id: ItemId) -> Vec<u8> {
    git_bytes(
        bare,
        &[
            "cat-file",
            "blob",
            &format!("{DATA_REF}:{}", document_path(id)),
        ],
        b"",
    )
}

#[test]
#[ignore = "writes the pinned Loro's fixtures: run by hand when loro is upgraded"]
fn write_fixtures_for_the_pinned_loro() {
    let dir = fixtures().join(format!("loro-{}", loro::LORO_VERSION));
    assert!(
        !dir.exists(),
        "{} exists: fixtures are never rewritten",
        dir.display()
    );
    write_fixtures(&dir);
}

/// Writes the fixtures of every field, a deleted item, concurrent edits, a trimmed document and a database file
fn write_fixtures(dir: &Path) {
    std::fs::create_dir_all(dir).unwrap();
    let work = Work::new("write");
    let bare = work.repository("remote.git", true);
    let clone_a = work.clone("a", Some(&bare));
    let (a, b) = (open(&clone_a), open(&work.clone("b", Some(&bare))));
    let dependency = create(&a, &Change::new().set("title", "A dependency"));
    let every = create(
        &a,
        &Change::new()
            .set("title", "Every field")
            .set("estimate", 2.5)
            .set("done", false)
            .set(
                "tags",
                Scalar::List(vec!["a".into(), Scalar::Int(7), Scalar::Null]),
            )
            .set(
                "meta",
                Scalar::Map(BTreeMap::from([
                    ("k".to_owned(), Scalar::from("v")),
                    ("n".to_owned(), Scalar::Int(-3)),
                ])),
            )
            .set("status", "todo")
            .set_text("description", "Text, with ünïcödé and a line\nbreak.")
            .push("notes", "first note")
            .push("notes", Scalar::Int(2))
            .increment("votes", 3.0)
            .link("depends_on", dependency)
            .message("created with every field"),
    );
    a.items()
        .update(
            every,
            get(&a, every).version(),
            &Change::new()
                .insert_text("description", 0, "Edited. ")
                .increment("votes", -1.0),
        )
        .unwrap();
    let deleted = create(&a, &Change::new().set("title", "Deleted"));
    a.items().delete(&[deleted], None).unwrap();
    let concurrent = create(
        &a,
        &Change::new()
            .set("title", "Concurrent")
            .set_text("description", "Base."),
    );
    sync(&a);
    sync(&b);
    a.items()
        .update(
            concurrent,
            get(&a, concurrent).version(),
            &Change::new()
                .set("status", "a")
                .insert_text("description", 0, "A. "),
        )
        .unwrap();
    b.items()
        .update(
            concurrent,
            get(&b, concurrent).version(),
            &Change::new().set("status", "b").push("notes", "from b"),
        )
        .unwrap();
    sync(&b);
    sync(&a);

    for (case, id) in [
        ("every-field", every),
        ("deleted", deleted),
        ("concurrent", concurrent),
    ] {
        write_case(dir, case, &document_in(&bare, id), &a, id);
    }
    // The same document trimmed: a shallow snapshot at its current version
    let doc = LoroDoc::new();
    doc.import(&document_in(&bare, every)).unwrap();
    let shallow = doc
        .export(ExportMode::shallow_snapshot(&doc.oplog_frontiers()))
        .unwrap();
    write_case(dir, "shallow", &shallow, &a, every);

    let all = dump_database(&a);
    drop((a, b));
    std::fs::copy(database_file(&clone_a), dir.join("store.sqlite")).unwrap();
    std::fs::write(dir.join("store.txt"), all).unwrap();
}

#[test]
#[ignore = "writes the versioned item's fixture once: run by hand when it's missing"]
fn write_the_versioned_fixture_for_the_pinned_loro() {
    let dir = fixtures().join(format!("loro-{}", loro::LORO_VERSION));
    assert!(
        !dir.join("versioned.loro").exists(),
        "the versioned fixture exists: fixtures are never rewritten"
    );
    write_versioned_fixture(&dir);
}

/// Writes the fixture of an item written at a second schema version
fn write_versioned_fixture(dir: &Path) {
    let work = Work::new("versioned");
    let bare = work.repository("remote.git", true);
    let repo = GitRepository::open(&RepositoryOptions::new(work.clone("a", Some(&bare)))).unwrap();
    let db = repo.create(NAME).unwrap();
    db.update(&Settings::new().sync(SyncMode::Manual)).unwrap();
    db.schema()
        .update(
            &SchemaChange::first()
                .kind("task", KindSchema::new().field("title", FieldType::Scalar)),
        )
        .unwrap();
    db.schema()
        .update(&SchemaChange::new(Lens::new().add_field(
            "task",
            "status",
            FieldType::Scalar,
            None,
        )))
        .unwrap();
    let id = create(
        &db,
        &Change::new()
            .set("title", "Versioned")
            .message("created at version 2"),
    );
    db.items()
        .update(
            id,
            get(&db, id).version(),
            &Change::new().set("status", "todo"),
        )
        .unwrap();
    sync(&db);
    write_case(dir, "versioned", &document_in(&bare, id), &db, id);
}

/// Writes `<case>.loro`, the document, and `<case>.txt`, the item as `db` reads it
fn write_case(dir: &Path, case: &str, bytes: &[u8], db: &Database, id: ItemId) {
    std::fs::write(dir.join(format!("{case}.loro")), bytes).unwrap();
    std::fs::write(dir.join(format!("{case}.txt")), dump(&get(db, id))).unwrap();
}
