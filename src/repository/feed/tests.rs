use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::super::storage_engine::{Origin, StorageEngine};
use super::super::tests::repository_without_sqlite;
use super::{ChangesQuery, Update};
use crate::clock::{Clock, FakeClock};
use crate::store::{FakeDriver, StoragePlace, Store};
use crate::sync::git::scripted::{Answer, ScriptedGit, prints};
use crate::sync::{MemoryRemote, RemoteHandle};
use crate::{
    Change, ChangeSource, ClashQuery, Database, FieldType, InMemoryRepository, ItemId, Kind,
    KindSchema, Repository, SchemaChange, SyncControl, SyncOptions,
};

fn schema() -> SchemaChange {
    SchemaChange::first()
        .kind("task", KindSchema::new().field("title", FieldType::Scalar))
        .kind("note", KindSchema::new().field("title", FieldType::Scalar))
}

fn titled(title: &str) -> Change {
    Change::new().set("title", title)
}

fn updates(db: &Database, query: &ChangesQuery) -> Vec<Update> {
    db.changes(query).unwrap().map(Result::unwrap).collect()
}

/// Each update, short: what it is and its item.
fn shapes(updates: &[Update]) -> Vec<(&'static str, Option<ItemId>)> {
    updates
        .iter()
        .map(|update| match update {
            Update::Reset { .. } => ("reset", None),
            Update::Item { item, .. } if item.is_deleted() => ("deleted", Some(item.id())),
            Update::Item { item, .. } => ("item", Some(item.id())),
            Update::Removed { id, .. } => ("removed", Some(*id)),
            Update::Clashes { item, clashes, .. } if clashes.is_empty() => ("settled", Some(*item)),
            Update::Clashes { item, .. } => ("clashes", Some(*item)),
            Update::Refused { refused, .. } => ("refused", Some(refused.item)),
            Update::SyncFailed { .. } => ("sync failed", None),
            Update::SyncRecovered { .. } => ("sync recovered", None),
        })
        .collect()
}

#[test]
fn without_a_cursor_the_feed_is_every_item_after_a_reset_at_one_cursor() {
    let repo = repository_without_sqlite();
    let db = repo.create_with("tasks").schema(&schema()).build().unwrap();
    let items = db.items();
    let a = items.create(&Kind::new("task"), &titled("A")).unwrap();
    let note = items.create(&Kind::new("note"), &titled("N")).unwrap();
    let gone = items.create(&Kind::new("task"), &titled("Gone")).unwrap();
    items.delete(&[gone], None).unwrap();

    let read = updates(&db, &ChangesQuery::new());
    let mut want = vec![("item", Some(a)), ("item", Some(note))];
    want.sort();
    let mut got = shapes(&read)[1..].to_vec();
    got.sort();
    assert_eq!(shapes(&read)[0], ("reset", None));
    // Deleted items left out
    assert_eq!(got, want);
    assert!(read.iter().all(|u| u.cursor() == read[0].cursor()));
    assert!(
        read.iter()
            .all(|u| !matches!(u, Update::Item { sources, .. } if !sources.is_empty()))
    );
    // Only the kinds asked for
    let tasks = updates(&db, &ChangesQuery::new().kind("task"));
    assert_eq!(shapes(&tasks), [("reset", None), ("item", Some(a))]);
}

#[test]
fn from_a_cursor_the_feed_is_what_changed_since_each_at_the_cursor_after_it() {
    let repo = repository_without_sqlite();
    let db = repo.create_with("tasks").schema(&schema()).build().unwrap();
    let items = db.items();
    let a = items.create(&Kind::new("task"), &titled("A")).unwrap();
    let start = updates(&db, &ChangesQuery::new())[0].cursor();
    // Nothing since
    assert_eq!(updates(&db, &ChangesQuery::new().since(start)), []);

    let b = items.create(&Kind::new("task"), &titled("B")).unwrap();
    let note = items.create(&Kind::new("note"), &titled("N")).unwrap();
    items.delete(&[a], None).unwrap();
    let read = updates(&db, &ChangesQuery::new().since(start));
    assert_eq!(
        shapes(&read),
        [
            ("item", Some(b)),
            ("item", Some(note)),
            ("deleted", Some(a))
        ]
    );
    let cursor = read[0].cursor();
    assert_ne!(cursor, start);
    assert!(read.iter().all(|u| u.cursor() == cursor));
    assert!(matches!(&read[0], Update::Item { sources, .. } if sources == &[ChangeSource::Write]));
    // Read on from it: nothing; and only the kinds asked for
    assert_eq!(updates(&db, &ChangesQuery::new().since(cursor)), []);
    assert_eq!(
        shapes(&updates(
            &db,
            &ChangesQuery::new().since(start).kind("note")
        )),
        [("item", Some(note))]
    );
    // A cursor read and written as text
    assert_eq!(cursor.to_string().parse::<crate::Cursor>().unwrap(), cursor);
}

