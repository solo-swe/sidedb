use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::changes::{Since, SyncPolicy};
use crate::clock::FakeClock;
use crate::store::memory_transport_tests::SharedTransport;
use crate::{
    Change, Cursor, FieldType, ItemId, KindSchema, Notice, Refusal, ReplicaId, Scalar, Schema,
    Store, Update, Value,
};

const START: u64 = 1_765_000_000_000;

fn schema(task_version: u32) -> Schema {
    Schema::new()
        .kind(
            "task",
            KindSchema::new()
                .version(task_version)
                .field("title", FieldType::Scalar),
        )
        .kind("note", KindSchema::new().field("title", FieldType::Scalar))
}

fn clock() -> Arc<FakeClock> {
    Arc::new(FakeClock::at_millis(START))
}

fn attached(clock: &Arc<FakeClock>, remote: &SharedTransport, task_version: u32) -> Store {
    let mut store = Store::in_memory(schema(task_version))
        .unwrap()
        .with_clock(clock.clone());
    store
        .sync_through(remote.clone(), SyncPolicy::default())
        .unwrap();
    store
}

fn add(store: &mut Store, kind: &str, title: &str) -> ItemId {
    store.put(Change::create(kind).set("title", title)).unwrap()
}

/// A flag the clock sets at `after` from now
fn stop_at(clock: &FakeClock, after: Duration) -> Arc<AtomicBool> {
    let stop = Arc::new(AtomicBool::new(false));
    let flag = stop.clone();
    clock.schedule(after, move || flag.store(true, Ordering::Relaxed));
    stop
}

/// Each update as a line: `show <name> <w or r><e or -><conflicts>`, `hide <name>`, `reset`, `status`, or a notice's
/// sentence. An item is named by `names`, else by its title.
fn line(update: &Update<'_>, names: &HashMap<ItemId, &str>) -> String {
    let name = |id: ItemId, title: Option<&Value>| match (names.get(&id), title) {
        (Some(name), _) => (*name).to_owned(),
        (None, Some(Value::Scalar(Scalar::String(title)))) => title.clone(),
        _ => id.to_string(),
    };
    match update {
        Update::Reset => "reset".to_owned(),
        Update::Show {
            item,
            writable,
            from_elsewhere,
            conflicts,
        } => format!(
            "show {} {}{}{}",
            name(item.id(), item.field("title")),
            if *writable { 'w' } else { 'r' },
            if *from_elsewhere { 'e' } else { '-' },
            conflicts.len()
        ),
        Update::Hide(id) => format!("hide {}", name(*id, None)),
        Update::Status { .. } => "status".to_owned(),
        Update::Notice(notice) => notice.to_string(),
    }
}

#[test]
fn a_watch_resets_shows_every_item_then_each_change_as_it_comes_and_the_status_when_it_changes() {
    let clock = clock();
    let remote = SharedTransport::default();
    let mut watcher = attached(&clock, &remote, 0);
    add(&mut watcher, "task", "One");
    add(&mut watcher, "note", "Two");
    let gone = add(&mut watcher, "task", "Gone");
    watcher.put(Change::update(gone).delete()).unwrap();
    let other = Arc::new(Mutex::new(attached(&clock, &remote, 0)));
    let three = Arc::new(Mutex::new(None));
    let (writer, id) = (other.clone(), three.clone());
    // At 10 s another replica adds a task and pushes it: the watcher pulls it when due, between 60 s and 66 s
    clock.schedule(Duration::from_secs(10), move || {
        let mut store = writer.lock().unwrap();
        *id.lock().unwrap() = Some(add(&mut store, "task", "Three"));
        store.sync_if_due().unwrap();
    });
    let (writer, id) = (other.clone(), three.clone());
    // At 70 s it deletes it: pulled at the next due sync, about a minute after the last
    clock.schedule(Duration::from_secs(70), move || {
        let mut store = writer.lock().unwrap();
        let three = id.lock().unwrap().unwrap();
        store.put(Change::update(three).delete()).unwrap();
        store.sync_if_due().unwrap();
    });
    let stop = stop_at(&clock, Duration::from_secs(200));
    let mut lines = Vec::new();
    let mut statuses = Vec::new();
    watcher
        .watching()
        .until(&stop)
        .watch(|update| {
            if let Update::Status { sync, cursor } = &update {
                statuses.push((crate::SyncStatus::clone(sync), *cursor));
            }
            lines.push(line(&update, &HashMap::new()));
        })
        .unwrap();
    let three = three.lock().unwrap().unwrap();
    assert_eq!(
        lines,
        [
            "reset",
            "show One w-0",
            "show Two w-0",
            "status",
            "show Three we0",
            "status",
            &format!("hide {three}"),
            "status",
            // A sync that brought nothing, between 180 s and 198 s: only its time changed
            "status",
        ]
    );
    // Each status differs from the one before; the last has the cursor past every change
    assert!(statuses.windows(2).all(|pair| pair[0] != pair[1]));
    let (last_sync, last_cursor) = statuses.last().unwrap();
    assert!(last_sync.last_success.is_some() && last_sync.failures == 0);
    let after = watcher
        .changes(Since::After(*last_cursor), Duration::ZERO)
        .unwrap();
    assert!(after.is_empty() && after.complete);
}

