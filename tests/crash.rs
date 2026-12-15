//! A write killed midway leaves its document and its index rows both written or neither (design §4.1).
//!
//! The test runs its own binary again as a writer that never stops, kills it at a random moment, and checks the file;
//! twenty times. Each write carries a large text, so a kill most often lands inside a transaction.

use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use sidedb::{Change, FieldType, ItemId, KindSchema, Schema, Store};

const WRITER_ENV: &str = "SIDEDB_CRASH_WRITER";
const ROUNDS: u32 = 20;

fn schema() -> Schema {
    Schema::new().kind(
        "note",
        KindSchema::new()
            .field("body", FieldType::Text)
            .field("n", FieldType::Scalar)
            .link("after", ["note"]),
    )
}

/// The writer: runs only when the test below starts it, and writes until it is killed
#[test]
#[ignore = "run by a_killed_write_leaves_both_or_neither, never alone"]
fn crash_writer() {
    let Ok(path) = std::env::var(WRITER_ENV) else {
        return;
    };
    let mut store = Store::open(&path, schema()).unwrap();
    let body = "a line of a long note\n".repeat(2_000);
    let mut last: Option<ItemId> = None;
    for n in 0_i64..=i64::MAX {
        let mut change = Change::create("note")
            .set_text("body", body.clone())
            .set("n", n);
        if let Some(previous) = last {
            change = change.link("after", previous);
            // And an update, so pending updates and folds are killed midway too
            store
                .put(
                    Change::update(previous)
                        .insert_text("body", 0, "edited ")
                        .set("n", -n),
                )
                .unwrap();
        }
        last = Some(store.put(change).unwrap());
        if n % 7 == 0 {
            store.put(Change::update(last.unwrap()).delete()).unwrap();
        }
    }
}

#[test]
fn a_killed_write_leaves_both_or_neither() {
    let dir = std::env::temp_dir().join(format!("sidedb-crash-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("items.sqlite");
    let exe = std::env::current_exe().unwrap();
    for round in 0..ROUNDS {
        let mut writer = Command::new(&exe)
            .args(["crash_writer", "--exact", "--ignored", "--nocapture"])
            .env(WRITER_ENV, &path)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        std::thread::sleep(Duration::from_millis(50 + random_below(250)));
        writer.kill().unwrap();
        writer.wait().unwrap();
        check(&path, round);
    }
    let written: i64 = rusqlite::Connection::open(&path)
        .unwrap()
        .query_row("SELECT count(*) FROM items", [], |r| r.get(0))
        .unwrap();
    assert!(
        written > i64::from(ROUNDS),
        "the writers wrote only {written} items"
    );
    std::fs::remove_dir_all(dir).unwrap();
}

/// The file after a kill: every item has its index row and no index row lacks its item, every document loads, and
/// the index's kind, tombstone and version agree with it
fn check(path: &Path, round: u32) {
    let db = rusqlite::Connection::open(path).unwrap();
    let count = |sql: &str| -> i64 { db.query_row(sql, [], |r| r.get(0)).unwrap() };
    let items = count("SELECT count(*) FROM items");
    assert_eq!(
        count("SELECT count(*) FROM items WHERE id NOT IN (SELECT id FROM item_index)"),
        0,
        "round {round}: an item without its index row"
    );
    assert_eq!(
        count("SELECT count(*) FROM item_index WHERE id NOT IN (SELECT id FROM items)"),
        0,
        "round {round}: an index row without its item"
    );
    assert_eq!(
        count("SELECT count(*) FROM updates WHERE item NOT IN (SELECT id FROM items)"),
        0,
        "round {round}: an update without its item"
    );

    let store = Store::open(path, schema()).unwrap();
    let mut stmt = db
        .prepare(
            "SELECT i.id, i.version, x.kind, x.deleted FROM items i JOIN item_index x USING (id)",
        )
        .unwrap();
    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, Vec<u8>>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, bool>(3)?,
            ))
        })
        .unwrap();
    let mut seen = 0;
    for row in rows {
        let (id, version, kind, deleted) = row.unwrap();
        let id: ItemId = id.parse().unwrap();
        let item = store.get(id).unwrap().expect("an indexed item loads");
        assert_eq!(item.kind().as_str(), kind, "round {round}: {id}'s kind");
        assert_eq!(
            item.is_deleted(),
            deleted,
            "round {round}: {id}'s tombstone"
        );
        assert_eq!(
            loro::VersionVector::decode(&version).unwrap(),
            document_version(&db, &id.to_string()),
            "round {round}: {id}'s version"
        );
        seen += 1;
    }
    assert_eq!(seen, items);
}

/// The version of the document the rows hold: its snapshot with its pending updates
fn document_version(db: &rusqlite::Connection, id: &str) -> loro::VersionVector {
    let doc = loro::LoroDoc::new();
    let snapshot: Vec<u8> = db
        .query_row("SELECT snapshot FROM items WHERE id = ?1", [id], |r| {
            r.get(0)
        })
        .unwrap();
    doc.import(&snapshot).unwrap();
    let mut stmt = db
        .prepare("SELECT bytes FROM updates WHERE item = ?1 ORDER BY seq")
        .unwrap();
    for update in stmt.query_map([id], |r| r.get::<_, Vec<u8>>(0)).unwrap() {
        doc.import(&update.unwrap()).unwrap();
    }
    doc.oplog_vv()
}

fn random_below(bound: u64) -> u64 {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .subsec_nanos();
    u64::from(nanos) % bound
}