#[test]
fn a_cursor_the_database_lost_track_of_starts_again_with_a_reset() {
    let repo = repository_without_sqlite();
    let db = repo.create_with("tasks").schema(&schema()).build().unwrap();
    let other = repo.create_with("other").schema(&schema()).build().unwrap();
    let a = db.items().create(&Kind::new("task"), &titled("A")).unwrap();
    // Another database's cursor
    let elsewhere = updates(&other, &ChangesQuery::new())[0].cursor();
    let read = updates(&db, &ChangesQuery::new().since(elsewhere));
    assert_eq!(shapes(&read), [("reset", None), ("item", Some(a))]);
}

#[test]
fn a_feed_carries_what_others_wrote_the_clashes_no_rule_settled_and_what_a_deletion_removed() {
    let repo = repository_without_sqlite();
    let db = repo.create_with("tasks").schema(&schema()).build().unwrap();
    let a = db.items().create(&Kind::new("task"), &titled("A")).unwrap();
    db.sync_with(&SyncOptions::new().now()).unwrap();
    let replica = repo.replica();
    let theirs = replica.database("tasks").unwrap();
    theirs.sync_with(&SyncOptions::new().now()).unwrap();
    let start = updates(&db, &ChangesQuery::new())[0].cursor();

    // Both write the title; theirs lands first, so this sync finds the clash
    theirs.items().update_latest(a, &titled("Theirs")).unwrap();
    theirs.sync_with(&SyncOptions::new().now()).unwrap();
    db.items().update_latest(a, &titled("Ours")).unwrap();
    db.sync_with(&SyncOptions::new().now()).unwrap();
    let read = updates(&db, &ChangesQuery::new().since(start));
    assert_eq!(shapes(&read), [("item", Some(a)), ("clashes", Some(a))]);
    assert!(
        matches!(&read[0], Update::Item { sources, .. } if sources.contains(&ChangeSource::Pull))
    );
    let listed = db.clashes().list(&ClashQuery::new()).unwrap().entries;
    assert!(matches!(&read[1], Update::Clashes { clashes, .. } if *clashes == listed));
    // Not for a kind left out
    assert_eq!(
        updates(&db, &ChangesQuery::new().since(start).kind("note")),
        []
    );

    // The database deleted: its items set aside
    let cursor = read[1].cursor();
    db.delete().unwrap();
    let read = updates(&db, &ChangesQuery::new().since(cursor));
    assert_eq!(shapes(&read), [("removed", Some(a))]);
    assert_ne!(read[0].cursor(), cursor);
}

