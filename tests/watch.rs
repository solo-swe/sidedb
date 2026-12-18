//! The changes feed followed across threads, as a server runs it: one handle on the clone's database follows its
//! changes on its own thread; another handle on the same database, in the same clone, writes. The test waits on what
//! the feed hands over, never on time: a receive's limit only keeps a broken build from hanging.

use std::path::Path;
use std::sync::mpsc;
use std::time::Duration;

use sidedb::api::{
    ChangesQuery, Database, GitRepository, Items, LoroSqliteDatabase, Repository,
    RepositoryOptions, Schema, Update,
};
use sidedb::{
    Change, Error, FieldType, ItemId, Kind, KindSchema, Scalar, SchemaChange, Settings, SyncMode,
    Value,
};

/// What the following thread hands over: a reset, an item's title, a deleted item, or anything else
#[derive(Debug, PartialEq)]
enum Handover {
    Reset,
    Show(String),
    Deleted(ItemId),
    Other,
}

const GUARD: Duration = Duration::from_secs(60);

/// The database `tasks` of the clone, made by the first open, syncing only when asked: it has nothing to sync with
fn open(clone: &Path) -> LoroSqliteDatabase {
    let repo = GitRepository::open(&RepositoryOptions::new(clone)).unwrap();
    let db = match repo.create("tasks", None) {
        Ok(db) => db,
        Err(Error::DatabaseExists(_)) => repo.database(Some("tasks")).unwrap(),
        Err(error) => panic!("{error}"),
    };
    db.update(&Settings::new().sync(SyncMode::Manual)).unwrap();
    db.schema()
        .update(
            &SchemaChange::first()
                .kind("task", KindSchema::new().field("title", FieldType::Scalar)),
        )
        .unwrap();
    db
}

fn next_show(seen: &mpsc::Receiver<Handover>) -> String {
    loop {
        match seen
            .recv_timeout(GUARD)
            .expect("the feed handed nothing over")
        {
            Handover::Show(title) => return title,
            Handover::Other | Handover::Reset | Handover::Deleted(_) => {}
        }
    }
}

fn create(db: &LoroSqliteDatabase, title: &str) -> ItemId {
    db.items()
        .create(&Kind::new("task"), &Change::new().set("title", title))
        .unwrap()
}

#[test]
fn a_feed_followed_on_its_own_thread_sees_another_handles_writes_and_ends_when_no_one_listens() {
    let dir = std::env::temp_dir().join(format!("sidedb-watch-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let init = std::process::Command::new("git")
        .current_dir(&dir)
        .args(["init", "--quiet"])
        .status()
        .unwrap();
    assert!(init.success());
    let writer = open(&dir);
    let first = create(&writer, "Before the feed");
    let (send, seen) = mpsc::channel();
    let follower = {
        let dir = dir.clone();
        std::thread::spawn(move || -> sidedb::Result<()> {
            let db = open(&dir);
            for update in db.changes(&ChangesQuery::new().follow())? {
                let handover = match update? {
                    Update::Reset { .. } => Handover::Reset,
                    Update::Item { item, .. } if item.is_deleted() => Handover::Deleted(item.id()),
                    Update::Item { item, .. } => match item.field("title") {
                        Some(Value::Scalar(Scalar::String(title))) => Handover::Show(title.clone()),
                        _ => Handover::Show(String::new()),
                    },
                    _ => Handover::Other,
                };
                // No one listens any more: the feed is dropped, and the thread ends
                if send.send(handover).is_err() {
                    break;
                }
            }
            Ok(())
        })
    };
    assert_eq!(seen.recv_timeout(GUARD).unwrap(), Handover::Reset);
    assert_eq!(next_show(&seen), "Before the feed");
    // Each write through the other handle is seen by the following one, in order
    for title in ["One", "Two", "Three"] {
        create(&writer, title);
        assert_eq!(next_show(&seen), title);
    }
    writer.items().delete(&[first], None).unwrap();
    loop {
        match seen.recv_timeout(GUARD).unwrap() {
            Handover::Deleted(id) => break assert_eq!(id, first),
            Handover::Other => {}
            other => panic!("{other:?}"),
        }
    }
    // The test stops listening; the next write wakes the feed, whose thread then ends
    drop(seen);
    create(&writer, "After");
    follower.join().unwrap().unwrap();
    drop(writer);
    std::fs::remove_dir_all(dir).unwrap();
}
