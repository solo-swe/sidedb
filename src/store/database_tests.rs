mod author_tests;
mod clash_tests;
mod count_tests;
mod merge_props;
mod order_tests;
mod page_tests;

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use rusqlite::{Connection, Transaction, TransactionBehavior};

use super::*;
use crate::changes::Since;
use crate::clock::FakeClock;
use crate::{FieldType, Lens, LinkId, Mapping, Scalar, Value};

fn schema() -> Schema {
    Schema::new()
        .kind(
            "task",
            KindSchema::new()
                .field("title", FieldType::Scalar)
                .field("status", FieldType::Scalar)
                .field("description", FieldType::Text)
                .field("notes", FieldType::List)
                .field("votes", FieldType::Counter)
                .link("depends_on", ["task"])
                .link("mentions", Vec::<Kind>::new()),
        )
        .kind(
            "review",
            KindSchema::new().field("title", FieldType::Scalar),
        )
}

fn task(store: &mut Store, title: &str, description: &str) -> ItemId {
    store
        .put(
            Change::create("task")
                .set("title", title)
                .set("status", "todo")
                .set_text("description", description),
        )
        .unwrap()
}

fn field(store: &Store, id: ItemId, name: &str) -> Option<Value> {
    store.get(id).unwrap().unwrap().field(name).cloned()
}

#[allow(
    clippy::unnecessary_wraps,
    reason = "compared with what `field` returns"
)]
fn text(s: &str) -> Option<Value> {
    Some(Value::Text(s.to_owned()))
}

#[allow(
    clippy::unnecessary_wraps,
    reason = "compared with what `field` returns"
)]
fn scalar(s: impl Into<Scalar>) -> Option<Value> {
    Some(Value::Scalar(s.into()))
}

/// Both stores send each other the item's document, as a sync will
fn sync(a: &mut Store, b: &mut Store, id: ItemId) {
    let (from_a, from_b) = (a.snapshot(id), b.snapshot(id));
    a.merge(id, &from_b).unwrap().unwrap();
    b.merge(id, &from_a).unwrap().unwrap();
}

fn memory(schema: Schema) -> Store {
    Store::in_memory(schema).unwrap()
}

fn load(bytes: &[u8]) -> loro::LoroResult<LoroDoc> {
    let doc = LoroDoc::new();
    doc.import(bytes)?;
    Ok(doc)
}

fn replica_of(store: &Store, id: ItemId, schema: Schema) -> Store {
    let mut replica = memory(schema);
    replica.merge(id, &store.snapshot(id)).unwrap().unwrap();
    replica
}

#[test]
fn a_created_item_reads_back() {
    let mut store = memory(schema());
    let id = task(&mut store, "Sign-in page", "Signs people in.");
    let item = store.get(id).unwrap().unwrap();
    assert_eq!(item.id(), id);
    assert_eq!(item.kind(), &Kind::from("task"));
    assert!(!item.is_deleted());
    assert_eq!(item.field("title"), scalar("Sign-in page").as_ref());
    assert_eq!(item.field("description"), text("Signs people in.").as_ref());
    assert_eq!(item.field("notes"), None);
    assert_eq!(item.links().count(), 0);
}

#[test]
fn an_item_with_no_fields_reads_back() {
    let mut store = memory(schema());
    let id = store.put(Change::create("task")).unwrap();
    let item = store.get(id).unwrap().unwrap();
    assert_eq!(item.fields().count(), 0);
    assert_eq!(item.kind(), &Kind::from("task"));
}

#[test]
fn each_create_has_its_own_id() {
    let mut store = memory(schema());
    let a = task(&mut store, "a", "");
    let b = task(&mut store, "b", "");
    assert_ne!(a, b);
    assert_eq!(field(&store, a, "title"), scalar("a"));
    assert_eq!(field(&store, b, "title"), scalar("b"));
}

#[test]
fn a_missing_item_is_none() {
    let store = memory(schema());
    assert_eq!(store.get(ItemId::generate()).unwrap(), None);
}

#[test]
fn an_update_to_a_missing_item_is_refused() {
    let mut store = memory(schema());
    let id = ItemId::generate();
    let refused = store.put(Change::update(id).set("title", "x"));
    assert!(matches!(refused, Err(Error::ItemNotFound(missing)) if missing == id));
}

#[test]
fn an_unknown_kind_is_refused() {
    let mut store = memory(schema());
    let refused = store.put(Change::create("comment"));
    assert!(matches!(refused, Err(Error::UnknownKind(k)) if k == Kind::from("comment")));
}

#[test]
fn every_field_type_is_written_and_read() {
    let mut store = memory(schema());
    let id = task(&mut store, "T", "middle");
    store
        .put(
            Change::update(id)
                .set("status", "in_progress")
                .insert_text("description", 0, "the ")
                .insert_text("description", 10, " part")
                .push("notes", "first")
                .push("notes", Scalar::Int(2))
                .increment("votes", 3.0)
                .increment("votes", -1.0),
        )
        .unwrap();
    assert_eq!(field(&store, id, "status"), scalar("in_progress"));
    assert_eq!(field(&store, id, "description"), text("the middle part"));
    assert_eq!(
        field(&store, id, "notes"),
        Some(Value::List(vec!["first".into(), Scalar::Int(2)]))
    );
    assert_eq!(field(&store, id, "votes"), Some(Value::Counter(2.0)));
}

#[test]
fn set_text_replaces_the_text() {
    let mut store = memory(schema());
    let id = task(&mut store, "T", "old words here");
    store
        .put(Change::update(id).set_text("description", "new words"))
        .unwrap();
    assert_eq!(field(&store, id, "description"), text("new words"));
    store
        .put(Change::update(id).set_text("description", ""))
        .unwrap();
    assert_eq!(field(&store, id, "description"), text(""));
}

#[test]
fn text_positions_count_characters_not_bytes() {
    let mut store = memory(schema());
    let id = task(&mut store, "T", "çé✓");
    store
        .put(
            Change::update(id)
                .insert_text("description", 3, "!")
                .delete_text("description", 0, 1),
        )
        .unwrap();
    assert_eq!(field(&store, id, "description"), text("é✓!"));
}

#[test]
fn a_scalar_is_unset() {
    let mut store = memory(schema());
    let id = task(&mut store, "T", "");
    store.put(Change::update(id).unset("status")).unwrap();
    assert_eq!(field(&store, id, "status"), None);
}

#[test]
fn a_field_the_kind_lacks_is_refused() {
    let mut store = memory(schema());
    let refused = store.put(Change::create("review").set("status", "open"));
    assert!(
        matches!(refused, Err(Error::UnknownField { kind, field }) if kind == Kind::from("review") && field == "status")
    );
}

#[test]
fn a_field_written_as_another_type_is_refused() {
    let cases: [(Change, &str, FieldType, FieldType); 6] = [
        (
            Change::create("task").set("description", "x"),
            "description",
            FieldType::Text,
            FieldType::Scalar,
        ),
        (
            Change::create("task").set_text("title", "x"),
            "title",
            FieldType::Scalar,
            FieldType::Text,
        ),
        (
            Change::create("task").insert_text("notes", 0, "x"),
            "notes",
            FieldType::List,
            FieldType::Text,
        ),
        (
            Change::create("task").push("votes", 1),
            "votes",
            FieldType::Counter,
            FieldType::List,
        ),
        (
            Change::create("task").increment("title", 1.0),
            "title",
            FieldType::Scalar,
            FieldType::Counter,
        ),
        (
            Change::create("task").unset("notes"),
            "notes",
            FieldType::List,
            FieldType::Scalar,
        ),
    ];
    for (change, name, expected_actual, expected_written) in cases {
        let mut store = memory(schema());
        match store.put(change) {
            Err(Error::FieldTypeMismatch {
                field,
                actual,
                written,
            }) => {
                assert_eq!(
                    (field.as_str(), actual, written),
                    (name, expected_actual, expected_written)
                );
            }
            other => panic!("{name}: {other:?}"),
        }
    }
}