#[test]
fn a_feed_gives_an_items_clashes_whole_whenever_they_change_and_after_every_item_at_a_reset() {
    let repo = repository_without_sqlite();
    let db = repo.create_with("tasks").schema(&schema()).build().unwrap();
    let items = db.items();
    let plain = items.create(&Kind::new("task"), &titled("A")).unwrap();
    let task = items.create(&Kind::new("task"), &titled("T")).unwrap();
    let note = items.create(&Kind::new("note"), &titled("N")).unwrap();
    db.sync_with(&SyncOptions::new().now()).unwrap();
    let replica = repo.replica();
    let theirs = replica.database("tasks").unwrap();
    theirs.sync_with(&SyncOptions::new().now()).unwrap();
    for id in [task, note] {
        theirs.items().update_latest(id, &titled("Theirs")).unwrap();
        items.update_latest(id, &titled("Ours")).unwrap();
    }
    theirs.sync_with(&SyncOptions::new().now()).unwrap();
    db.sync_with(&SyncOptions::new().now()).unwrap();

    // From the start: every item, then the clashes of each that has some, of the kinds asked for
    let read = updates(&db, &ChangesQuery::new());
    let mut kinds: Vec<_> = shapes(&read).into_iter().map(|(what, _)| what).collect();
    assert_eq!(kinds.split_off(4), ["clashes", "clashes"]);
    assert_eq!(kinds, ["reset", "item", "item", "item"]);
    let tasks = shapes(&updates(&db, &ChangesQuery::new().kind("task")));
    assert_eq!(tasks.last(), Some(&("clashes", Some(task))));
    assert_eq!(tasks.len(), 4);
    assert!(tasks.contains(&("item", Some(plain))));

    // A change that leaves them says nothing of them; settled, there are none
    let mut cursor = read[0].cursor();
    items.update_latest(plain, &titled("B")).unwrap();
    let clash = db.clashes().list(&ClashQuery::new().item(task)).unwrap();
    db.clashes()
        .settle(&clash.entries[0].id, Some("Both".into()))
        .unwrap();
    let read = updates(&db, &ChangesQuery::new().since(cursor));
    assert_eq!(
        shapes(&read),
        [
            ("item", Some(plain)),
            ("item", Some(task)),
            ("settled", Some(task))
        ]
    );
    cursor = read[0].cursor();

    // A deleted item's go with it, and come back with it
    items.delete(&[note], None).unwrap();
    let read = updates(&db, &ChangesQuery::new().since(cursor));
    assert_eq!(
        shapes(&read),
        [("deleted", Some(note)), ("settled", Some(note))]
    );
    cursor = read[0].cursor();
    items.restore(&[note], None).unwrap();
    let read = updates(&db, &ChangesQuery::new().since(cursor));
    assert_eq!(
        shapes(&read),
        [("item", Some(note)), ("clashes", Some(note))]
    );
}

/// The schema with a field more.
fn ranked() -> SchemaChange {
    SchemaChange::new(crate::Lens::new().add_field("task", "rank", FieldType::Scalar, None))
}

#[test]
fn the_cursor_moves_with_each_change_and_a_feed_reads_on_from_it() {
    let repo = repository_without_sqlite();
    let db = repo.create_with("tasks").schema(&schema()).build().unwrap();
    let items = db.items();
    let mut last = db.cursor().unwrap();
    // Nothing changed: the same, and the one a feed gives; nor is a setting, or a schema it has already, a change
    db.update(&crate::Settings::new().sync(crate::SyncMode::Manual))
        .unwrap();
    db.schema().update(&schema()).unwrap();
    assert_eq!(db.cursor().unwrap(), last);
    assert_eq!(updates(&db, &ChangesQuery::new())[0].cursor(), last);
    let mut moved = |what: &str| {
        let now = db.cursor().unwrap();
        assert_ne!(now, last, "{what}");
        std::mem::replace(&mut last, now)
    };

    let a = items.create(&Kind::new("task"), &titled("A")).unwrap();
    let start = moved("a write");
    assert_eq!(
        shapes(&updates(&db, &ChangesQuery::new().since(start))),
        [("item", Some(a))]
    );
    items.delete(&[a], None).unwrap();
    moved("an item deleted");
    items.restore(&[a], None).unwrap();
    moved("an item restored");
    db.schema().update(&ranked()).unwrap();
    let before = moved("a schema change");
    // Which a feed has nothing to say of
    assert_eq!(updates(&db, &ChangesQuery::new().since(before)), []);
    db.delete().unwrap();
    moved("the database deleted");
    db.restore().unwrap();
    moved("the database restored");
}