#[test]
fn a_watch_from_a_cursor_shows_what_changed_since_of_its_kinds_with_conflicts_and_newer_items() {
    let clock = clock();
    let remote = SharedTransport::default();
    let mut watcher = attached(&clock, &remote, 1);
    let mut other = attached(&clock, &remote, 1);
    let cursor = watcher.changes(Since::Now, Duration::ZERO).unwrap().cursor;
    // A newer version's task, written before the shared one exists: a newer replica that pulled it would migrate it
    // to its version, and the watcher could no longer write it
    let mut newer = attached(&clock, &remote, 2);
    let future = add(&mut newer, "task", "From the future");
    newer.sync_if_due().unwrap();
    let shared = add(&mut watcher, "task", "Shared");
    watcher.sync_if_due().unwrap();
    other.sync_if_due().unwrap();
    // Both write the title before either syncs, and a note comes too
    other
        .put(Change::update(shared).set("title", "Theirs"))
        .unwrap();
    add(&mut other, "note", "A note");
    other.sync_if_due().unwrap();
    watcher
        .put(Change::update(shared).set("title", "Ours"))
        .unwrap();
    let stop = stop_at(&clock, Duration::from_secs(20));
    let names = HashMap::from([(shared, "Shared"), (future, "Future")]);
    let mut lines = Vec::new();
    watcher
        .watching()
        .kinds(["task"])
        .timeout(Duration::from_secs(10))
        .from(cursor)
        .until(&stop)
        .watch(|update| lines.push(line(&update, &names)))
        .unwrap();
    assert_eq!(
        lines,
        [
            // No reset: from the cursor, what changed since, by its latest change; the note isn't watched
            "show Future re0",
            "show Shared w-0",
            "1 item was changed by a newer version of this application: update it to edit the item",
            "status",
            // Its write is pushed 5 s after it, and that sync pulls the other's: both wrote the title
            "show Shared we1",
            "status",
        ]
    );
}

#[test]
fn a_watch_tells_what_a_sync_didnt_take() {
    let clock = clock();
    let remote = SharedTransport::default();
    let mut watcher = attached(&clock, &remote, 0);
    let broken = ItemId::generate();
    let planted = remote.clone();
    clock.schedule(Duration::from_secs(10), move || {
        planted.with(|t| t.plant(broken, b"not a document".to_vec()));
    });
    let stop = stop_at(&clock, Duration::from_secs(100));
    let mut lines = Vec::new();
    watcher
        .watching()
        .until(&stop)
        .watch(|update| lines.push(line(&update, &HashMap::new())))
        .unwrap();
    assert_eq!(
        lines,
        [
            "reset",
            "status",
            &format!("item {broken} wasn't taken from the remote: its document is corrupt"),
            "status"
        ]
    );
}

#[test]
fn a_cursor_the_store_lost_track_of_starts_with_a_reset() {
    let clock = clock();
    let mut store = Store::in_memory(schema(0))
        .unwrap()
        .with_clock(clock.clone());
    add(&mut store, "task", "Kept");
    let lost = Cursor {
        replica: ReplicaId::generate(),
        seq: 1,
    };
    let stop = stop_at(&clock, Duration::from_secs(1));
    let mut lines = Vec::new();
    store
        .watching()
        .from(lost)
        .until(&stop)
        .watch(|update| lines.push(line(&update, &HashMap::new())))
        .unwrap();
    // The status the first call gave is still the status: not shown twice
    assert_eq!(lines, ["status", "reset", "show Kept w-0"]);
}

#[test]
fn a_reset_shows_only_the_watched_kinds() {
    let clock = clock();
    let mut store = Store::in_memory(schema(0))
        .unwrap()
        .with_clock(clock.clone());
    add(&mut store, "note", "Not watched");
    add(&mut store, "task", "Watched");
    let stop = stop_at(&clock, Duration::from_secs(1));
    let mut lines = Vec::new();
    store
        .watching()
        .kinds(["task"])
        .until(&stop)
        .watch(|update| lines.push(line(&update, &HashMap::new())))
        .unwrap();
    assert_eq!(lines, ["reset", "show Watched w-0", "status"]);
}

