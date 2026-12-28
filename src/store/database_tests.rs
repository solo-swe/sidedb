//! The store on SQLite: its file and formats, and what only its index answers.

mod count_tests;
mod merge_props;
mod order_tests;
mod page_tests;

use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::Connection;

use super::sqlite::SqliteStorage;
use super::tests::author_tests::{T, ada, create, store_on, unstamped_document};
use super::*;
use crate::clock::FakeClock;
use crate::{FieldType, Lens, Order};

impl Store {
    pub(in crate::store) fn conn(&self) -> &Connection {
        self.storage.connection()
    }

    pub(in crate::store) fn search(&self, text: &str) -> Result<Vec<ItemId>> {
        Ok(self.matches(&SearchQuery::new(text))?.entries)
    }
}

fn schema() -> Schema {
    Schema::new().kind(
        "task",
        KindSchema::new()
            .field("title", FieldType::Scalar)
            .field("status", FieldType::Scalar),
    )
}

fn titled(store: &Store, id: ItemId) -> Option<Value> {
    store.get(id).unwrap()?.field("title").cloned()
}

fn store_by(author: Option<Author>) -> (Store, Arc<FakeClock>) {
    store_on(Box::new(SqliteStorage::in_memory().unwrap()), author)
}

fn tempdir() -> PathBuf {
    let dir = std::env::temp_dir().join(format!("sidedb-test-{}", ItemId::generate()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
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

/// What makes a file of this format one of each earlier format. What each had or lacked: 1 had no meta table, 2 no
/// remigrate table, 3 no change log or sync schedule, 4 no set-aside documents; 3 to 5 had the remigrate table and 4 and
/// 5 the change log's version, which 6 dropped; 4 to 6 had no commits in a concurrent write's row, which 7 added; 4 to 7
/// kept those rows, which 8 dropped, and had no mark in the change log for a change of an item's clashes; 4 to 8 didn't
/// tell a failure's kind; 4 to 9 had no sync under way.
fn undone_to_each_earlier_format() -> [(i64, String); 9] {
    const UNDER_WAY: &str = "ALTER TABLE sync_state DROP COLUMN sync_renewed; \
                             ALTER TABLE sync_state DROP COLUMN sync_started_after; \
                             UPDATE sync_state SET failure_time = 5, failure_message = 'offline';";
    const KIND: &str = "ALTER TABLE sync_state DROP COLUMN failure_kind;";
    const CLASHES: &str = "ALTER TABLE change_log DROP COLUMN clashes; \
                           CREATE TABLE change_conflicts (seq INTEGER NOT NULL, field TEXT NOT NULL, ours TEXT, \
                           theirs TEXT, kept TEXT, our_commit TEXT, their_commit TEXT) STRICT;";
    const REMIGRATE: &str = "CREATE TABLE remigrate (item TEXT PRIMARY KEY REFERENCES items (id), \
                             from_version INTEGER NOT NULL) STRICT;";
    const VERSION: &str = "ALTER TABLE change_log ADD COLUMN version INTEGER NOT NULL DEFAULT 0;";
    const COMMITS: &str = "ALTER TABLE change_conflicts DROP COLUMN our_commit; \
                           ALTER TABLE change_conflicts DROP COLUMN their_commit;";
    const CHANGES: &str = "DROP TABLE set_aside; DROP TABLE change_log; DROP TABLE sync_state;";
    let to_7 = format!("{UNDER_WAY} {KIND} {CLASHES}");
    let to_5 = format!("{to_7} {COMMITS} {REMIGRATE} {VERSION}");
    [
        (9, format!("{UNDER_WAY} PRAGMA user_version = 9;")),
        (8, format!("{UNDER_WAY} {KIND} PRAGMA user_version = 8;")),
        (7, format!("{to_7} PRAGMA user_version = 7;")),
        (6, format!("{to_7} {COMMITS} PRAGMA user_version = 6;")),
        (5, format!("{to_5} PRAGMA user_version = 5;")),
        (
            4,
            format!("{to_5} DROP TABLE set_aside; PRAGMA user_version = 4;"),
        ),
        (
            1,
            format!("{CHANGES} DROP TABLE meta; PRAGMA user_version = 1;"),
        ),
        (2, format!("{CHANGES} PRAGMA user_version = 2;")),
        (3, format!("{CHANGES} {REMIGRATE} PRAGMA user_version = 3;")),
    ]
}

#[test]
fn a_store_of_an_earlier_format_is_migrated() {
    for (format, undo) in undone_to_each_earlier_format() {
        let dir = tempdir();
        let path = dir.join("store");
        let id = create(
            &mut Store::open(&path, schema()).unwrap(),
            "From an earlier format",
        );
        let conn = Connection::open(database_in(&path)).unwrap();
        conn.execute_batch(&undo).unwrap();
        drop(conn);
        let store = Store::open(&path, schema()).unwrap();
        assert_eq!(
            titled(&store, id),
            Some(Value::Scalar("From an earlier format".into())),
            "format {format}"
        );
        let failure = store.storage.sync_record().unwrap().last_failure;
        assert_eq!(
            failure.map(|failure| (failure.time, failure.kind)),
            (format >= 4).then_some((5, crate::SyncFailureKind::Other)),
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

fn write_junk(path: &Path) {
    std::fs::create_dir_all(path).unwrap();
    std::fs::write(
        database_in(path),
        b"not a database, just some bytes long enough to have a header",
    )
    .unwrap();
}

#[test]
fn a_folder_that_holds_no_store_or_cant_be_made_is_refused() {
    let dir = tempdir();
    let path = dir.join("store");
    write_junk(&path);
    assert!(matches!(
        Store::open(&path, schema()),
        Err(Error::Storage(_))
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
    let (id, replica) = {
        let mut store = Store::open(&path, schema()).unwrap();
        (create(&mut store, "Kept"), store.replica())
    };
    assert!(database_in(&path).is_file());
    let store = Store::open(&path, schema()).unwrap();
    assert_eq!(titled(&store, id), Some(Value::Scalar("Kept".into())));
    assert_eq!(store.replica(), replica);
    let read = Store::open_read_only(&path).unwrap();
    assert_eq!(titled(&read, id), Some(Value::Scalar("Kept".into())));
    // Windows doesn't delete an open file
    drop((store, read));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_store_opened_read_only_leaves_its_file_as_it_is() {
    let dir = tempdir();
    let path = dir.join("store");
    let id = create(&mut Store::open(&path, schema()).unwrap(), "Readable");
    let before = std::fs::read(database_in(&path)).unwrap();

    let mut store = Store::open_read_only(&path).unwrap();
    assert_eq!(titled(&store, id), Some(Value::Scalar("Readable".into())));
    assert_eq!(store.query(&Query::kind("task")).unwrap(), [id]);
    assert!(matches!(
        store.put(Change::update(id).set("title", "No")),
        Err(Error::ReadOnly)
    ));
    drop(store);
    assert_eq!(std::fs::read(database_in(&path)).unwrap(), before);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_read_only_open_refuses_what_it_cant_read_as_is() {
    let dir = tempdir();
    // A store that isn't there isn't created
    let missing = dir.join("missing");
    assert!(matches!(
        Store::open_read_only(&missing),
        Err(Error::Storage(_))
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
    let junk = dir.join("junk");
    write_junk(&junk);
    assert!(matches!(
        Store::open_read_only(&junk),
        Err(Error::Storage(_))
    ));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn an_item_is_indexed_and_queried_by_the_names_of_the_stores_version() {
    let indexed = || schema().lens(Lens::new().index("task", "status").search("task", "title"));
    let mut old = Store::in_memory(indexed()).unwrap();
    let id = old
        .put(
            Change::create("task")
                .set("title", "Upgrade")
                .set("status", "todo"),
        )
        .unwrap();
    // The newer version renames the indexed field: its index has it under its own name
    let renamed = indexed().lens(Lens::new().rename_field("task", "status", "state"));
    let mut new = Store::in_memory(renamed).unwrap();
    new.merge(id, &old.snapshot(id)).unwrap().unwrap();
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
fn queries_filter_and_order_by_who_wrote_an_item_and_when() {
    let (mut store, clock) = store_by(Some(ada()));
    let first = create(&mut store, "first");
    clock.advance(Duration::from_secs(10));
    let second = create(&mut store, "second");
    let mut bobs = store.with_author(Author::new("Bob"));
    clock.advance(Duration::from_secs(10));
    bobs.put(Change::update(first).set("done", true)).unwrap();
    // One written before sidedb recorded who, and when
    let old = ItemId::generate();
    bobs.merge(old, &unstamped_document(old, "old", None))
        .unwrap()
        .unwrap();
    let store = bobs;

    let ids = |query: Query| store.query(&query).unwrap();
    assert_eq!(ids(Query::kind("task").created_by("Ada")), [first, second]);
    assert_eq!(
        ids(Query::kind("task").created_by("ada@example.com")),
        [first, second]
    );
    assert_eq!(ids(Query::kind("task").created_by("Bob")), []);
    assert_eq!(ids(Query::kind("task").last_updated_by("Bob")), [first]);
    assert_eq!(ids(Query::kind("task").last_updated_by("Ada")), [second]);
    // At the start, not at the end
    assert_eq!(
        ids(Query::kind("task").created_between(T, T + 10_000)),
        [first]
    );
    assert_eq!(
        ids(Query::kind("task").created_between(T + 1, T + 10_001)),
        [second]
    );
    assert_eq!(
        ids(Query::kind("task").last_updated_between(T + 20_000, i64::MAX)),
        [first]
    );
    assert_eq!(
        ids(Query::kind("task")
            .created_by("Ada")
            .last_updated_by("Bob")
            .eq("title", "first")),
        []
    );
    // Orders: one with no time after the others, both ways
    assert_eq!(ids(Query::kind("task")), {
        let mut all = vec![first, second, old];
        all.sort();
        all
    });
    assert_eq!(
        ids(Query::kind("task").order(Order::Creation)),
        [first, second, old]
    );
    assert_eq!(
        ids(Query::kind("task").order(Order::CreationNewestFirst)),
        [second, first, old]
    );
    assert_eq!(
        ids(Query::kind("task").order(Order::LastUpdate)),
        [second, first, old]
    );
    assert_eq!(
        ids(Query::kind("task")
            .order(Order::LastUpdateNewestFirst)
            .limit(1)),
        [first]
    );
    assert_eq!(
        ids(Query::kind("task").order(Order::Id)),
        ids(Query::kind("task"))
    );
}
