//! The encoding policy (S8, design §4.3): documents and a store file written by each pinned Loro version are kept in
//! `tests/fixtures/loro-<version>/`, and every later sidedb must read them as they were written.
//!
//! When `loro` is upgraded, write the new version's fixtures with
//! `cargo test --test encoding_fixtures -- --ignored write_fixtures_for_the_pinned_loro`, and commit them: the older
//! folders stay, and must still read.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use loro::{ExportMode, LoroDoc};
use sidedb::{
    Change, FieldType, FolderTransport, Item, ItemId, KindSchema, Query, Scalar, Schema, Store,
    Transport, Version,
};

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

fn schema() -> Schema {
    Schema::new().kind(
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

/// An item as sidedb reads it, one line per part, in a fixed order
fn dump(item: &Item) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "id {}", item.id());
    let _ = writeln!(out, "kind {}", item.kind());
    let _ = writeln!(out, "deleted {}", item.is_deleted());
    // Only for an item that records a version (design §2.6), so the fixtures written before versions read as they were
    if item.schema_version() > 0 {
        let _ = writeln!(
            out,
            "schema {} writable from {}",
            item.schema_version(),
            item.writable_from()
        );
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

fn temp(name: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "sidedb-fixture-{name}-{}-{nanos}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Reads a document as a sync would take it from another replica: checked, then merged into an empty store
fn read_document(id: ItemId, bytes: &[u8]) -> Item {
    let dir = temp("document");
    let mut folder = FolderTransport::new(&dir);
    let header = LoroDoc::decode_import_blob_meta(bytes, true).expect("a fixture's header reads");
    let version = Version::from_bytes(&header.partial_end_vv.encode()).unwrap();
    folder.store(id, bytes, &version, None).unwrap();
    let mut store = Store::in_memory(schema()).unwrap();
    let report = store.sync(&mut folder).unwrap();
    assert_eq!(report.refused, [], "{id}");
    let item = store.get(id).unwrap().expect("the fixture's item");
    std::fs::remove_dir_all(dir).unwrap();
    item
}

/// The database in a store's folder: sidedb's own name for it, no API. The fixtures keep a store's database as it was
/// written, so these tests follow the name when it changes.
fn database_in(folder: &Path) -> PathBuf {
    folder.join("0")
}

/// Every item of a store's database, read from a copy of it in a store's folder
fn read_store(file: &Path) -> String {
    let dir = temp("store");
    let folder = dir.join("store");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::copy(file, database_in(&folder)).unwrap();
    let store = Store::open(&folder, schema()).unwrap();
    let out = dump_store(&store);
    drop(store);
    std::fs::remove_dir_all(dir).unwrap();
    out
}

/// Every item of `store`, deleted ones too, in creation order
fn dump_store(store: &Store) -> String {
    let mut out = String::new();
    for id in store.query(&Query::all().with_deleted()).unwrap() {
        out.push_str(&dump(&store.get(id).unwrap().unwrap()));
    }
    out
}

/// What a fixture's `.txt` says, whatever line endings a checkout gave it
fn expected(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap().replace("\r\n", "\n")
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
        let mut cases = 0;
        for file in std::fs::read_dir(&dir).unwrap() {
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
                    assert_eq!(read_store(&file), expected(&txt), "{}", file.display());
                }
                _ => continue,
            }
            cases += 1;
        }
        assert!(cases >= 5, "{name} has {cases} fixtures");
    }
    // The pinned version's own fixtures are there: an upgrade writes them
    assert!(
        versions.iter().any(|v| v == loro::LORO_VERSION),
        "no fixtures for the pinned Loro {}: run the ignored write_fixtures_for_the_pinned_loro",
        loro::LORO_VERSION
    );
}