#[test]
fn the_cursor_moves_with_what_a_sync_brings_and_not_with_one_that_brings_nothing() {
    let repo = repository_without_sqlite();
    let db = repo.create_with("tasks").schema(&schema()).build().unwrap();
    let a = db.items().create(&Kind::new("task"), &titled("A")).unwrap();
    db.sync_with(&SyncOptions::new().now()).unwrap();
    let theirs = repo.replica().database("tasks").unwrap();
    theirs.sync_with(&SyncOptions::new().now()).unwrap();
    let mut last = db.cursor().unwrap();
    // A sync that brings nothing
    db.sync_with(&SyncOptions::new().now()).unwrap();
    assert_eq!(db.cursor().unwrap(), last);

    // Another replica's write, then its schema change
    theirs.items().update_latest(a, &titled("Theirs")).unwrap();
    theirs.sync_with(&SyncOptions::new().now()).unwrap();
    db.sync_with(&SyncOptions::new().now()).unwrap();
    assert_ne!(db.cursor().unwrap(), last);
    last = db.cursor().unwrap();
    theirs.schema().update(&ranked()).unwrap();
    theirs.sync_with(&SyncOptions::new().now()).unwrap();
    db.sync_with(&SyncOptions::new().now()).unwrap();
    assert_ne!(db.cursor().unwrap(), last);
    assert_eq!(updates(&db, &ChangesQuery::new().since(last)), []);

    // A deletion of a database that holds nothing, which no item's row tells
    let empty = repo.create("empty").unwrap();
    let before = empty.cursor().unwrap();
    empty.delete().unwrap();
    assert_ne!(empty.cursor().unwrap(), before);
}

#[test]
fn the_cursor_moves_with_another_handles_write() {
    let location = memory();
    let remote: RemoteHandle = Arc::default();
    let db = handle(&location, in_memory(&remote));
    let other = handle(&location, in_memory(&remote));
    let before = db.cursor().unwrap();
    other.schema().update(&schema()).unwrap();
    let after = db.cursor().unwrap();
    assert_ne!(after, before);
    other
        .items()
        .create(&Kind::new("task"), &titled("A"))
        .unwrap();
    assert_ne!(db.cursor().unwrap(), after);
    assert_eq!(db.cursor().unwrap(), other.cursor().unwrap());
}

fn memory() -> StoragePlace {
    let uri = crate::repository::memory::memory_uri();
    StoragePlace::new(Arc::new(FakeDriver::default()), uri)
}

fn handle(place: &StoragePlace, origin: Origin) -> Database {
    let store = Store::open_at(place, "tasks", crate::schema::Schema::stored()).unwrap();
    let control = SyncControl::Managed;
    let engine = StorageEngine::new("tasks", place.clone(), store, origin, None, control);
    Database::on(engine)
}

fn in_memory(remote: &RemoteHandle) -> Origin {
    Origin::Memory {
        remote: remote.clone(),
        default: crate::repository::memory::DefaultName::default(),
    }
}

/// The clone's configuration, which names the remote.
fn read_config(git: &ScriptedGit) {
    git.expect(
        &["config", "--list", "-z"],
        prints("remote.origin.url\n/srv/x.git\0"),
    );
}

/// A sync that fails, saying `why`.
fn failing_sync(git: &ScriptedGit, why: &'static str) {
    read_config(git);
    git.expect(&["check-ref-format", "refs/sidedb/db/tasks"], prints(""));
    git.expect(
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        prints("/srv/clone/.git\n"),
    );
    git.expect(
        &[
            "ls-remote",
            "--",
            "origin",
            "refs/sidedb/db/tasks",
            "refs/heads/sidedb/db/tasks",
        ],
        Answer::Fails(why),
    );
}

#[test]
fn a_feed_carries_what_a_sync_refused() {
    let bad = ItemId::generate();
    let remote: RemoteHandle = Arc::new(Mutex::new(MemoryRemote::holding(
        "tasks",
        vec![(bad, b"not loro".to_vec())],
    )));
    let db = handle(&memory(), in_memory(&remote));
    let start = updates(&db, &ChangesQuery::new())[0].cursor();
    db.sync_with(&SyncOptions::new().now()).unwrap();
    let read = updates(&db, &ChangesQuery::new().since(start));
    assert_eq!(shapes(&read), [("refused", Some(bad))]);
    assert_ne!(read[0].cursor(), start);
}

#[test]
fn a_followed_feed_with_no_sync_due_and_no_timeout_hands_out_what_changed() {
    let repo = repository_without_sqlite();
    let db = repo.create_with("tasks").schema(&schema()).build().unwrap();
    db.update(&crate::Settings::new().sync(crate::SyncMode::Manual))
        .unwrap();
    let start = updates(&db, &ChangesQuery::new())[0].cursor();
    let a = db.items().create(&Kind::new("task"), &titled("A")).unwrap();
    let mut feed = db
        .changes(&ChangesQuery::new().since(start).follow())
        .unwrap();
    assert!(matches!(feed.next(), Some(Ok(Update::Item { item, .. })) if item.id() == a));
}