#[test]
fn a_text_edit_at_the_end_is_allowed_and_past_it_refused() {
    let mut store = memory(schema());
    let id = task(&mut store, "T", "abc");
    store
        .put(Change::update(id).insert_text("description", 3, "d"))
        .unwrap();
    store
        .put(Change::update(id).delete_text("description", 3, 1))
        .unwrap();
    assert_eq!(field(&store, id, "description"), text("abc"));

    let cases = [
        (Change::update(id).insert_text("description", 4, "x"), 4),
        (Change::update(id).delete_text("description", 2, 2), 4),
        (
            Change::update(id).delete_text("description", usize::MAX, 1),
            usize::MAX,
        ),
        // Positions count from the text as the change's earlier operations leave it
        (
            Change::update(id)
                .set_text("description", "")
                .insert_text("description", 1, "x"),
            1,
        ),
    ];
    for (change, expected) in cases {
        match store.put(change) {
            Err(Error::TextOutOfRange {
                field,
                position,
                len,
            }) => {
                assert_eq!(field, "description");
                assert_eq!(position, expected);
                assert!(len <= 3);
            }
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(field(&store, id, "description"), text("abc"));
}

#[test]
fn a_refused_change_writes_nothing() {
    let mut store = memory(schema());
    let id = task(&mut store, "T", "abc");
    let before = store.get(id).unwrap();
    let refused = store.put(
        Change::update(id)
            .set("title", "changed")
            .push("notes", "n")
            .set("nope", 1),
    );
    assert!(matches!(refused, Err(Error::UnknownField { .. })));
    assert_eq!(store.get(id).unwrap(), before);

    let refused_create = store.put(Change::create("task").set("title", "x").set("nope", 1));
    assert!(refused_create.is_err());
    assert_eq!(rows(&store, "items"), 1);
    assert_eq!(rows(&store, "item_index"), 1);
    assert_eq!(rows(&store, "updates"), 0);
}

fn rows(store: &Store, table: &str) -> i64 {
    store
        .conn()
        .query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))
        .unwrap()
}