fn document_in(folder: &Path, id: ItemId) -> Vec<u8> {
    let name = id.to_string();
    std::fs::read(
        folder
            .join("items")
            .join(&name[name.len() - 2..])
            .join(format!("{name}.loro")),
    )
    .unwrap()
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
    std::fs::create_dir_all(&dir).unwrap();
    let work = temp("write");
    let shared = work.join("shared");
    let mut folder = FolderTransport::new(&shared);

    let mut a = Store::open(work.join("store"), schema()).unwrap();
    let mut b = Store::in_memory(schema()).unwrap();
    let dependency = a
        .put(Change::create("task").set("title", "A dependency"))
        .unwrap();
    let every = a
        .put(
            Change::create("task")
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
        )
        .unwrap();
    a.put(
        Change::update(every)
            .insert_text("description", 0, "Edited. ")
            .increment("votes", -1.0),
    )
    .unwrap();
    let deleted = a
        .put(Change::create("task").set("title", "Deleted"))
        .unwrap();
    a.put(Change::update(deleted).delete()).unwrap();
    let concurrent = a
        .put(
            Change::create("task")
                .set("title", "Concurrent")
                .set_text("description", "Base."),
        )
        .unwrap();
    a.sync(&mut folder).unwrap();
    b.sync(&mut folder).unwrap();
    a.put(
        Change::update(concurrent)
            .set("status", "a")
            .insert_text("description", 0, "A. "),
    )
    .unwrap();
    b.put(
        Change::update(concurrent)
            .set("status", "b")
            .push("notes", "from b"),
    )
    .unwrap();
    b.sync(&mut folder).unwrap();
    a.sync(&mut folder).unwrap();

    for (case, id) in [
        ("every-field", every),
        ("deleted", deleted),
        ("concurrent", concurrent),
    ] {
        write_case(&dir, case, &document_in(&shared, id), &a, id);
    }
    // The same document trimmed: a shallow snapshot at its current version
    let doc = LoroDoc::new();
    doc.import(&document_in(&shared, every)).unwrap();
    let shallow = doc
        .export(ExportMode::shallow_snapshot(&doc.oplog_frontiers()))
        .unwrap();
    write_case(&dir, "shallow", &shallow, &a, every);

    let all = dump_store(&a);
    drop(a);
    std::fs::copy(database_in(&work.join("store")), dir.join("store.sqlite")).unwrap();
    std::fs::write(dir.join("store.txt"), all).unwrap();
    std::fs::remove_dir_all(work).unwrap();
}

#[test]
#[ignore = "writes the versioned item's fixture once: run by hand when it's missing"]
fn write_the_versioned_fixture_for_the_pinned_loro() {
    let dir = fixtures().join(format!("loro-{}", loro::LORO_VERSION));
    assert!(
        !dir.join("versioned.loro").exists(),
        "the versioned fixture exists: fixtures are never rewritten"
    );
    let versioned = Schema::new().kind(
        "task",
        KindSchema::new()
            .field("title", FieldType::Scalar)
            .field("status", FieldType::Scalar)
            .version(2)
            .writable_from(1),
    );
    let mut store = Store::in_memory(versioned).unwrap();
    let id = store
        .put(
            Change::create("task")
                .set("title", "Versioned")
                .message("created at version 2"),
        )
        .unwrap();
    store.put(Change::update(id).set("status", "todo")).unwrap();
    let work = temp("versioned");
    let mut folder = FolderTransport::new(&work);
    store.sync(&mut folder).unwrap();
    write_case(&dir, "versioned", &document_in(&work, id), &store, id);
    std::fs::remove_dir_all(work).unwrap();
}

/// Writes `<case>.loro`, the document, and `<case>.txt`, the item as `store` reads it
fn write_case(dir: &Path, case: &str, bytes: &[u8], store: &Store, id: ItemId) {
    std::fs::write(dir.join(format!("{case}.loro")), bytes).unwrap();
    let item = dump(&store.get(id).unwrap().unwrap());
    std::fs::write(dir.join(format!("{case}.txt")), item).unwrap();
}