#[test]
fn a_followed_feed_reads_on_until_its_timeout_passes_with_nothing_new() {
    let repo = repository_without_sqlite();
    let db = repo.create_with("tasks").schema(&schema()).build().unwrap();
    let a = db.items().create(&Kind::new("task"), &titled("A")).unwrap();
    // Every item, then what changed, then nothing for its timeout: it ends
    let read = updates(&db, &ChangesQuery::new().follow().timeout(Duration::ZERO));
    assert_eq!(shapes(&read), [("reset", None), ("item", Some(a))]);
    let start = read[0].cursor();
    let b = db.items().create(&Kind::new("task"), &titled("B")).unwrap();
    let read = updates(
        &db,
        &ChangesQuery::new()
            .since(start)
            .follow()
            .timeout(Duration::ZERO),
    );
    assert_eq!(shapes(&read), [("item", Some(b))]);
    // A due sync runs while it reads: another replica's write comes in
    db.sync_with(&SyncOptions::new().now()).unwrap();
    let theirs = repo.replica().database("tasks").unwrap();
    theirs.sync_with(&SyncOptions::new().now()).unwrap();
    theirs.items().update_latest(a, &titled("Theirs")).unwrap();
    theirs.sync_with(&SyncOptions::new().now()).unwrap();
    let cursor = read[0].cursor();
    // Not due yet, and a zero timeout: nothing comes in
    let quick = ChangesQuery::new()
        .since(cursor)
        .follow()
        .timeout(Duration::ZERO);
    assert_eq!(updates(&db, &quick), []);
    // It waits, by the database's clock, until the sync is due, then syncs: theirs comes in
    let clock = Arc::new(FakeClock::at_millis(now()));
    db.set_clock(clock.clone());
    let following = ChangesQuery::new().since(cursor).follow();
    let first = db.changes(&following).unwrap().next().unwrap().unwrap();
    assert!(
        matches!(&first, Update::Item { item, sources, .. } if item.id() == a && sources == &[ChangeSource::Pull])
    );
    assert!(clock.now_millis() > now_of(&first));
    // With a timeout it ends once that passed with nothing new, however many syncs ran meanwhile
    let quiet = ChangesQuery::new()
        .since(first.cursor())
        .follow()
        .timeout(Duration::from_secs(600));
    let started = clock.now_millis();
    assert_eq!(updates(&db, &quiet), []);
    assert!(clock.now_millis() >= started + 600_000);
    // One that syncs only when asked waits for its timeout alone
    db.update(&crate::Settings::new().sync(crate::SyncMode::Manual))
        .unwrap();
    let started = clock.now_millis();
    assert_eq!(updates(&db, &quiet), []);
    assert!(clock.now_millis() >= started + 600_000);
}

fn now() -> u64 {
    u64::try_from(crate::clock::default_clock().now_millis()).unwrap()
}