#[test]
fn a_store_reopens_with_its_items() {
    let dir = tempdir();
    let path = dir.join("store");
    let id = {
        let mut store = Store::open(&path, schema()).unwrap();
        let id = task(&mut store, "T", "kept");
        store.put(Change::update(id).set("status", "done")).unwrap();
        id
    };
    let store = Store::open(&path, schema()).unwrap();
    assert_eq!(field(&store, id, "description"), text("kept"));
    assert_eq!(field(&store, id, "status"), scalar("done"));
    // Closed first: Windows doesn't delete a file that is open
    drop(store);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_store_of_a_later_format_is_refused() {
    let dir = tempdir();
    let path = dir.join("store");
    drop(Store::open(&path, schema()).unwrap());
    Connection::open(database_in(&path))
        .unwrap()
        .pragma_update(None, "user_version", sqlite::FORMAT + 1)
        .unwrap();
    let refused = Store::open(&path, schema());
    assert!(
        matches!(refused, Err(Error::NewerStoreFormat { found, supported }) if found == sqlite::FORMAT + 1 && supported == sqlite::FORMAT)
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_store_keeps_its_replica_across_opens_and_each_file_has_its_own() {
    let dir = tempdir();
    let path = dir.join("store");
    let first = Store::open(&path, schema()).unwrap().replica();
    assert_eq!(Store::open(&path, schema()).unwrap().replica(), first);
    assert_ne!(memory(schema()).replica(), first);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_store_of_an_earlier_format_is_migrated() {
    // What each format had or lacked: 1 had no meta table, 2 no remigrate table, 3 no change log or sync schedule, 4
    // no set-aside documents; 3 to 5 had the remigrate table and 4 and 5 the change log's version, which 6 dropped;
    // 4 to 6 had no commits in a concurrent write's row, which 7 added; 4 to 7 kept those rows, which 8 dropped, and
    // had no mark in the change log for a change of an item's clashes
    const CLASHES: &str = "ALTER TABLE change_log DROP COLUMN clashes; \
                           CREATE TABLE change_conflicts (seq INTEGER NOT NULL, field TEXT NOT NULL, ours TEXT, \
                           theirs TEXT, kept TEXT, our_commit TEXT, their_commit TEXT) STRICT;";
    const REMIGRATE: &str = "CREATE TABLE remigrate (item TEXT PRIMARY KEY REFERENCES items (id), \
                             from_version INTEGER NOT NULL) STRICT;";
    const VERSION: &str = "ALTER TABLE change_log ADD COLUMN version INTEGER NOT NULL DEFAULT 0;";
    const COMMITS: &str = "ALTER TABLE change_conflicts DROP COLUMN our_commit; \
                           ALTER TABLE change_conflicts DROP COLUMN their_commit;";
    const CHANGES: &str = "DROP TABLE set_aside; DROP TABLE change_log; DROP TABLE sync_state;";
    let earlier = [
        (7, format!("{CLASHES} PRAGMA user_version = 7;")),
        (6, format!("{CLASHES} {COMMITS} PRAGMA user_version = 6;")),
        (
            5,
            format!("{CLASHES} {COMMITS} {REMIGRATE} {VERSION} PRAGMA user_version = 5;"),
        ),
        (
            4,
            format!(
                "{CLASHES} {COMMITS} {REMIGRATE} {VERSION} DROP TABLE set_aside; PRAGMA user_version = 4;"
            ),
        ),
        (
            1,
            format!("{CHANGES} DROP TABLE meta; PRAGMA user_version = 1;"),
        ),
        (2, format!("{CHANGES} PRAGMA user_version = 2;")),
        (3, format!("{CHANGES} {REMIGRATE} PRAGMA user_version = 3;")),
    ];
    for (format, undo) in earlier {
        let dir = tempdir();
        let path = dir.join("store");
        let id = {
            let mut store = Store::open(&path, schema()).unwrap();
            task(&mut store, "Sign-in page", "From an earlier format.")
        };
        let conn = Connection::open(database_in(&path)).unwrap();
        conn.execute_batch(&undo).unwrap();
        drop(conn);
        let store = Store::open(&path, schema()).unwrap();
        assert_eq!(
            field(&store, id, "description"),
            text("From an earlier format."),
            "format {format}"
        );
        let replica = store.replica();
        drop(store);
        let conn = Connection::open(database_in(&path)).unwrap();
        let found: i64 = conn
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap();
        assert_eq!(found, sqlite::FORMAT, "format {format}");
        // What only the code migrations used is gone
        let gone: i64 = conn
            .query_row(
                "SELECT (SELECT count(*) FROM sqlite_schema WHERE name = 'remigrate')
                      + (SELECT count(*) FROM pragma_table_info('change_log') WHERE name = 'version')",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(gone, 0, "format {format}");
        let clashes: (i64, i64) = conn
            .query_row(
                "SELECT (SELECT count(*) FROM sqlite_schema WHERE name = 'change_conflicts'),
                        (SELECT count(*) FROM pragma_table_info('change_log') WHERE name = 'clashes')",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(clashes, (0, 1), "format {format}");
        // A log made by the migration starts empty, one of format 4 or 5 keeps its write and its schema's; no sync yet
        // either way
        let (logged, attempt): (i64, Option<i64>) = conn
            .query_row(
                "SELECT (SELECT count(*) FROM change_log), last_attempt FROM sync_state",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        let kept = if format >= 4 { 2 } else { 0 };
        assert_eq!((logged, attempt), (kept, None), "format {format}");
        drop(conn);
        assert_eq!(Store::open(&path, schema()).unwrap().replica(), replica);
        std::fs::remove_dir_all(dir).unwrap();
    }
}

fn set_loro_marker(path: &std::path::Path, version: &str) {
    Connection::open(database_in(path))
        .unwrap()
        .execute("UPDATE meta SET value = ?1 WHERE key = 'loro'", [version])
        .unwrap();
}

fn loro_marker(path: &std::path::Path) -> String {
    Connection::open(database_in(path))
        .unwrap()
        .query_row("SELECT value FROM meta WHERE key = 'loro'", [], |r| {
            r.get(0)
        })
        .unwrap()
}

#[test]
fn a_store_records_the_loro_that_writes_it() {
    let dir = tempdir();
    let path = dir.join("store");
    drop(Store::open(&path, schema()).unwrap());
    assert_eq!(loro_marker(&path), crate::encoding::LORO_VERSION);
    // An earlier Loro's store is this one's from now on
    set_loro_marker(&path, "0.1.0");
    let mut store = Store::open(&path, schema()).unwrap();
    task(&mut store, "T", "Written.");
    drop(store);
    assert_eq!(loro_marker(&path), crate::encoding::LORO_VERSION);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_store_a_later_loro_wrote_is_read_and_never_written() {
    let dir = tempdir();
    let path = dir.join("store");
    let id = {
        let mut store = Store::open(&path, schema()).unwrap();
        task(&mut store, "Sign-in page", "Readable.")
    };
    set_loro_marker(&path, "99.0.0");
    let mut store = Store::open(&path, schema()).unwrap();
    assert_eq!(field(&store, id, "description"), text("Readable."));
    assert_eq!(store.query(&crate::Query::kind("task")).unwrap(), [id]);
    let refused = store.put(Change::update(id).set("title", "No"));
    assert!(
        matches!(&refused, Err(Error::NewerLoro { found, .. }) if found == "99.0.0"),
        "{refused:?}"
    );
    let mut remote = crate::store::memory_transport_tests::MemoryTransport::default();
    assert!(matches!(
        store.sync(&mut remote),
        Err(Error::NewerLoro { .. })
    ));
    drop(store);
    assert_eq!(loro_marker(&path), "99.0.0");
    assert!(remote.items.is_empty());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_folder_that_holds_no_store_or_cant_be_made_is_refused() {
    let dir = tempdir();
    let path = dir.join("store");
    std::fs::create_dir_all(&path).unwrap();
    std::fs::write(
        database_in(&path),
        b"not a database, just some bytes long enough to have a header",
    )
    .unwrap();
    assert!(matches!(
        Store::open(&path, schema()),
        Err(Error::Sqlite(_))
    ));
    // A folder below a file can't be made
    let file = dir.join("a-file");
    std::fs::write(&file, b"").unwrap();
    let refused = Store::open(file.join("store"), schema());
    assert!(matches!(refused, Err(Error::Io(_))), "{refused:?}");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_store_is_kept_in_its_folder_and_found_there_again() {
    let dir = tempdir();
    let path = dir.join("deeper").join("store");
    let id = {
        let mut store = Store::open(&path, schema()).unwrap();
        task(&mut store, "Kept", "In the folder.")
    };
    assert!(database_in(&path).is_file());
    let store = Store::open(&path, schema()).unwrap();
    assert_eq!(field(&store, id, "description"), text("In the folder."));
    let read = Store::open_read_only(&path).unwrap();
    assert_eq!(field(&read, id, "description"), text("In the folder."));
    // Windows doesn't delete an open file
    drop((store, read));
    std::fs::remove_dir_all(dir).unwrap();
}

/// A folder of the test's own, under the system's temporary folder
fn tempdir() -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("sidedb-test-{}", ItemId::generate()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// The size of the item's stored snapshot
fn snapshot_size(store: &Store, id: ItemId) -> i64 {
    store
        .conn()
        .query_row(
            "SELECT length(snapshot) FROM items WHERE id = ?1",
            [id.to_string()],
            |r| r.get(0),
        )
        .unwrap()
}

fn pending_updates(store: &Store, id: ItemId) -> i64 {
    store.storage.item_state(id).unwrap().pending_updates
}

#[test]
fn a_write_to_a_small_item_leaves_no_pending_update() {
    let mut store = memory(schema());
    let id = task(&mut store, "T", "");
    for _ in 0..3 {
        store
            .put(Change::update(id).increment("votes", 1.0))
            .unwrap();
        assert_eq!(pending_updates(&store, id), 0);
    }
    assert!(snapshot_size(&store, id) <= documents::SMALL_SNAPSHOT);
    assert_eq!(field(&store, id, "votes"), Some(Value::Counter(3.0)));
}

#[test]
fn the_updates_an_earlier_sidedb_left_pending_are_read_and_folded_by_the_next_write() {
    let mut store = memory(schema());
    let id = task(&mut store, "T", "");
    let key = id.to_string();
    let snapshot: Vec<u8> = store
        .conn()
        .query_row("SELECT snapshot FROM items WHERE id = ?1", [&key], |r| {
            r.get(0)
        })
        .unwrap();
    let before = documents::load(&store.conn(), id)
        .unwrap()
        .unwrap()
        .oplog_vv();
    store
        .put(Change::update(id).increment("votes", 1.0))
        .unwrap();
    // As 0.5.0 stored that write: the snapshot from before it, and an update
    let update = documents::load(&store.conn(), id)
        .unwrap()
        .unwrap()
        .export(loro::ExportMode::updates(&before))
        .unwrap();
    store
        .conn()
        .execute(
            "UPDATE items SET snapshot = ?2 WHERE id = ?1",
            rusqlite::params![key, snapshot],
        )
        .unwrap();
    store
        .conn()
        .execute(
            "INSERT INTO updates (item, bytes) VALUES (?1, ?2)",
            rusqlite::params![key, update],
        )
        .unwrap();
    assert_eq!(field(&store, id, "votes"), Some(Value::Counter(1.0)));
    store
        .put(Change::update(id).increment("votes", 1.0))
        .unwrap();
    assert_eq!(pending_updates(&store, id), 0);
    assert_eq!(field(&store, id, "votes"), Some(Value::Counter(2.0)));
}

#[test]
fn writes_to_a_large_item_append_updates_until_they_are_folded() {
    let mut store = memory(schema());
    // IDs, as Loro compresses a text that repeats itself
    let text: String = (0..2_000).map(|_| ItemId::generate().to_string()).collect();
    let id = task(&mut store, "T", &text);
    assert!(snapshot_size(&store, id) > documents::SMALL_SNAPSHOT);
    assert_eq!(pending_updates(&store, id), 0);
    for n in 1..documents::FOLD_AT {
        store
            .put(Change::update(id).increment("votes", 1.0))
            .unwrap();
        assert_eq!(pending_updates(&store, id), n);
    }
    // The write that would make FOLD_AT pending updates folds them all into the snapshot instead
    store
        .put(Change::update(id).increment("votes", 1.0))
        .unwrap();
    assert_eq!(pending_updates(&store, id), 0);
    #[allow(clippy::cast_precision_loss, reason = "FOLD_AT is small")]
    let expected = documents::FOLD_AT as f64;
    assert_eq!(field(&store, id, "votes"), Some(Value::Counter(expected)));
}

#[test]
fn the_index_follows_the_tombstone() {
    let mut store = memory(schema());
    let id = task(&mut store, "T", "");
    let deleted = |store: &Store| -> bool {
        store
            .conn()
            .query_row(
                "SELECT deleted FROM item_index WHERE id = ?1",
                [id.to_string()],
                |r| r.get(0),
            )
            .unwrap()
    };
    assert!(!deleted(&store));
    store.put(Change::update(id).delete()).unwrap();
    assert!(deleted(&store));
    store.put(Change::update(id).restore()).unwrap();
    assert!(!deleted(&store));
}

#[test]
fn links_are_added_and_removed() {
    let mut store = memory(schema());
    let first = task(&mut store, "first", "");
    let second = task(&mut store, "second", "");
    let attrs = BTreeMap::from([("why".to_owned(), Scalar::from("needs it"))]);
    store
        .put(Change::update(second).link("depends_on", first).link_with(
            "mentions",
            first,
            attrs.clone(),
        ))
        .unwrap();
    let item = store.get(second).unwrap().unwrap();
    let links: Vec<_> = item.links().collect();
    assert_eq!(links.len(), 2);
    let mention = links.iter().find(|(_, l)| l.rel == "mentions").unwrap();
    assert_eq!(mention.1.target, first);
    assert_eq!(mention.1.attrs, attrs);

    let (dependency, _) = links.iter().find(|(_, l)| l.rel == "depends_on").unwrap();
    store
        .put(Change::update(second).unlink(*dependency))
        .unwrap();
    let left: Vec<_> = store
        .get(second)
        .unwrap()
        .unwrap()
        .links()
        .map(|(_, l)| l.rel.clone())
        .collect();
    assert_eq!(left, ["mentions"]);
}

#[test]
fn a_link_the_kind_lacks_is_refused() {
    let mut store = memory(schema());
    let id = task(&mut store, "T", "");
    let refused = store.put(Change::update(id).link("blocks", id));
    assert!(matches!(refused, Err(Error::UnknownRelation { rel, .. }) if rel == "blocks"));
}

#[test]
fn a_link_to_a_kind_the_relation_excludes_is_refused() {
    let mut store = memory(schema());
    let id = task(&mut store, "T", "");
    let review = store.put(Change::create("review")).unwrap();
    let refused = store.put(Change::update(id).link("depends_on", review));
    assert!(
        matches!(refused, Err(Error::LinkTargetKind { target, target_kind, .. }) if target == review && target_kind == Kind::from("review"))
    );
    // A relation without target kinds takes any
    store
        .put(Change::update(id).link("mentions", review))
        .unwrap();
}

#[test]
fn a_link_to_an_item_not_here_yet_is_allowed() {
    let mut store = memory(schema());
    let id = task(&mut store, "T", "");
    store
        .put(Change::update(id).link("depends_on", ItemId::generate()))
        .unwrap();
    assert_eq!(store.get(id).unwrap().unwrap().links().count(), 1);
}

#[test]
fn removing_a_link_the_item_lacks_is_refused() {
    let mut store = memory(schema());
    let id = task(&mut store, "T", "");
    let missing = LinkId::generate();
    let refused = store.put(Change::update(id).unlink(missing));
    assert!(
        matches!(refused, Err(Error::UnknownLink { item, link }) if item == id && link == missing)
    );
}

#[test]
fn an_item_is_deleted_and_restored() {
    let mut store = memory(schema());
    let id = task(&mut store, "T", "");
    store.put(Change::update(id).delete()).unwrap();
    let deleted = store.get(id).unwrap().unwrap();
    assert!(deleted.is_deleted());
    assert_eq!(deleted.field("title"), scalar("T").as_ref());
    store.put(Change::update(id).restore()).unwrap();
    assert!(!store.get(id).unwrap().unwrap().is_deleted());
}

#[test]
fn each_store_writes_as_its_own_peer() {
    let a = memory(schema());
    let b = memory(schema());
    assert_ne!(a.peer, b.peer);
}

#[test]
fn a_store_keeps_its_peer_across_writes() {
    let mut store = memory(schema());
    let id = task(&mut store, "T", "");
    store.put(Change::update(id).set("status", "done")).unwrap();
    let doc = load(&store.snapshot(id)).unwrap();
    let peers: Vec<_> = doc.oplog_vv().keys().copied().collect();
    assert_eq!(peers, [store.peer]);
}

#[test]
fn the_message_is_kept_in_the_history() {
    let mut store = memory(schema());
    let id = store
        .put(
            Change::create("task")
                .set("title", "T")
                .message("create the task"),
        )
        .unwrap();
    let doc = load(&store.snapshot(id)).unwrap();
    let change = doc
        .get_change(doc.oplog_frontiers().as_single().unwrap())
        .unwrap();
    // The application's message, as it gave it, after the stamp's line in the document, and alone in the history
    let raw = change.message.as_deref().unwrap();
    assert!(raw.starts_with("sidedb:by {\"at\":"), "{raw}");
    assert!(raw.ends_with("}\ncreate the task"), "{raw}");
    let commit = &store
        .history(id, &HistoryQuery::new())
        .unwrap()
        .unwrap()
        .revisions
        .entries[0];
    assert_eq!(commit.message.as_deref(), Some("create the task"));
}

#[test]
fn fields_a_newer_schema_wrote_are_carried_through() {
    let newer = Schema::new().kind(
        "task",
        KindSchema::new()
            .field("title", FieldType::Scalar)
            .field("estimate", FieldType::Scalar)
            .field("log", FieldType::Text),
    );
    let older = Schema::new().kind("task", KindSchema::new().field("title", FieldType::Scalar));
    let mut new_app = memory(newer);
    let id = new_app
        .put(
            Change::create("task")
                .set("title", "T")
                .set("estimate", 3)
                .set_text("log", "started"),
        )
        .unwrap();
    let mut old_app = replica_of(&new_app, id, older);

    // The older application reads the fields it doesn't know, writes what it knows, and refuses the rest
    assert_eq!(field(&old_app, id, "estimate"), scalar(3));
    old_app
        .put(Change::update(id).set("title", "Renamed"))
        .unwrap();
    assert!(matches!(
        old_app.put(Change::update(id).set("estimate", 5)),
        Err(Error::UnknownField { .. })
    ));

    sync(&mut new_app, &mut old_app, id);
    assert_eq!(field(&new_app, id, "title"), scalar("Renamed"));
    assert_eq!(field(&new_app, id, "estimate"), scalar(3));
    assert_eq!(field(&new_app, id, "log"), text("started"));
}

#[test]
fn merging_another_items_document_is_refused() {
    let mut store = memory(schema());
    let id = task(&mut store, "T", "");
    let other = task(&mut store, "U", "");
    let before = store.get(id).unwrap();
    let refused = store.merge(id, &store.snapshot(other)).unwrap();
    assert_eq!(refused, Err(crate::Refusal::WrongItem));
    assert_eq!(store.get(id).unwrap(), before);
}

// The spike's checks (design §7.1), on sidedb's API

#[test]
fn text_merged() {
    let mut a = memory(schema());
    let id = task(&mut a, "T", "The page signs people in.");
    let mut b = replica_of(&a, id, schema());
    a.put(Change::update(id).insert_text("description", 0, "Design: "))
        .unwrap();
    b.put(Change::update(id).set_text("description", "The page signs people in. With a password."))
        .unwrap();
    sync(&mut a, &mut b, id);
    let merged = text("Design: The page signs people in. With a password.");
    assert_eq!(field(&a, id, "description"), merged);
    assert_eq!(a.get(id).unwrap(), b.get(id).unwrap());
}

#[test]
fn deletion_merged() {
    let mut a = memory(schema());
    let id = task(&mut a, "T", "Old text.");
    let mut b = replica_of(&a, id, schema());
    a.put(Change::update(id).delete()).unwrap();
    b.put(
        Change::update(id)
            .set("title", "Renamed")
            .insert_text("description", 0, "New. "),
    )
    .unwrap();
    sync(&mut a, &mut b, id);
    let item = a.get(id).unwrap().unwrap();
    assert!(item.is_deleted());
    assert_eq!(item.field("title"), scalar("Renamed").as_ref());
    assert_eq!(item.field("description"), text("New. Old text.").as_ref());
    assert_eq!(Some(item), b.get(id).unwrap());
}

#[test]
fn appends_and_increments_on_both_sides_are_all_kept() {
    let mut a = memory(schema());
    let id = task(&mut a, "T", "");
    let mut b = replica_of(&a, id, schema());
    a.put(
        Change::update(id)
            .push("notes", "from a")
            .increment("votes", 1.0),
    )
    .unwrap();
    b.put(
        Change::update(id)
            .push("notes", "from b")
            .increment("votes", 2.0),
    )
    .unwrap();
    sync(&mut a, &mut b, id);
    let Some(Value::List(notes)) = field(&a, id, "notes") else {
        panic!()
    };
    assert_eq!(notes.len(), 2);
    assert_eq!(field(&a, id, "votes"), Some(Value::Counter(3.0)));
    assert_eq!(a.get(id).unwrap(), b.get(id).unwrap());
}

#[test]
fn links_added_on_both_sides_are_both_kept() {
    let mut a = memory(schema());
    let id = task(&mut a, "T", "");
    let mut b = replica_of(&a, id, schema());
    a.put(Change::update(id).link("mentions", ItemId::generate()))
        .unwrap();
    b.put(Change::update(id).link("mentions", ItemId::generate()))
        .unwrap();
    sync(&mut a, &mut b, id);
    assert_eq!(a.get(id).unwrap().unwrap().links().count(), 2);
    assert_eq!(a.get(id).unwrap(), b.get(id).unwrap());
}

#[test]
fn writes_with_one_message_are_revisions_of_their_own_unless_in_one_millisecond() {
    // Loro folds a peer's consecutive changes with one message into one (ADR-007). Each message starts with the
    // write's stamp, to the millisecond (SDB-39): only writes of one millisecond, by one author, fold
    let clock = Arc::new(FakeClock::at_millis(1_700_000_000_000));
    let mut store = memory(schema()).with_clock(clock.clone());
    let id = store
        .put(Change::create("task").set("title", "a").message("edit"))
        .unwrap();
    for title in ["b", "c"] {
        clock.advance(Duration::from_secs(1));
        store
            .put(Change::update(id).set("title", title).message("edit"))
            .unwrap();
    }
    for title in ["d", "e"] {
        store
            .put(Change::update(id).set("title", title).message("edit"))
            .unwrap();
    }
    let history = store.history(id, &HistoryQuery::new()).unwrap().unwrap();
    let operations: Vec<u32> = history
        .revisions
        .entries
        .iter()
        .map(|c| c.operations)
        .collect();
    // b: its title and its stamp; c, d and e, of one millisecond, folded: their titles, and the stamp once (a map
    // value set again to what it holds writes nothing)
    assert_eq!(&operations[1..], [2, 4], "{operations:?}");
}

#[test]
fn writes_of_one_millisecond_are_one_revision_on_every_replica_and_after_a_later_write() {
    let clock = Arc::new(FakeClock::at_millis(1_700_000_000_000));
    let mut writer = memory(schema()).with_clock(clock.clone());
    let id = task(&mut writer, "T", "");
    let mut synced = replica_of(&writer, id, schema());
    clock.advance(Duration::from_secs(1));
    for title in ["a", "b"] {
        writer
            .put(Change::update(id).set("title", title).message("edit"))
            .unwrap();
    }
    clock.advance(Duration::from_secs(1));
    writer
        .put(Change::update(id).set("title", "c").message("edit"))
        .unwrap();
    // The later write folded what the two of one millisecond left pending
    assert_eq!(pending_updates(&writer, id), 0);
    sync(&mut writer, &mut synced, id);
    let new = replica_of(&writer, id, schema());
    for (replica, store) in [("writer", &writer), ("synced", &synced), ("new", &new)] {
        let history = store.history(id, &HistoryQuery::new()).unwrap().unwrap();
        assert_eq!(history.revisions.entries.len(), 3, "{replica}");
    }
}

#[test]
fn a_field_written_empty_stays_through_a_second_write_of_its_millisecond() {
    let clock = Arc::new(FakeClock::at_millis(1_700_000_000_000));
    let mut store = memory(schema()).with_clock(clock);
    let id = task(&mut store, "T", "");
    store
        .put(Change::update(id).increment("votes", 0.0))
        .unwrap();
    let before = store.get(id).unwrap().unwrap();
    assert_eq!(before.field("description"), text("").as_ref());
    store.put(Change::update(id).set("title", "U")).unwrap();
    let after = store.get(id).unwrap().unwrap();
    assert_eq!(after.field("title"), scalar("U").as_ref());
    for (name, value) in before.fields().filter(|(name, _)| *name != "title") {
        assert_eq!(after.field(name), Some(value), "{name}");
    }
}

#[test]
fn the_history_holds_each_write_with_its_message_and_time() {
    let clock = Arc::new(FakeClock::at_millis(1_700_000_000_250));
    let mut store = memory(schema()).with_clock(clock.clone());
    let id = store
        .put(Change::create("task").set("title", "T").message("create"))
        .unwrap();
    clock.advance(Duration::from_secs(60));
    store
        .put(Change::update(id).set("status", "doing").message("start"))
        .unwrap();
    clock.advance(Duration::from_millis(1_500));
    store
        .put(
            Change::update(id)
                .set("status", "done")
                .push("notes", "n")
                .message("finish"),
        )
        .unwrap();
    let history = store.history(id, &HistoryQuery::new()).unwrap().unwrap();
    assert!(!history.trimmed);
    let messages: Vec<_> = history
        .revisions
        .entries
        .iter()
        .map(|c| c.message.as_deref())
        .collect();
    assert_eq!(messages, [Some("create"), Some("start"), Some("finish")]);
    let operations: Vec<_> = history
        .revisions
        .entries
        .iter()
        .map(|c| c.operations)
        .collect();
    // id, kind, title, the writer's schema version and the stamps of its creation and latest change; status and the
    // stamp; status, the note and the stamp (the version, the same, isn't written again)
    assert_eq!(operations, [6, 2, 3]);
    for commit in &history.revisions.entries {
        assert_eq!(commit.peer, store.peer);
        assert_eq!(commit.author, None);
    }
    // The store's clock, to the millisecond, from each commit's stamp
    let times: Vec<_> = history.revisions.entries.iter().map(|c| c.time).collect();
    assert_eq!(
        times,
        [
            Some(1_700_000_000_250),
            Some(1_700_000_060_250),
            Some(1_700_000_061_750)
        ]
    );
    let changed: Vec<_> = history
        .revisions
        .entries
        .iter()
        .map(|c| c.changed.clone().unwrap())
        .collect();
    assert_eq!(
        changed,
        [vec!["title"], vec!["status"], vec!["notes", "status"]]
    );
    assert!(
        history
            .revisions
            .entries
            .windows(2)
            .all(|w| w[0].lamport < w[1].lamport)
    );
}

#[test]
fn a_missing_item_has_no_history() {
    let store = memory(schema());
    assert_eq!(
        store
            .history(ItemId::generate(), &HistoryQuery::new())
            .unwrap(),
        None
    );
}

#[test]
fn a_merged_history_holds_both_replicas_commits() {
    let mut a = memory(schema());
    let id = a
        .put(
            Change::create("task")
                .set("title", "T")
                .message("a creates"),
        )
        .unwrap();
    let mut b = replica_of(&a, id, schema());
    a.put(Change::update(id).set("status", "a").message("a edits"))
        .unwrap();
    b.put(Change::update(id).push("notes", "b").message("b edits"))
        .unwrap();
    sync(&mut a, &mut b, id);
    let history = a.history(id, &HistoryQuery::new()).unwrap().unwrap();
    assert_eq!(
        history,
        b.history(id, &HistoryQuery::new()).unwrap().unwrap()
    );
    let mut messages: Vec<_> = history
        .revisions
        .entries
        .iter()
        .filter_map(|c| c.message.clone())
        .collect();
    messages.sort();
    assert_eq!(messages, ["a creates", "a edits", "b edits"]);
    let peers: BTreeSet<u64> = history.revisions.entries.iter().map(|c| c.peer).collect();
    assert_eq!(peers, BTreeSet::from([a.peer, b.peer]));
}

#[test]
fn a_store_opened_read_only_reads_and_changes_nothing() {
    let dir = tempdir();
    let path = dir.join("store");
    let id = {
        let mut store = Store::open(&path, schema()).unwrap();
        task(&mut store, "Sign-in page", "Readable.")
    };
    let before = std::fs::read(database_in(&path)).unwrap();

    let mut store = Store::open_read_only(&path).unwrap();
    assert_eq!(field(&store, id, "description"), text("Readable."));
    assert_eq!(store.query(&Query::kind("task")).unwrap(), [id]);
    assert_eq!(
        store
            .history(id, &HistoryQuery::new())
            .unwrap()
            .unwrap()
            .revisions
            .entries
            .len(),
        1
    );
    assert!(matches!(
        store.put(Change::update(id).set("title", "No")),
        Err(Error::ReadOnly)
    ));
    let mut remote = crate::store::memory_transport_tests::MemoryTransport::default();
    assert!(matches!(store.sync(&mut remote), Err(Error::ReadOnly)));
    drop(store);

    assert_eq!(std::fs::read(database_in(&path)).unwrap(), before);
    assert!(remote.items.is_empty());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_read_only_open_refuses_what_it_cant_read_as_is() {
    let dir = tempdir();
    // A store that isn't there isn't created
    let missing = dir.join("missing");
    assert!(matches!(
        Store::open_read_only(&missing),
        Err(Error::Sqlite(_))
    ));
    assert!(!missing.exists());
    // Another format than this sidedb's
    let path = dir.join("store");
    drop(Store::open(&path, schema()).unwrap());
    let set_format = |format: i64| {
        Connection::open(database_in(&path))
            .unwrap()
            .pragma_update(None, "user_version", format)
            .unwrap();
    };
    set_format(sqlite::FORMAT + 1);
    assert!(matches!(
        Store::open_read_only(&path),
        Err(Error::NewerStoreFormat { .. })
    ));
    set_format(sqlite::FORMAT - 1);
    assert!(matches!(
        Store::open_read_only(&path),
        Err(Error::OlderStoreFormat { found, current }) if found == sqlite::FORMAT - 1 && current == sqlite::FORMAT
    ));
    // Not a database
    let junk = dir.join("junk");
    std::fs::create_dir_all(&junk).unwrap();
    std::fs::write(
        database_in(&junk),
        b"not a database at all, not even close to one",
    )
    .unwrap();
    assert!(matches!(
        Store::open_read_only(&junk),
        Err(Error::Sqlite(_))
    ));
    std::fs::remove_dir_all(dir).unwrap();
}

/// The tasks of the first version: a title and a status
fn first_version() -> Schema {
    Schema::new().kind(
        "task",
        KindSchema::new()
            .field("title", FieldType::Scalar)
            .field("status", FieldType::Scalar),
    )
}

/// The next version: the status is called a state, and a task gets a priority
fn second_version() -> Schema {
    first_version().lens(
        Lens::new()
            .rename_field("task", "status", "state")
            .add_field("task", "priority", FieldType::Scalar, None),
    )
}

/// The version the item's last write recorded
fn written_at(store: &Store, id: ItemId) -> Option<VersionId> {
    store.get(id).unwrap().unwrap().schema_version().cloned()
}

#[test]
fn every_write_records_the_writers_version_in_the_item() {
    let mut new = memory(second_version());
    let id = new.put(Change::create("task").set("title", "T")).unwrap();
    assert_eq!(written_at(&new, id).as_ref(), new.schema_version());
    let doc = load(&new.snapshot(id)).unwrap();
    assert_eq!(
        doc.get_map(SCHEMA)
            .get(VERSION)
            .map(|v| v.into_value().unwrap()),
        Some(LoroValue::from(new.schema_version().unwrap().as_str()))
    );
    // An older application's write is its version's: the item reads at each one's
    let mut old = replica_of(&new, id, first_version());
    old.put(Change::update(id).set("status", "done")).unwrap();
    assert_eq!(written_at(&old, id).as_ref(), old.schema_version());
    assert_ne!(old.schema_version(), new.schema_version());
    new.merge(id, &old.snapshot(id)).unwrap().unwrap();
    assert_eq!(field(&new, id, "state"), scalar("done"));
    assert_eq!(field(&new, id, "status"), None);
    // The commit holds the application's message alone
    let commits = new
        .history(id, &HistoryQuery::new())
        .unwrap()
        .unwrap()
        .revisions
        .entries;
    assert!(commits.iter().all(|c| c.message.is_none()), "{commits:?}");
}

#[test]
fn an_item_another_version_wrote_is_written_by_this_one() {
    let mut new = memory(second_version());
    let id = new
        .put(
            Change::create("task")
                .set("state", "todo")
                .set("priority", 2),
        )
        .unwrap();
    let mut old = replica_of(&new, id, first_version());
    // A newer version wrote it: the older application sees the state as its status, not the priority, and writes the item all the same
    assert_eq!(field(&old, id, "status"), scalar("todo"));
    assert_eq!(field(&old, id, "priority"), scalar(2));
    old.put(Change::update(id).set("status", "done").delete())
        .unwrap();
    new.merge(id, &old.snapshot(id)).unwrap().unwrap();
    let item = new.get(id).unwrap().unwrap();
    assert!(item.is_deleted());
    assert_eq!(item.field("state"), scalar("done").as_ref());
    assert_eq!(item.field("priority"), scalar(2).as_ref());
}

#[test]
fn an_item_is_indexed_and_queried_by_the_names_of_the_stores_version() {
    let indexed =
        |schema: Schema| schema.lens(Lens::new().index("task", "status").search("task", "title"));
    let mut old = memory(indexed(first_version()));
    let id = old
        .put(
            Change::create("task")
                .set("title", "Upgrade")
                .set("status", "todo"),
        )
        .unwrap();
    // The newer version renames the indexed field: its index has it under its own name
    let renamed =
        indexed(first_version()).lens(Lens::new().rename_field("task", "status", "state"));
    let mut new = replica_of(&old, id, renamed);
    assert_eq!(
        new.query(&Query::kind("task").eq("state", "todo")).unwrap(),
        [id]
    );
    assert_eq!(
        new.query(&Query::kind("task").eq("status", "todo"))
            .unwrap(),
        Vec::<ItemId>::new()
    );
    assert_eq!(new.search("upgrade").unwrap(), [id]);
    // Each writes on, and the other merges it
    new.put(Change::update(id).set("state", "done")).unwrap();
    old.merge(id, &new.snapshot(id)).unwrap().unwrap();
    assert_eq!(
        old.query(&Query::kind("task").eq("status", "done"))
            .unwrap(),
        [id]
    );
}

#[test]
fn a_document_with_a_malformed_version_is_merged_and_records_none() {
    let mut store = memory(first_version());
    let id = store.put(Change::create("task")).unwrap();
    let doc = load(&store.snapshot(id)).unwrap();
    doc.get_map(SCHEMA)
        .insert(VERSION, "not a version")
        .unwrap();
    doc.commit();
    let bytes = doc.export(loro::ExportMode::snapshot()).unwrap();
    let mut other = memory(first_version());
    assert!(other.merge(id, &bytes).unwrap().is_ok());
    assert_eq!(written_at(&other, id), None);
}

fn chain(store: &Store) -> crate::schema::SchemaChain {
    versions::stored(&store.conn()).unwrap()
}

#[test]
fn a_store_adds_its_schemas_versions_to_the_database_with_its_first_write_once() {
    let dir = tempdir();
    let path = dir.join("db");
    let ids: BTreeSet<VersionId> = second_version()
        .entries()
        .unwrap()
        .iter()
        .map(|(id, _)| id.clone())
        .collect();
    assert_eq!(ids.len(), 2);
    let record = |store: &Store| {
        documents::load_set_aside(&store.conn(), ItemId::DATABASE)
            .unwrap()
            .map(|doc| doc.oplog_vv())
    };
    // Opened, it writes nothing
    let mut store = Store::open(&path, second_version()).unwrap();
    assert!(chain(&store).entries.is_empty());
    assert_eq!(record(&store), None);
    // Its first write adds them, in one commit of the database's record
    store.put(Change::create("task")).unwrap();
    assert_eq!(
        chain(&store)
            .entries
            .keys()
            .cloned()
            .collect::<BTreeSet<_>>(),
        ids
    );
    let written = record(&store);
    store.put(Change::create("task")).unwrap();
    assert_eq!(record(&store), written);
    drop(store);
    // A store opened on it again has nothing to add
    let mut again = Store::open(&path, second_version()).unwrap();
    again.put(Change::create("task")).unwrap();
    assert_eq!(record(&again), written);
    drop(again);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_database_opens_only_with_a_schema_that_starts_from_its_first_version() {
    let dir = tempdir();
    let path = dir.join("db");
    let write = |schema: Schema| {
        let mut store = Store::open(&path, schema).unwrap();
        store.put(Change::create("task")).unwrap();
        store.schema_version().cloned()
    };
    write(first_version());
    // A later version of the same schema opens it, and adds its version with its first write
    let head = write(second_version());
    // An older one too: the database keeps every version
    drop(Store::open(&path, first_version()).unwrap());
    // Another first version doesn't: a schema changes by a lens
    let other = Schema::new().kind("note", KindSchema::new());
    let first = other.entries().unwrap()[0].0.clone();
    assert!(matches!(
        Store::open(&path, other),
        Err(Error::SchemaChangeRefused(reason)) if reason.contains(&first.to_string())
    ));
    // A schema with no version at all opens, adds none, and knows no kind
    let mut empty = Store::open(&path, Schema::new()).unwrap();
    assert_eq!(empty.schema_version(), None);
    assert!(matches!(
        empty.put(Change::create("task")),
        Err(Error::UnknownKind(_))
    ));
    drop(empty);
    // The database's own schema is its head
    let stored = Store::open(&path, Schema::stored()).unwrap();
    assert_eq!(stored.schema_version().cloned(), head);
    assert!(
        stored
            .schema
            .get(&Kind::new("task"))
            .unwrap()
            .spec("state")
            .is_some()
    );
    drop(stored);
    let reader = Store::open_read_only(&path).unwrap();
    assert_eq!(reader.schema_version().cloned(), head);
    drop(reader);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_record_that_does_not_read_holds_no_versions() {
    let mut store = memory(first_version());
    let tx = Transaction::new_unchecked(store.conn(), TransactionBehavior::Immediate).unwrap();
    documents::write_set_aside(&tx, ItemId::DATABASE, &LoroDoc::new()).unwrap();
    tx.commit().unwrap();
    assert_eq!(chain(&store).entries.len(), 0);
    // Writes go on; what the store publishes into it reads no better (a sync refuses such a record, which names no
    // item, so only a damaged file holds one)
    store.put(Change::create("task")).unwrap();
    assert_eq!(chain(&store).entries.len(), 0);
}

#[test]
fn a_schema_whose_lens_does_not_apply_is_refused_when_opened() {
    let schema = first_version().lens(Lens::new().rename_field("task", "nowhere", "x"));
    assert!(matches!(
        Store::in_memory(schema),
        Err(Error::LensRefused { op: 0, .. })
    ));
}

#[test]
fn a_database_with_a_version_this_sidedb_cant_read_is_read_and_never_written() {
    let dir = tempdir();
    let path = dir.join("db");
    let id = {
        let mut store = Store::open(&path, first_version()).unwrap();
        let id = store.put(Change::create("task").set("title", "T")).unwrap();
        // A later sidedb's version, with an operation this one doesn't know
        let tx = Transaction::new_unchecked(store.conn(), TransactionBehavior::Immediate).unwrap();
        let json = r#"{"parent":null,"lens":[{"op":"split_field"}]}"#;
        let name = VersionId::of(json.as_bytes());
        let source = crate::changes::ChangeSource::Write;
        deletion::write_record(&tx, store.committer(), source, "later", |fields| {
            fields.insert(&format!("schema:{name}"), json)?;
            Ok(())
        })
        .unwrap();
        tx.commit().unwrap();
        // A store open before the version came (another process wrote it, or a sync brought it) builds no version on
        // a chain it can't read
        assert!(matches!(
            store.set_schema(&SchemaChange::new(Lens::new())),
            Err(Error::UnreadableSchema(1))
        ));
        id
    };
    let mut store = Store::open(&path, first_version()).unwrap();
    assert_eq!(field(&store, id, "title"), scalar("T"));
    // What `db show` says: the version it can't read, beside the one it reads at
    assert_eq!(store.unreadable_schema_versions().unwrap(), 1);
    assert!(store.schema_version().is_some());
    assert!(matches!(
        store.put(Change::update(id).set("title", "U")),
        Err(Error::UnreadableSchema(1))
    ));
    assert!(matches!(
        store.set_schema(&SchemaChange::new(Lens::new())),
        Err(Error::UnreadableSchema(1))
    ));
    drop(store);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_store_at_the_databases_head_follows_a_head_another_store_added() {
    let dir = tempdir();
    let path = dir.join("db");
    let mut app = Store::open(&path, first_version()).unwrap();
    let id = app
        .put(Change::create("task").set("status", "todo"))
        .unwrap();
    let mut stored = Store::open(&path, Schema::stored()).unwrap();
    let first = stored.schema_version().cloned();
    // Another store on the file adds a version that indexes the status: the store at the head takes it in when it
    // next looks, and its index has what it had
    let lens = Lens::new().index("task", "status");
    let next = app.set_schema(&SchemaChange::new(lens)).unwrap();
    assert_eq!(stored.schema_version().cloned(), first);
    stored.changes(Since::Now, Duration::ZERO).unwrap();
    assert_eq!(stored.schema_version(), Some(&next));
    assert_eq!(
        stored
            .query(&Query::kind("task").eq("status", "todo"))
            .unwrap(),
        [id]
    );
    // An application's store stays at its own version
    app.changes(Since::Now, Duration::ZERO).unwrap();
    assert_eq!(app.schema_version().cloned(), first);

    // A later sidedb's version: the store at the head may no longer write, as one opened then
    let tx = Transaction::new_unchecked(app.conn(), TransactionBehavior::Immediate).unwrap();
    let json = r#"{"parent":null,"lens":[{"op":"split_field"}]}"#;
    let name = VersionId::of(json.as_bytes());
    let source = crate::changes::ChangeSource::Write;
    deletion::write_record(&tx, app.committer(), source, "later", |fields| {
        fields.insert(&format!("schema:{name}"), json)?;
        Ok(())
    })
    .unwrap();
    tx.commit().unwrap();
    stored.changes(Since::Now, Duration::ZERO).unwrap();
    assert!(matches!(
        stored.put(Change::update(id).set("status", "done")),
        Err(Error::UnreadableSchema(1))
    ));
    drop((app, stored));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_schema_change_adds_a_version_after_its_parent() {
    let dir = tempdir();
    let path = dir.join("db");
    let mut store = Store::open(&path, first_version()).unwrap();
    let first = store.schema_version().unwrap().clone();
    let lens = Lens::new().rename_field("task", "status", "state");
    let id = store.set_schema(&SchemaChange::new(lens.clone())).unwrap();
    assert_eq!(chain(&store).heads(), std::slice::from_ref(&id));
    // This store stays at its own version
    assert_eq!(store.schema_version(), Some(&first));
    // An application whose code has the same lens is at the same version, and adds nothing
    let built = Store::in_memory(first_version().lens(lens.clone())).unwrap();
    assert_eq!(built.schema_version(), Some(&id));
    // The same change again is the same version: nothing new
    assert_eq!(
        store
            .set_schema(&SchemaChange::new(lens).parent(first.clone()))
            .unwrap(),
        id
    );
    assert_eq!(chain(&store).entries.len(), 2);
    // A change from the first version again makes a second head; a change without a parent can't choose then
    let other = Lens::new().add_field("task", "due", FieldType::Scalar, None);
    let second = store
        .set_schema(&SchemaChange::new(other).parent(first.clone()))
        .unwrap();
    let mut heads = vec![id, second];
    heads.sort();
    assert_eq!(chain(&store).heads(), heads);
    assert!(matches!(
        store.set_schema(&SchemaChange::new(Lens::new())),
        Err(Error::SeveralSchemaHeads(found)) if found == heads
    ));
    // A store of the database's own schema opens at the last head
    drop(store);
    let reader = Store::open(&path, Schema::stored()).unwrap();
    assert_eq!(reader.schema_version(), heads.last());
    drop(reader);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_schema_change_is_refused_for_what_it_cannot_be() {
    let mut empty = memory(Schema::stored());
    let lens = || Lens::new().add_field("task", "due", FieldType::Scalar, None);
    // No schema yet: its kinds first, then lenses
    assert!(matches!(
        empty.set_schema(&SchemaChange::new(lens())),
        Err(Error::SchemaChangeRefused(_))
    ));
    let kinds =
        SchemaChange::from_json(r#"{"kinds":{"task":{"fields":{"title":"scalar"}}}}"#).unwrap();
    let first = empty.set_schema(&kinds).unwrap();
    assert_eq!(chain(&empty).heads(), std::slice::from_ref(&first));
    // The same first schema adds nothing; another is refused
    assert_eq!(empty.set_schema(&kinds).unwrap(), first);
    let other =
        SchemaChange::from_json(r#"{"kinds":{"task":{"fields":{"name":"scalar"}}}}"#).unwrap();
    assert!(matches!(
        empty.set_schema(&other),
        Err(Error::SchemaChangeRefused(_))
    ));
    // As does a lens from a parent once applied
    let due = SchemaChange::new(lens()).parent(first.clone());
    let second = empty.set_schema(&due).unwrap();
    assert_eq!(empty.set_schema(&due).unwrap(), second);
    assert_eq!(chain(&empty).heads(), std::slice::from_ref(&second));
    // A parent the database lacks, a lens that doesn't apply, kinds it doesn't lead to
    let unknown: VersionId = "0123456789abcdef0123456789abcdef".parse().unwrap();
    assert!(matches!(
        empty.set_schema(&SchemaChange::new(lens()).parent(unknown.clone())),
        Err(Error::UnknownSchemaVersion(found)) if found == unknown
    ));
    assert!(matches!(
        empty.set_schema(&SchemaChange::new(
            Lens::new().drop_field("task", "nowhere", None)
        )),
        Err(Error::LensRefused { op: 0, .. })
    ));
    let expected = SchemaChange::from_json(
        r#"{"lens":[{"op":"add_field","kind":"task","field":"due","type":"scalar"}],"kinds":{"task":{"fields":{"title":"scalar"}}}}"#,
    )
    .unwrap()
    .parent(first.clone());
    // Checked against what it leads to though the version is there
    assert!(matches!(
        empty.set_schema(&expected),
        Err(Error::SchemaMismatch(_))
    ));
    let matching = SchemaChange::from_json(
        r#"{"lens":[{"op":"add_field","kind":"task","field":"due","type":"scalar"}],"kinds":{"task":{"fields":{"due":"scalar","title":"scalar"}}}}"#,
    )
    .unwrap()
    .parent(first.clone());
    assert_eq!(empty.set_schema(&matching).unwrap(), second);
    // Never in a store that may not write
    let dir = tempdir();
    drop(Store::open(dir.join("db"), first_version()).unwrap());
    let mut reader = Store::open_read_only(dir.join("db")).unwrap();
    assert!(matches!(
        reader.set_schema(&SchemaChange::new(lens())),
        Err(Error::ReadOnly)
    ));
    drop(reader);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_new_field_with_a_dropped_fields_name_never_reads_its_data() {
    let mut old = memory(first_version());
    let id = old
        .put(Change::create("task").set("status", "old data"))
        .unwrap();
    let schema = first_version().lens(
        Lens::new()
            .drop_field("task", "status", Some("unknown".into()))
            .add_field("task", "status", FieldType::Scalar, None),
    );
    let mut new = replica_of(&old, id, schema);
    assert_eq!(field(&new, id, "status"), None);
    new.put(Change::update(id).set("status", "new data"))
        .unwrap();
    assert_eq!(field(&new, id, "status"), scalar("new data"));
    // The older version reads its own status, as it was
    old.merge(id, &new.snapshot(id)).unwrap().unwrap();
    assert_eq!(field(&old, id, "status"), scalar("old data"));
}

#[test]
fn an_item_written_without_a_dropped_field_reads_its_backwards_default_at_an_older_version() {
    let dir = tempdir();
    let path = dir.join("db");
    let dropped =
        first_version().lens(Lens::new().drop_field("task", "status", Some("unknown".into())));
    let (created, kept) = {
        let mut new = Store::open(&path, dropped).unwrap();
        let created = new.put(Change::create("task")).unwrap();
        (created, new.put(Change::create("task")).unwrap())
    };
    // The older version learns the default from the database's versions
    let mut old = Store::open(&path, first_version()).unwrap();
    assert_eq!(field(&old, created, "status"), scalar("unknown"));
    // An item it writes the field of reads its value
    old.put(Change::update(kept).set("status", "set")).unwrap();
    assert_eq!(field(&old, kept, "status"), scalar("set"));
    // An application of the first version alone doesn't know it
    assert_eq!(
        field(
            &replica_of(&old, created, first_version()),
            created,
            "status"
        ),
        None
    );
    drop(old);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_renamed_kinds_items_keep_the_name_they_were_created_with() {
    let mut old = memory(first_version());
    let id = old.put(Change::create("task").set("title", "T")).unwrap();
    let renamed = first_version().lens(Lens::new().rename_kind("task", "todo"));
    let mut new = replica_of(&old, id, renamed);
    let item = new.get(id).unwrap().unwrap();
    assert_eq!(item.kind().as_str(), "todo");
    assert_eq!(new.query(&Query::kind("todo")).unwrap(), [id]);
    // A new item is created as the kind's first name, so the older version reads it too
    let created = new.put(Change::create("todo").set("title", "N")).unwrap();
    let doc = load(&new.snapshot(created)).unwrap();
    assert_eq!(
        doc.get_map(ITEM)
            .get("kind")
            .map(|v| v.into_value().unwrap()),
        Some(LoroValue::from("task"))
    );
    old.merge(created, &new.snapshot(created)).unwrap().unwrap();
    assert_eq!(field(&old, created, "title"), scalar("N"));
}

#[test]
fn a_renamed_text_field_is_edited_by_its_new_name() {
    let schema = || Schema::new().kind("task", KindSchema::new().field("body", FieldType::Text));
    let mut old = memory(schema());
    let id = old
        .put(Change::create("task").set_text("body", "abc"))
        .unwrap();
    let mut new = replica_of(
        &old,
        id,
        schema().lens(Lens::new().rename_field("task", "body", "text")),
    );
    new.put(Change::update(id).insert_text("text", 3, "d"))
        .unwrap();
    assert!(matches!(
        new.put(Change::update(id).insert_text("text", 9, "x")),
        Err(Error::TextOutOfRange { .. })
    ));
    old.merge(id, &new.snapshot(id)).unwrap().unwrap();
    assert_eq!(field(&old, id, "body"), text("abcd"));
}

/// The first version, whose owner becomes a list of owners in the next
fn converted() -> (Schema, Schema) {
    let old = Schema::new().kind("task", KindSchema::new().field("owner", FieldType::Scalar));
    let new = old.clone().lens(Lens::new().convert_field(
        "task",
        "owner",
        FieldType::List,
        Mapping::Wrap,
        Mapping::Head,
    ));
    (old, new)
}

fn list(entries: &[&str]) -> Value {
    Value::List(entries.iter().map(|e| Scalar::from(*e)).collect())
}

#[test]
fn a_converted_field_reads_the_latest_write_at_either_version() {
    let (old_schema, new_schema) = converted();
    let mut old = memory(old_schema);
    let id = old.put(Change::create("task").set("owner", "ada")).unwrap();
    let mut new = replica_of(&old, id, new_schema);
    // Written at the older version only: wrapped
    assert_eq!(field(&new, id, "owner"), Some(list(&["ada"])));
    // Written at the newer: the older reads its first entry
    new.put(Change::update(id).push("owner", "bob")).unwrap();
    assert_eq!(field(&new, id, "owner"), Some(list(&["ada", "bob"])));
    old.merge(id, &new.snapshot(id)).unwrap().unwrap();
    assert_eq!(field(&old, id, "owner"), scalar("ada"));
    // The older writes after: its value is the latest, and the newer reads it wrapped
    old.put(Change::update(id).set("owner", "cy")).unwrap();
    new.merge(id, &old.snapshot(id)).unwrap().unwrap();
    assert_eq!(field(&new, id, "owner"), Some(list(&["cy"])));
    // The newer writes on from what it reads: the list it held is replaced before its push
    new.put(Change::update(id).push("owner", "dee")).unwrap();
    assert_eq!(field(&new, id, "owner"), Some(list(&["cy", "dee"])));
    old.merge(id, &new.snapshot(id)).unwrap().unwrap();
    assert_eq!(field(&old, id, "owner"), scalar("cy"));
    // An unset at the older version reads as no list at the newer
    old.put(Change::update(id).unset("owner")).unwrap();
    new.merge(id, &old.snapshot(id)).unwrap().unwrap();
    assert_eq!(field(&new, id, "owner"), None);
    // The newer writes on from that: the list it held is emptied first, so the older's unset isn't undone
    let unset = new
        .history(id, &HistoryQuery::new())
        .unwrap()
        .unwrap()
        .revisions
        .entries
        .iter()
        .max_by_key(|c| c.lamport)
        .unwrap()
        .id;
    new.put(Change::update(id).push("owner", "eve")).unwrap();
    assert_eq!(field(&new, id, "owner"), Some(list(&["eve"])));
    old.merge(id, &new.snapshot(id)).unwrap().unwrap();
    assert_eq!(field(&old, id, "owner"), scalar("eve"));
    // The newer empties its list (going back to the unset): the older key is unset too
    new.revert_item(id, unset).unwrap();
    assert_eq!(field(&new, id, "owner"), Some(list(&[])));
    old.merge(id, &new.snapshot(id)).unwrap().unwrap();
    assert_eq!(field(&old, id, "owner"), None);
}

#[test]
fn a_concurrent_write_to_a_converted_field_is_reported_by_its_name_once() {
    let old = Schema::new().kind("task", KindSchema::new().field("status", FieldType::Scalar));
    let table = |pairs: &[(&str, &str)]| {
        Mapping::Table(
            pairs
                .iter()
                .map(|(a, b)| (Scalar::from(*a), Scalar::from(*b)))
                .collect(),
        )
    };
    let new = old.lens(Lens::new().convert_field(
        "task",
        "status",
        FieldType::Scalar,
        table(&[("todo", "open")]),
        table(&[("open", "todo")]),
    ));
    let mut a = memory(new.clone());
    let id = a.put(Change::create("task").set("status", "open")).unwrap();
    let mut b = replica_of(&a, id, new);
    a.put(Change::update(id).set("status", "closed")).unwrap();
    b.put(Change::update(id).set("status", "done")).unwrap();
    let writes = a.merge(id, &b.snapshot(id)).unwrap().unwrap();
    // Both wrote the field's own key and the older one: one write, by the field's name
    let fields: Vec<&str> = writes.iter().map(|w| w.field.as_str()).collect();
    assert_eq!(fields, ["status"]);
    let kept = writes[0].kept.clone().map(Value::Scalar);
    assert_eq!(field(&a, id, "status"), kept);
}
