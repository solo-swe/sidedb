//! `Store::watch` across threads, as a server runs it: one store on a file watches on its own thread, syncing through a
//! folder; another store on the same file writes. The test waits on what the watch hands over, never on time: a
//! receive's limit only keeps a broken build from hanging.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use sidedb::{
    Change, FieldType, FolderTransport, ItemId, KindSchema, Scalar, Schema, Store, SyncPolicy,
    Update, Value,
};

fn schema() -> Schema {
    Schema::new().kind("task", KindSchema::new().field("title", FieldType::Scalar))
}

/// What the watching thread hands over: a reset, a shown item's title, a hidden item, or anything else
#[derive(Debug, PartialEq)]
enum Handover {
    Reset,
    Show(String),
    Hide(ItemId),
    Status,
}

const GUARD: Duration = Duration::from_secs(60);

fn next_show(seen: &mpsc::Receiver<Handover>) -> String {
    loop {
        match seen
            .recv_timeout(GUARD)
            .expect("the watch handed nothing over")
        {
            Handover::Show(title) => return title,
            Handover::Status | Handover::Reset | Handover::Hide(_) => {}
        }
    }
}

#[test]
fn a_store_watching_on_its_own_thread_sees_another_stores_writes_and_stops_when_told() {
    let dir = std::env::temp_dir().join(format!("sidedb-watch-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("items.sqlite");
    let mut writer = Store::open(&path, schema()).unwrap();
    let first = writer
        .put(Change::create("task").set("title", "Before the watch"))
        .unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let (send, seen) = mpsc::channel();
    let watcher = {
        let (path, folder, stop) = (path.clone(), dir.join("shared"), stop.clone());
        std::thread::spawn(move || -> sidedb::Result<()> {
            let mut store = Store::open(&path, schema())?;
            store.sync_through(FolderTransport::new(folder), SyncPolicy::default())?;
            store.watching().until(&stop).watch(|update| {
                let seen = match update {
                    Update::Reset => Handover::Reset,
                    Update::Show { item, .. } => match item.field("title") {
                        Some(Value::Scalar(Scalar::String(title))) => Handover::Show(title.clone()),
                        _ => Handover::Show(String::new()),
                    },
                    Update::Hide(id) => Handover::Hide(id),
                    _ => Handover::Status,
                };
                // The test may have stopped listening: it then sets the flag
                let _ = send.send(seen);
            })
        })
    };
    assert_eq!(seen.recv_timeout(GUARD).unwrap(), Handover::Reset);
    assert_eq!(next_show(&seen), "Before the watch");
    // Each write on the other store is seen by the watching one, in order
    for title in ["One", "Two", "Three"] {
        writer
            .put(Change::create("task").set("title", title))
            .unwrap();
        assert_eq!(next_show(&seen), title);
    }
    writer.put(Change::update(first).delete()).unwrap();
    loop {
        match seen.recv_timeout(GUARD).unwrap() {
            Handover::Hide(id) => break assert_eq!(id, first),
            Handover::Status => {}
            other => panic!("{other:?}"),
        }
    }
    stop.store(true, Ordering::Relaxed);
    watcher.join().unwrap().unwrap();
    drop(writer);
    std::fs::remove_dir_all(dir).unwrap();
}