/// When the item an update holds was last changed.
fn now_of(update: &Update) -> i64 {
    match update {
        Update::Item { item, .. } => item.last_updated_at().unwrap_or_default(),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_feed_says_once_that_syncing_fails_and_goes_on() {
    let git = ScriptedGit::default();
    let db = handle(&memory(), Origin::Git(Arc::new(git.clone())));
    let start = updates(&db, &ChangesQuery::new())[0].cursor();
    failing_sync(&git, "offline");
    // Its schedule, read for when the next sync is due
    read_config(&git);
    let read = updates(&db, &ChangesQuery::new().since(start));
    assert!(
        matches!(&read[..], [Update::SyncFailed { failure, .. }] if failure.message.contains("offline"))
    );
    git.assert_done();

    // Followed, in its backoff: no sync, the failure that stands said once, over two reads of its schedule
    for _ in 0..2 {
        read_config(&git);
    }
    let followed = ChangesQuery::new()
        .since(start)
        .follow()
        .timeout(Duration::ZERO);
    let read = updates(&db, &followed);
    assert!(matches!(&read[..], [Update::SyncFailed { .. }]), "{read:?}");
    git.assert_done();

    // A read that fails is an error, and the feed ends: the application reads again from its cursor
    git.expect(&["config", "--list", "-z"], Answer::Fails("broken"));
    let mut feed = db.changes(&followed).unwrap();
    assert!(matches!(feed.next(), Some(Err(crate::Error::Transport(_)))));
    assert!(feed.next().is_none());
    git.assert_done();
}

#[test]
fn a_sync_asked_for_that_fails_is_an_error_and_none_is_due_while_it_backs_off() {
    let git = ScriptedGit::default();
    let db = handle(&memory(), Origin::Git(Arc::new(git.clone())));
    let offline = |synced: crate::Result<Option<crate::SyncReport>>| matches!(synced, Err(crate::Error::Transport(e)) if e.to_string().contains("offline"));
    failing_sync(&git, "offline");
    assert!(offline(db.sync()));
    git.assert_done();
    assert!(db.sync().unwrap().is_none());
    // Now: whatever the schedule says
    failing_sync(&git, "offline");
    assert!(offline(db.sync_with(&SyncOptions::new().now())));
    drop(db);
    git.assert_done();
}

#[test]
fn a_manual_handle_syncs_only_when_asked_and_hears_of_what_another_synced() {
    let repo = repository_without_sqlite();
    let managed = repo.create_with("tasks").schema(&schema()).build().unwrap();
    managed.sync_with(&SyncOptions::new().now()).unwrap();
    let theirs = repo.replica().database("tasks").unwrap();
    let b = theirs
        .items()
        .create(&Kind::new("task"), &titled("B"))
        .unwrap();
    theirs.sync_with(&SyncOptions::new().now()).unwrap();
    let manual = || {
        repo.database_with("tasks")
            .sync(SyncControl::Manual)
            .build()
            .unwrap()
    };
    // An hour later: a sync is long due
    let clock = Arc::new(FakeClock::at_millis(now() + 3_600_000));
    let db = manual();
    db.set_clock(clock.clone());
    let synced_at = || managed.status().unwrap().status.last_success;
    let last = synced_at();
    let start = db.cursor().unwrap();

    // No method syncs, nor a feed it follows, nor its handle at a version as it's dropped
    let a = db.items().create(&Kind::new("task"), &titled("A")).unwrap();
    assert_eq!(db.items().count(&crate::Query::all()).unwrap(), 1);
    let version = db.show().unwrap().schema_version.unwrap();
    drop(db.at_schema(&version).unwrap());
    let followed = ChangesQuery::new()
        .since(start)
        .follow()
        .timeout(Duration::from_secs(600));
    assert_eq!(shapes(&updates(&db, &followed)), [("item", Some(a))]);
    assert_eq!(synced_at(), last);
    assert!(db.status().unwrap().status.pending_writes);

    // Asked, it does: what it wrote goes out in one sync, and theirs comes in
    let report = db.sync().unwrap().unwrap();
    assert_eq!((report.pushed, report.pulled), (vec![a], vec![b]));
    // Dropped, it leaves its write pending
    let c = db.items().create(&Kind::new("task"), &titled("C")).unwrap();
    let last = synced_at();
    drop(db);
    assert_eq!(synced_at(), last);

    // A managed handle pushes it when a sync is due, and what that brings is in the manual one's feed
    let db = manual();
    let start = db.cursor().unwrap();
    theirs.items().update_latest(b, &titled("Theirs")).unwrap();
    theirs.sync_with(&SyncOptions::new().now()).unwrap();
    clock.sleep(Duration::from_secs(3_600));
    managed.set_clock(clock);
    assert_eq!(managed.items().count(&crate::Query::all()).unwrap(), 3);
    assert!(!db.status().unwrap().status.pending_writes);
    let read = updates(&db, &ChangesQuery::new().since(start));
    assert_eq!(shapes(&read), [("item", Some(b))]);
    theirs.sync_with(&SyncOptions::new().now()).unwrap();
    assert_eq!(theirs.items().show(&[c]).unwrap().count(), 1);
    assert_eq!(db.show().unwrap().sync, crate::SyncMode::Scheduled);
}

/// A database synced already, by a clock an hour later: a sync is long due. Also when it synced last.
fn overdue(repo: &InMemoryRepository, control: SyncControl) -> (Database, Arc<FakeClock>) {
    let name = format!("{control:?}");
    let new = repo.create_with(&name).schema(&schema()).sync(control);
    let db = new.build().unwrap();
    db.sync_with(&SyncOptions::new().now()).unwrap();
    let clock = Arc::new(FakeClock::at_millis(now() + 3_600_000));
    db.set_clock(clock.clone());
    (db, clock)
}

fn synced_at(db: &Database) -> Option<i64> {
    db.status().unwrap().status.last_success
}

#[test]
fn a_batch_syncs_once_after_it_when_a_sync_is_due_and_never_in_it() {
    let repo = repository_without_sqlite();
    let (db, clock) = overdue(&repo, SyncControl::Managed);
    let last = synced_at(&db);
    let add = |db: &Database| db.items().create(&Kind::new("task"), &titled("A"));
    let start = db.cursor();
    // The cursor's own due sync came first
    assert_ne!(synced_at(&db), last);
    clock.sleep(Duration::from_secs(3_600));
    let last = synced_at(&db);
    let made = db.batch(|db| {
        let a = add(db)?;
        // A batch inside it leaves the sync to it, and a feed it follows doesn't sync either
        let b = db.batch(|db| add(db))?;
        assert_eq!(synced_at(db), last);
        let followed = ChangesQuery::new()
            .since(start?)
            .follow()
            .timeout(Duration::from_secs(600));
        assert_eq!(
            shapes(&updates(db, &followed)),
            [("item", Some(a)), ("item", Some(b))]
        );
        assert_eq!(synced_at(db), last);
        Ok::<_, crate::Error>([a, b])
    });
    // What it wrote went out in the one sync after it
    assert_eq!(made.unwrap().len(), 2);
    let once = synced_at(&db);
    assert_ne!(once, last);
    assert!(!db.status().unwrap().status.pending_writes);

    // None due after it: none
    clock.sleep(Duration::from_secs(1));
    db.batch(|db| add(db)).unwrap();
    assert_eq!(synced_at(&db), once);
    assert!(db.status().unwrap().status.pending_writes);
    // Asked in it, it syncs
    db.batch(Database::sync).unwrap().unwrap();
    assert_ne!(synced_at(&db), once);

    // Another handle isn't held back
    let last = synced_at(&db);
    let other = repo.database("Managed").unwrap();
    clock.sleep(Duration::from_secs(3_600));
    other.set_clock(clock);
    db.batch(|_| {
        other.items().count(&crate::Query::all())?;
        assert_ne!(synced_at(&other), last);
        Ok::<_, crate::Error>(())
    })
    .unwrap();
}

/// An application's own error.
#[derive(Debug)]
struct Failure(String);

impl From<crate::Error> for Failure {
    fn from(error: crate::Error) -> Self {
        Self(error.to_string())
    }
}

#[test]
fn a_batch_that_fails_or_panics_leaves_its_writes_and_a_database_that_syncs() {
    let repo = repository_without_sqlite();
    let (db, clock) = overdue(&repo, SyncControl::Managed);
    let last = synced_at(&db);
    // Its error, of the application's own type, and the sync after it all the same
    let failed = db.batch(|db| {
        db.items().create(&Kind::new("task"), &titled("Kept"))?;
        Err::<(), _>(Failure("no more".into()))
    });
    assert_eq!(failed.unwrap_err().0, "no more");
    let missing = db.batch(|db| {
        db.items().delete(&[ItemId::generate()], None)?;
        Ok::<_, Failure>(())
    });
    assert!(missing.unwrap_err().0.contains("no item"));
    assert_eq!(db.items().count(&crate::Query::all()).unwrap(), 1);
    let after = synced_at(&db);
    assert_ne!(after, last);

    clock.sleep(Duration::from_secs(3_600));
    let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        db.batch(|_| -> crate::Result<()> { panic!("in the batch") })
    }));
    assert!(panicked.is_err());
    assert_eq!(synced_at(&db), after);
    // Its next method syncs, as before the batch
    db.items().count(&crate::Query::all()).unwrap();
    assert_ne!(synced_at(&db), after);
}