#[test]
fn a_store_that_may_not_write_shows_its_items_read_only() {
    let dir = std::env::temp_dir().join(format!("sidedb-watch-{}", ItemId::generate()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("items.sqlite");
    {
        let mut store = Store::open(&path, schema(0)).unwrap();
        add(&mut store, "task", "Read me");
    }
    let clock = clock();
    let mut reader = Store::open_read_only(&path)
        .unwrap()
        .with_clock(clock.clone());
    let stop = stop_at(&clock, Duration::from_secs(1));
    let mut lines = Vec::new();
    reader
        .watching()
        .until(&stop)
        .watch(|update| lines.push(line(&update, &HashMap::new())))
        .unwrap();
    assert_eq!(lines, ["reset", "show Read me r-0", "status"]);
    drop(reader);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_flag_set_before_ends_a_watch_before_its_first_update() {
    let mut store = Store::in_memory(schema(0)).unwrap();
    let stop = AtomicBool::new(true);
    let mut updates = 0;
    store
        .watching()
        .until(&stop)
        .watch(|_| updates += 1)
        .unwrap();
    assert_eq!(updates, 0);
    let watch = format!("{:?}", store.watching().kinds(["task"]));
    assert!(watch.starts_with("Watch {"), "{watch}");
}

/// A hook whose answer to concurrent writes is a change the schema refuses, and whose step to version 1 marks a task's
/// title
#[derive(Debug)]
struct Rules;

impl crate::Hook for Rules {
    fn version(&self) -> &'static str {
        "rules"
    }

    fn derive(&self, _: &crate::Item, _: &[crate::Neighbor]) -> crate::DerivedData {
        crate::DerivedData::default()
    }

    fn resolve(&self, writes: &[crate::ConcurrentWrite]) -> Vec<Change> {
        writes
            .iter()
            .map(|w| Change::update(w.item).set("nowhere", 1))
            .collect()
    }

    fn migrate(&self, item: &crate::Item, _: u32) -> Option<Change> {
        match item.field("title") {
            Some(Value::Scalar(Scalar::String(title))) if !title.ends_with(" (v1)") => {
                Some(Change::update(item.id()).set("title", format!("{title} (v1)")))
            }
            _ => None,
        }
    }
}

fn ruled(clock: &Arc<FakeClock>, remote: &SharedTransport) -> Store {
    let mut store = Store::in_memory(schema(1).hook(Rules))
        .unwrap()
        .with_clock(clock.clone());
    store
        .sync_through(remote.clone(), SyncPolicy::default())
        .unwrap();
    store
}

#[test]
fn an_item_a_merge_migrated_is_shown_once_in_its_new_shape() {
    let clock = clock();
    let remote = SharedTransport::default();
    let mut watcher = ruled(&clock, &remote);
    let older = Arc::new(Mutex::new(attached(&clock, &remote, 0)));
    let writer = older.clone();
    clock.schedule(Duration::from_secs(10), move || {
        let mut store = writer.lock().unwrap();
        add(&mut store, "task", "Old");
        store.sync_if_due().unwrap();
    });
    let stop = stop_at(&clock, Duration::from_secs(70));
    let mut lines = Vec::new();
    watcher
        .watching()
        .until(&stop)
        .watch(|update| lines.push(line(&update, &HashMap::new())))
        .unwrap();
    assert_eq!(lines, ["reset", "status", "show Old (v1) we0", "status"]);
}

#[test]
fn only_the_stores_own_error_ends_a_watch_without_a_flag() {
    let clock = clock();
    let remote = SharedTransport::default();
    let mut elsewhere = attached(&clock, &remote, 1);
    let id = add(&mut elsewhere, "task", "Shared (v1)");
    elsewhere.sync_if_due().unwrap();
    let mut watcher = ruled(&clock, &remote);
    watcher.sync_if_due().unwrap();
    // Both write the title; the watcher's hook answers with a change the schema refuses
    elsewhere
        .put(Change::update(id).set("title", "Theirs (v1)"))
        .unwrap();
    elsewhere.sync_if_due().unwrap();
    watcher
        .put(Change::update(id).set("title", "Ours (v1)"))
        .unwrap();
    let mut lines = Vec::new();
    let error = watcher
        .watch(|update| lines.push(line(&update, &HashMap::new())))
        .unwrap_err();
    assert!(
        matches!(error, crate::Error::UnknownField { .. }),
        "{error:?}"
    );
    assert_eq!(lines, ["reset", "show Ours (v1) w-0"]);
}

#[test]
fn a_notice_reads_as_a_sentence() {
    let id: ItemId = "0190f0e0-1111-7000-8000-0000aaaa0001".parse().unwrap();
    let cases = [
        (
            Notice::NewerVersion { items: vec![id] },
            "1 item was changed by a newer version of this application: update it to edit the item",
        ),
        (
            Notice::NewerVersion {
                items: vec![id, id, id],
            },
            "3 items were changed by a newer version of this application: update it to edit them",
        ),
        (
            Notice::NotTaken {
                item: id,
                reason: Refusal::Migration {
                    step: 2,
                    error: "no title".into(),
                },
            },
            "item 0190f0e0-1111-7000-8000-0000aaaa0001 wasn't taken from the remote: the migration to version 2 \
             failed: no title",
        ),
    ];
    for (notice, sentence) in cases {
        assert_eq!(notice.to_string(), sentence);
    }
}