#[test]
fn a_batch_on_a_manual_handle_syncs_nothing_after_it() {
    let repo = repository_without_sqlite();
    let (db, _) = overdue(&repo, SyncControl::Manual);
    let last = synced_at(&db);
    db.batch(|db| db.items().create(&Kind::new("task"), &titled("A")))
        .unwrap();
    assert_eq!(synced_at(&db), last);
    assert!(db.status().unwrap().status.pending_writes);
}

#[test]
fn a_followed_feed_says_its_own_sync_failed_without_waiting_for_the_next() {
    let git = ScriptedGit::default();
    let db = handle(&memory(), Origin::Git(Arc::new(git.clone())));
    let clock = Arc::new(FakeClock::at_millis(now()));
    db.set_clock(clock.clone());
    let start = updates(&db, &ChangesQuery::new())[0].cursor();
    failing_sync(&git, "offline");
    read_config(&git);
    let began = clock.now_millis();
    let mut feed = db
        .changes(&ChangesQuery::new().since(start).follow())
        .unwrap();
    assert!(matches!(feed.next(), Some(Ok(Update::SyncFailed { .. }))));
    assert_eq!(clock.now_millis(), began);
}

#[test]
fn a_feed_says_once_and_at_once_that_syncing_works_again_whoever_synced() {
    // Three handles of one store: the feed's, one whose syncs fail and one whose syncs succeed
    let location = memory();
    let remote: RemoteHandle = Arc::default();
    let git = ScriptedGit::default();
    let db = handle(&location, in_memory(&remote));
    let offline = handle(&location, Origin::Git(Arc::new(git.clone())));
    let online = handle(&location, in_memory(&remote));
    let clock = Arc::new(FakeClock::at_millis(now()));
    for handle in [&db, &offline, &online] {
        handle.set_clock(clock.clone());
    }
    let fail = |why| {
        failing_sync(&git, why);
        assert!(offline.sync_with(&SyncOptions::new().now()).is_err());
        git.assert_done();
    };
    db.sync_with(&SyncOptions::new().now()).unwrap();
    let start = updates(&db, &ChangesQuery::new())[0].cursor();
    let query = ChangesQuery::new()
        .since(start)
        .kind("note") // it comes whatever the kind
        .follow()
        .timeout(Duration::from_secs(1));
    let mut feed = db.changes(&query).unwrap();
    let mut next = || feed.next().map(Result::unwrap);
    let failed = |update: Option<Update>, why: &str| matches!(update, Some(Update::SyncFailed { failure, .. }) if failure.message.contains(why));
    let recovered = |update: Option<Update>| match update {
        Some(Update::SyncRecovered { cursor, time }) if cursor == start => time,
        other => panic!("{other:?}"),
    };

    // Another handle's sync: said with no time passing, then fails again, and otherwise
    let began = clock.now_millis();
    fail("offline");
    assert!(failed(next(), "offline"));
    online.sync_with(&SyncOptions::new().now()).unwrap();
    assert_eq!(recovered(next()), began);
    fail("offline");
    assert!(failed(next(), "offline"));
    fail("denied");
    assert!(failed(next(), "denied"));
    online.sync_with(&SyncOptions::new().now()).unwrap();
    assert_eq!(recovered(next()), began);
    assert_eq!(clock.now_millis(), began);

    // Failed and recovered between two reads: nothing to say, until the timeout ends it
    fail("offline");
    online.sync_with(&SyncOptions::new().now()).unwrap();
    assert_eq!(next(), None);

    // The feed's own sync, once its backoff passed: said as it succeeds, not when the next is due
    fail("offline");
    let mut feed = db
        .changes(&ChangesQuery::new().since(start).follow())
        .unwrap();
    let mut next = || feed.next().map(Result::unwrap);
    assert!(failed(next(), "offline"));
    let failed_at = clock.now_millis();
    let time = recovered(next());
    assert!(time > failed_at);
    assert_eq!(clock.now_millis(), time);

    // One that begins after syncing recovered has nothing to say of it
    let quick = ChangesQuery::new().since(start);
    assert_eq!(updates(&db, &quick), []);
}
