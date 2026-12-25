use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use rusqlite::Connection;

use crate::changes::{ChangeSource, Since, SyncPolicy};
use crate::clock::{Clock, FakeClock};
use crate::schema::Schema;
use crate::store::Store;
use crate::store::memory_transport_tests::SharedTransport;
use crate::{Change, Error, FieldType, KindSchema, Refusal, Scalar};

const START: u64 = 1_765_000_000_000;
/// The clock's start, as the status gives a time
const T0: i64 = 1_765_000_000_000;
const NOW: Duration = Duration::ZERO;
/// A timeout above zero: a store that stays open, and waits
const STAYS: Duration = Duration::from_secs(30);

fn schema() -> Schema {
    Schema::new().kind(
        "task",
        KindSchema::new()
            .field("title", FieldType::Scalar)
            .field("owner", FieldType::Scalar),
    )
}

fn store_at(clock: &Arc<FakeClock>) -> Store {
    Store::in_memory(schema())
        .unwrap()
        .with_clock(clock.clone())
}

fn clock() -> Arc<FakeClock> {
    Arc::new(FakeClock::at_millis(START))
}

/// A store at the clock, syncing through the remote by the default policy
fn attached(clock: &Arc<FakeClock>, remote: &SharedTransport) -> Store {
    let mut store = store_at(clock);
    store
        .sync_through(remote.clone(), SyncPolicy::default())
        .unwrap();
    store
}

fn add(store: &mut Store, title: &str) -> crate::ItemId {
    store
        .put(Change::create("task").set("title", title))
        .unwrap()
}

fn lists(remote: &SharedTransport) -> usize {
    remote.with(|t| t.lists)
}

fn tempdir() -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "sidedb-changes-{}-{}",
        std::process::id(),
        crate::ItemId::generate()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn a_store_without_a_transport_reports_its_own_changes_and_syncs_nothing() {
    let clock = clock();
    let mut store = store_at(&clock);
    let first = store.changes(Since::Now, NOW).unwrap();
    assert!(first.is_empty() && first.complete);
    assert_eq!(first.sync.next_due, None);
    assert!(!first.sync.pending_writes);
    let id = add(&mut store, "One");
    let changes = store.changes(Since::After(first.cursor), NOW).unwrap();
    assert_eq!(changes.items.len(), 1);
    let item = &changes.items[0];
    assert_eq!((item.id, item.kind.as_str()), (id, "task"));
    assert_eq!(item.sources, [ChangeSource::Write]);
    assert!(!item.deleted);
    assert!(changes.sync.pending_writes);
    // From now: nothing from before
    assert!(store.changes(Since::Now, NOW).unwrap().is_empty());
    // Nothing since: the cursor as it was, and passing it again misses nothing
    let again = store.changes(Since::After(changes.cursor), NOW).unwrap();
    assert!(again.is_empty());
    assert_eq!(again.cursor, changes.cursor);
}

#[test]
fn each_item_comes_once_by_its_latest_change_with_each_source_once_latest_first() {
    let clock = clock();
    let remote = SharedTransport::default();
    let mut a = attached(&clock, &remote);
    let mut b = attached(&clock, &remote);
    let since = b.changes(Since::Now, NOW).unwrap().cursor;
    let one = add(&mut a, "One");
    let two = add(&mut a, "Two");
    a.sync_if_due().unwrap();
    // b writes one first, then pulls a's: its log has a write, then pulls
    let mine = add(&mut b, "Mine");
    b.put(Change::update(mine).set("owner", "ada")).unwrap();
    b.put(Change::update(mine).delete()).unwrap();
    let changes = b.changes(Since::After(since), NOW).unwrap();
    let ids: Vec<_> = changes.items.iter().map(|c| c.id).collect();
    assert_eq!(ids, [mine, one, two], "in the order of their latest change");
    assert_eq!(changes.items[0].sources, [ChangeSource::Write]);
    assert!(changes.items[0].deleted);
    assert_eq!(changes.items[1].sources, [ChangeSource::Pull]);
    // b's own edit after the pull: latest first
    b.put(Change::update(one).set("owner", "cy")).unwrap();
    let after = b.changes(Since::After(since), NOW).unwrap();
    let one_change = after.items.iter().find(|c| c.id == one).unwrap();
    assert_eq!(
        one_change.sources,
        [ChangeSource::Write, ChangeSource::Pull]
    );
    assert_eq!(after.items.last().unwrap().id, one);
}

#[test]
fn a_cursor_from_another_file_past_the_end_or_older_than_the_log_reads_as_incomplete() {
    let clock = clock();
    let mut store = store_at(&clock);
    let start = store.changes(Since::Now, NOW).unwrap().cursor;
    for n in 0..4 {
        add(&mut store, &format!("task {n}"));
    }
    let current = store.changes(Since::After(start), NOW).unwrap();
    assert!(current.complete);
    let other = store_at(&clock).changes(Since::Now, NOW).unwrap().cursor;
    let mut ahead = current.cursor;
    ahead.seq += 1;
    for cursor in [other, ahead] {
        let changes = store.changes(Since::After(cursor), NOW).unwrap();
        assert!(!changes.complete, "{cursor}");
        assert_eq!(changes.items.len(), 4, "everything the log has");
        assert_eq!(changes.cursor, current.cursor);
    }
    // The oldest rows dropped, the schema's and two tasks', as a log past its bound drops them: a cursor before them
    // may have missed some
    store
        .conn
        .execute("DELETE FROM change_log WHERE seq <= 3", [])
        .unwrap();
    let missed = store.changes(Since::After(start), NOW).unwrap();
    assert!(!missed.complete);
    assert_eq!(missed.items.len(), 2);
    let mut at_bound = start;
    at_bound.seq = 3;
    assert!(store.changes(Since::After(at_bound), NOW).unwrap().complete);
}

#[test]
fn the_log_keeps_its_last_rows_and_never_reuses_a_number() {
    let clock = clock();
    let mut store = store_at(&clock);
    let rows = super::db::LOG_ROWS;
    store
        .conn
        .execute(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < ?1)
             INSERT INTO change_log (item, kind, deleted, source, time)
             SELECT '01a27ddc-804f-755b-a4f4-fb8e8a3ca53d', 'task', 0, 'write', 0 FROM n",
            [rows],
        )
        .unwrap();
    add(&mut store, "One more");
    let (count, oldest, newest): (i64, i64, i64) = store
        .conn
        .query_row(
            "SELECT count(*), min(seq), max(seq) FROM change_log",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    // The first write logs the schema it publishes too
    assert_eq!((count, oldest, newest), (rows, 3, rows + 2));
}

#[test]
fn a_sync_is_taken_by_each_due_rule_and_not_otherwise() {
    let clock = clock();
    let remote = SharedTransport::default();
    let mut store = attached(&clock, &remote);
    let second = Duration::from_secs(1);
    // Never synced: due at once. A sync that brings nothing doesn't end the wait
    let first = store.changes(Since::Now, second).unwrap();
    assert_eq!(lists(&remote), 1);
    assert_eq!(first.sync.last_success, Some(T0));
    assert!(first.sync.next_due.unwrap() >= T0 + 60_000);
    assert_eq!(clock.now_millis(), T0 + 1_000, "it waited out its timeout");
    store.changes(Since::Now, second).unwrap();
    assert_eq!(lists(&remote), 1, "nothing due");
    // A write, in a store that stays: due 5 s after it (at 2 s), so not within a second
    add(&mut store, "One");
    assert!(
        store
            .changes(Since::Now, second)
            .unwrap()
            .sync
            .pending_writes
    );
    assert_eq!(lists(&remote), 1);
    // Waiting longer: pushed at 7 s, and the wait goes on to its end, the push being no change
    let pushed = store.changes(Since::Now, STAYS).unwrap();
    assert_eq!(lists(&remote), 2);
    assert!(pushed.is_empty() && !pushed.sync.pending_writes);
    assert_eq!(pushed.sync.last_success, Some(T0 + 7_000));
    assert_eq!(clock.now_millis(), T0 + 33_000);
    // The item, and the database's record with its schema versions
    assert_eq!(remote.with(|t| t.items.len()), 2);
    // A write in a short command: due at once
    add(&mut store, "Two");
    store.sync_if_due().unwrap();
    assert_eq!(lists(&remote), 3);
    // The interval from that attempt at 33 s, lengthened by up to 10%: due between 93 s and 99 s
    store.changes(Since::Now, Duration::from_secs(59)).unwrap();
    assert_eq!(lists(&remote), 3);
    store.changes(Since::Now, Duration::from_secs(7)).unwrap();
    assert_eq!(lists(&remote), 4);
    assert_eq!(clock.now_millis(), T0 + 99_000);
}

/// A transport maker for [`Store::sync_due_through`]: none to sync with.
type NoTransport = fn(&Store) -> crate::Result<Option<Box<dyn crate::sync::Transport + Send>>>;

#[test]
fn a_call_with_nothing_to_sync_through_reads_no_schedule() {
    let mut store = store_at(&clock());
    add(&mut store, "One");
    // A schedule that can't be read: a call that reads it fails
    store.conn.execute_batch("DROP TABLE sync_state").unwrap();
    let policy = SyncPolicy::default();
    let synced_by_hand: Option<NoTransport> = None;
    assert!(
        store
            .sync_due_through(&policy, true, synced_by_hand)
            .unwrap()
            .is_none()
    );
    let syncing: Option<NoTransport> = Some(|_| Ok(None));
    assert!(matches!(
        store.sync_due_through(&policy, true, syncing),
        Err(Error::Sqlite(_))
    ));
}

#[test]
fn the_pending_write_is_the_first_of_the_stores_own_after_the_last_push() {
    let store = store_at(&clock());
    let log = |source: &str, time: i64| {
        store
            .conn
            .execute(
                "INSERT INTO change_log (item, kind, deleted, source, time) VALUES ('i', 'task', 0, ?1, ?2)",
                rusqlite::params![source, time],
            )
            .unwrap();
    };
    let pending = || {
        crate::store::db::schedule(&store.conn)
            .unwrap()
            .pending_since
    };
    assert_eq!(pending(), None, "an empty log");
    log("pull", 5);
    assert_eq!(pending(), None, "none of the store's own");
    // A merge first, then writes, the later one at an earlier time (a clock set back): the first write counts
    log("write", 30);
    log("write", 20);
    assert_eq!(pending(), Some(30));
    // Pushed through the first write: the next one is pending, and a migration or a resolve counts as one
    store
        .conn
        .execute("UPDATE sync_state SET pushed_through = 2", [])
        .unwrap();
    assert_eq!(pending(), Some(20));
    store
        .conn
        .execute("UPDATE sync_state SET pushed_through = 3", [])
        .unwrap();
    assert_eq!(pending(), None);
    for (source, time) in [("migration", 40), ("resolve", 50)] {
        log(source, time);
        assert_eq!(pending(), Some(40));
    }
}

#[test]
fn the_pending_write_is_read_up_the_log_from_the_last_push_never_all_of_it() {
    let store = store_at(&clock());
    assert_eq!(
        plan(&store, crate::store::db::PENDING_SINCE, [0]),
        ["SEARCH change_log USING INTEGER PRIMARY KEY (rowid>?)"],
        "no sort, no scan"
    );
}

#[test]
fn the_logs_bounds_are_looked_up_never_scanned_for() {
    let plan = plan(&store_at(&clock()), crate::store::db::LOG_BOUNDS, []);
    let looked_up = plan.iter().filter(|step| step.contains("SEARCH")).count();
    assert_eq!(looked_up, 2, "{plan:?}");
    assert!(!plan.iter().any(|step| step.contains("SCAN change_log")));
}

/// SQLite's plan for the statement, one line per step.
fn plan(store: &Store, sql: &str, params: impl rusqlite::Params) -> Vec<String> {
    store
        .conn
        .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
        .unwrap()
        .query_map(params, |row| row.get(3))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

#[test]
fn failures_back_off_keep_local_changes_and_a_success_resets_them() {
    let clock = clock();
    let remote = SharedTransport::default();
    remote.with(|t| t.failing = true);
    let mut store = attached(&clock, &remote);
    let since = store.changes(Since::Now, NOW).unwrap().cursor;
    let id = add(&mut store, "Offline");
    let changes = store.changes(Since::After(since), NOW).unwrap();
    assert_eq!(changes.items.len(), 1, "local changes all the same");
    let failure = changes.sync.last_failure.clone().unwrap();
    assert_eq!(failure.time, T0);
    assert_eq!(failure.message, "the transport: offline");
    assert_eq!(changes.sync.failures, 1);
    assert!(changes.sync.pending_writes);
    // A pending write waits for the backoff: an offline command doesn't try at every run
    store.sync_if_due().unwrap();
    assert_eq!(lists(&remote), 1);
    clock.advance(Duration::from_secs(133));
    assert_eq!(store.sync_if_due().unwrap().failures, 2);
    assert_eq!(lists(&remote), 2);
    // Back online, after the doubled interval: synced, and the failures forgotten
    remote.with(|t| t.failing = false);
    clock.advance(Duration::from_secs(265));
    let status = store.sync_if_due().unwrap();
    assert_eq!(lists(&remote), 3);
    assert_eq!(status.failures, 0);
    assert_eq!(status.last_success, Some(T0 + 398_000));
    assert!(status.last_failure.is_some(), "the last failure is kept");
    assert!(!status.pending_writes);
    assert!(remote.with(|t| t.items.contains_key(&id)));
}

#[test]
fn a_push_left_for_later_or_failing_keeps_the_writes_pending() {
    let clock = clock();
    let remote = SharedTransport::default();
    let mut store = attached(&clock, &remote);
    let id = add(&mut store, "One");
    remote.with(|t| t.conflict_on = Some(id));
    let status = store.sync_if_due().unwrap();
    assert_eq!(status.failures, 0, "a deferred push isn't a failure");
    assert!(status.pending_writes);
    remote.with(|t| {
        t.conflict_on = None;
        t.store_fails = true;
    });
    clock.advance(Duration::from_secs(70));
    let status = store.sync_if_due().unwrap();
    assert_eq!(status.failures, 1);
    assert_eq!(
        status.last_failure.unwrap().message,
        "the transport: disk full"
    );
    assert!(status.pending_writes);
}

#[test]
fn two_stores_on_one_file_make_one_sync_and_see_each_others_changes() {
    let dir = tempdir();
    let path = dir.join("store");
    let clock = clock();
    let remote = SharedTransport::default();
    let open = || {
        let mut store = Store::open(&path, schema())
            .unwrap()
            .with_clock(clock.clone());
        store
            .sync_through(remote.clone(), SyncPolicy::default())
            .unwrap();
        store
    };
    let mut waiting = open();
    let mut author = open();
    let since = waiting.changes(Since::Now, NOW).unwrap().cursor;
    assert_eq!(lists(&remote), 1);
    author.changes(Since::Now, NOW).unwrap();
    assert_eq!(lists(&remote), 1, "the other store's sync counts for both");
    let id = add(&mut author, "From the other store");
    // The store that stays open sees the write, due 5 s after it
    let changes = waiting.changes(Since::After(since), STAYS).unwrap();
    assert_eq!(changes.items[0].id, id);
    assert_eq!(changes.items[0].sources, [ChangeSource::Write]);
    assert!(changes.sync.pending_writes);
    assert_eq!(lists(&remote), 1);
    // And pushes it then, whichever store wrote it
    clock.advance(Duration::from_secs(5));
    assert!(
        !waiting
            .changes(Since::Now, STAYS)
            .unwrap()
            .sync
            .pending_writes
    );
    assert_eq!(lists(&remote), 2);
    assert!(remote.with(|t| t.items.contains_key(&id)));
    drop((waiting, author));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn conflicts_a_merge_found_are_seen_by_another_store_on_the_file() {
    let dir = tempdir();
    let path = dir.join("store");
    let clock = clock();
    let remote = SharedTransport::default();
    let mut elsewhere = attached(&clock, &remote);
    let id = add(&mut elsewhere, "Shared");
    elsewhere.sync_if_due().unwrap();
    let mut syncing = Store::open(&path, schema())
        .unwrap()
        .with_clock(clock.clone());
    syncing
        .sync_through(remote.clone(), SyncPolicy::default())
        .unwrap();
    syncing.sync_if_due().unwrap();
    let mut waiting = Store::open(&path, schema()).unwrap();
    let since = waiting.changes(Since::Now, NOW).unwrap().cursor;
    // Both write the owner before they sync again
    elsewhere
        .put(Change::update(id).set("owner", "ada"))
        .unwrap();
    syncing.put(Change::update(id).set("owner", "cy")).unwrap();
    elsewhere.sync_if_due().unwrap();
    syncing.sync_if_due().unwrap();
    let changes = waiting.changes(Since::After(since), NOW).unwrap();
    let change = changes.items.iter().find(|c| c.id == id).unwrap();
    assert_eq!(change.sources, [ChangeSource::Pull, ChangeSource::Write]);
    let Some([clash]) = change.clashes.as_deref() else {
        panic!("{change:?}")
    };
    assert_eq!(clash.field, "owner");
    for owner in ["ada", "cy"] {
        let owner = Some(Scalar::from(owner));
        assert!(clash.sides.iter().any(|side| side.value == owner));
    }
    // Another change of the item says nothing of them; the one that settles them says none is left
    let mut since = changes.cursor;
    for (field, value, want) in [("title", "Ours", None), ("owner", "bo", Some(vec![]))] {
        syncing
            .put(Change::update(id).set("title", "Ours").set(field, value))
            .unwrap();
        let changes = waiting.changes(Since::After(since), NOW).unwrap();
        assert_eq!(changes.items[0].clashes, want, "{field}");
        since = changes.cursor;
    }
    drop((syncing, waiting));
    std::fs::remove_dir_all(dir).unwrap();
}

/// The schema, with a rule that keeps the first of the owners written concurrently, in the rule's order
fn first_owner_wins() -> Schema {
    Schema::new().kind(
        "task",
        KindSchema::new()
            .field("title", FieldType::Scalar)
            .field("owner", FieldType::Scalar)
            .resolve("owner", "values[0]"),
    )
}

#[test]
fn a_pull_and_a_resolve_are_changes_with_their_source() {
    let clock = clock();
    let remote = SharedTransport::default();
    let mut elsewhere = attached(&clock, &remote);
    let id = add(&mut elsewhere, "Shared");
    elsewhere.sync_if_due().unwrap();
    let mut store = Store::in_memory(first_owner_wins())
        .unwrap()
        .with_clock(clock.clone());
    store
        .sync_through(remote.clone(), SyncPolicy::default())
        .unwrap();
    let since = store.changes(Since::Now, NOW).unwrap().cursor;
    let pulled = store.changes(Since::After(since), NOW).unwrap();
    assert!(
        pulled.is_empty(),
        "the first call's sync is before `since`'s cursor"
    );
    let first = store.changes(Since::After(since), NOW).unwrap();
    assert!(first.is_empty());
    let all = store
        .changes(Since::After(crate::Cursor { seq: 0, ..since }), NOW)
        .unwrap();
    assert_eq!(all.items[0].sources, [ChangeSource::Pull]);
    // Both write the owner, this store twice so the merge keeps its own; the rule keeps the other, written as this
    // store's own change, and the clash is settled: none is reported
    let since = all.cursor;
    elsewhere
        .put(Change::update(id).set("owner", "ada"))
        .unwrap();
    store.put(Change::update(id).set("owner", "bo")).unwrap();
    store.put(Change::update(id).set("owner", "cy")).unwrap();
    elsewhere.sync_if_due().unwrap();
    store.sync_if_due().unwrap();
    let resolved = store.changes(Since::After(since), NOW).unwrap();
    assert_eq!(resolved.items[0].sources[0], ChangeSource::Resolve);
    assert_eq!(resolved.items[0].clashes, None);
    assert_eq!(
        store.get(id).unwrap().unwrap().field("owner"),
        Some(&crate::Value::Scalar("ada".into()))
    );
}

#[test]
fn what_a_sync_refused_is_reported_and_the_other_items_merge() {
    let clock = clock();
    let remote = SharedTransport::default();
    let mut elsewhere = attached(&clock, &remote);
    let good = add(&mut elsewhere, "Good");
    elsewhere.sync_if_due().unwrap();
    let broken = crate::ItemId::generate();
    remote.with(|t| t.plant(broken, b"not a document".to_vec()));
    let mut store = attached(&clock, &remote);
    let changes = store.changes(Since::Now, NOW).unwrap();
    assert_eq!(
        changes.items.iter().map(|c| c.id).collect::<Vec<_>>(),
        [good]
    );
    assert_eq!(changes.refused.len(), 1);
    assert_eq!(changes.refused[0].item, broken);
    assert_eq!(changes.refused[0].reason, Refusal::Corrupt);
    assert!(!changes.is_empty());
}

#[test]
fn a_stores_debug_names_its_policy_and_not_its_transport() {
    let clock = clock();
    let store = attached(&clock, &SharedTransport::default());
    let shown = format!("{store:?}");
    assert!(
        shown.contains("SyncTarget { policy: SyncPolicy {"),
        "{shown}"
    );
    assert!(!shown.contains("SharedTransport"), "{shown}");
}

#[test]
fn an_invalid_policy_is_refused_when_attached() {
    let mut store = Store::in_memory(schema()).unwrap();
    let error = store
        .sync_through(
            SharedTransport::default(),
            SyncPolicy::default().every(Duration::from_secs(1)),
        )
        .unwrap_err();
    assert!(matches!(error, Error::InvalidPolicy(_)));
    assert!(
        error
            .to_string()
            .starts_with("invalid sync policy: an interval of 1s"),
        "{error}"
    );
}

#[test]
fn a_sync_by_hand_counts_as_one_and_the_status_names_the_remotes_commit() {
    let clock = clock();
    let remote = SharedTransport::default();
    remote.with(|t| t.commit = Some("abc123".to_owned()));
    let mut store = attached(&clock, &remote);
    add(&mut store, "One");
    store.sync(&mut remote.clone()).unwrap();
    let status = store.changes(Since::Now, STAYS).unwrap().sync;
    assert_eq!(lists(&remote), 1, "not due again");
    assert!(!status.pending_writes);
    assert_eq!(status.last_revision.as_deref(), Some("abc123"));
    // A sync by hand that fails is recorded too, and still fails
    remote.with(|t| t.failing = true);
    assert!(store.sync(&mut remote.clone()).is_err());
    assert_eq!(store.changes(Since::Now, STAYS).unwrap().sync.failures, 1);
}

#[test]
fn a_store_opened_read_only_reports_changes_and_never_syncs() {
    let dir = tempdir();
    let path = dir.join("store");
    let id = {
        let mut store = Store::open(&path, schema()).unwrap();
        add(&mut store, "One")
    };
    let mut reader = Store::open_read_only(&path).unwrap();
    let all = reader
        .changes(
            Since::After(crate::Cursor {
                replica: reader.replica(),
                seq: 0,
            }),
            NOW,
        )
        .unwrap();
    assert_eq!(all.items[0].id, id);
    assert!(all.sync.pending_writes);
    assert_eq!(all.sync.next_due, None);
    drop(reader);
    // Nothing was written: the file reads the same
    let conn = Connection::open(crate::store::database_in(&path)).unwrap();
    let attempts: i64 = conn
        .query_row("SELECT attempts FROM sync_state", [], |r| r.get(0))
        .unwrap();
    assert_eq!(attempts, 0);
    drop(conn);
    std::fs::remove_dir_all(dir).unwrap();
}

/// The time since the clock's start, in milliseconds
fn elapsed(clock: &FakeClock) -> i64 {
    clock.now_millis() - T0
}

#[test]
fn a_wait_with_nothing_changed_ends_at_its_timeout_with_the_cursor_as_it_was() {
    let clock = clock();
    let mut store = store_at(&clock);
    add(&mut store, "Before");
    let cursor = store.changes(Since::Now, NOW).unwrap().cursor;
    let waited = store.changes(Since::After(cursor), STAYS).unwrap();
    assert!(waited.is_empty() && waited.complete);
    assert_eq!(waited.cursor, cursor);
    assert_eq!(elapsed(&clock), 30_000);
    // From now, too
    assert!(store.changes(Since::Now, STAYS).unwrap().is_empty());
    assert_eq!(elapsed(&clock), 60_000);
    // A timeout too long to add to the time waits as long as it can, and the stop flag ends it
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = stop.clone();
    clock.schedule(Duration::from_secs(1), move || {
        flag.store(true, std::sync::atomic::Ordering::Relaxed);
    });
    store
        .changes_until(Since::Now, Duration::MAX, None, Some(&stop))
        .unwrap();
    assert_eq!(elapsed(&clock), 61_000);
}

#[test]
fn a_change_already_after_the_cursor_or_a_lost_cursor_returns_at_once() {
    let clock = clock();
    let mut store = store_at(&clock);
    let cursor = store.changes(Since::Now, NOW).unwrap().cursor;
    let id = add(&mut store, "Mine");
    let changes = store.changes(Since::After(cursor), STAYS).unwrap();
    assert_eq!(changes.items[0].id, id);
    assert_eq!(elapsed(&clock), 0);
    let lost = crate::Cursor {
        replica: crate::ReplicaId::generate(),
        seq: 1,
    };
    assert!(!store.changes(Since::After(lost), STAYS).unwrap().complete);
    assert_eq!(elapsed(&clock), 0);
}

#[test]
fn a_wait_is_woken_by_another_stores_write_to_the_file_within_a_poll() {
    let dir = tempdir();
    let path = dir.join("store");
    let clock = clock();
    let open = || {
        Store::open(&path, schema())
            .unwrap()
            .with_clock(clock.clone())
    };
    let mut waiting = open();
    let mut author = open();
    let mut reader = Store::open_read_only(&path)
        .unwrap()
        .with_clock(clock.clone());
    let written = Arc::new(std::sync::Mutex::new(None));
    let id = written.clone();
    // At 3.05 s: between two of the waiting store's looks
    clock.schedule(Duration::from_millis(3_050), move || {
        *id.lock().unwrap() = Some(add(&mut author, "From the other store"));
    });
    let changes = waiting.changes(Since::Now, STAYS).unwrap();
    assert_eq!(elapsed(&clock), 3_100, "seen at the next look");
    let id = written.lock().unwrap().unwrap();
    assert_eq!(changes.items[0].id, id);
    assert_eq!(changes.items[0].sources, [ChangeSource::Write]);
    // A store that may not write waits too, and only for other stores' writes
    let since = reader.changes(Since::Now, NOW).unwrap().cursor;
    let mut author = open();
    clock.schedule(Duration::from_secs(2), move || {
        add(&mut author, "Another");
    });
    let seen = reader.changes(Since::After(since), STAYS).unwrap();
    assert_eq!(seen.items.len(), 1);
    assert_eq!(elapsed(&clock), 5_100);
    drop((waiting, reader));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_wait_syncs_when_due_and_returns_with_what_the_pull_brought() {
    let clock = clock();
    let remote = SharedTransport::default();
    let mut waiting = attached(&clock, &remote);
    let mut other = attached(&clock, &remote);
    let since = waiting.changes(Since::Now, NOW).unwrap().cursor;
    let id = add(&mut other, "From elsewhere");
    other.sync_if_due().unwrap();
    // Synced at 0: due again between 60 s and 66 s, when the pull brings it
    let changes = waiting
        .changes(Since::After(since), Duration::from_secs(600))
        .unwrap();
    assert_eq!(changes.items[0].id, id);
    assert_eq!(changes.items[0].sources, [ChangeSource::Pull]);
    assert!(
        (60_000..66_000).contains(&elapsed(&clock)),
        "{}",
        elapsed(&clock)
    );
    assert_eq!(lists(&remote), 3);
}

#[test]
fn a_wait_returns_when_syncing_starts_failing_and_when_it_stops() {
    let clock = clock();
    let remote = SharedTransport::default();
    remote.with(|t| t.failing = true);
    let mut store = attached(&clock, &remote);
    let long = Duration::from_secs(3_600);
    // Never synced, so due at once: it fails, and that ends the wait
    let offline = store.changes(Since::Now, long).unwrap();
    assert_eq!(offline.sync.failures, 1);
    assert_eq!(elapsed(&clock), 0);
    // Failing still: another failure isn't news, and the wait goes on to its end
    let still = store.changes(Since::Now, Duration::from_secs(300)).unwrap();
    assert!(still.sync.failures > 1, "{:?}", still.sync);
    assert_eq!(elapsed(&clock), 300_000);
    // Back online: the next attempt works, and that ends the wait
    remote.with(|t| t.failing = false);
    let online = store.changes(Since::Now, long).unwrap();
    assert_eq!(online.sync.failures, 0);
    assert!(elapsed(&clock) < 300_000 + 3_600_000);
    assert_eq!(online.sync.last_success, Some(clock.now_millis()));
}

#[test]
fn a_stop_flag_ends_a_wait_at_the_next_look() {
    let clock = clock();
    let mut store = store_at(&clock);
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = stop.clone();
    clock.schedule(Duration::from_millis(2_030), move || {
        flag.store(true, std::sync::atomic::Ordering::Relaxed);
    });
    let changes = store
        .changes_until(Since::Now, STAYS, None, Some(&stop))
        .unwrap();
    assert!(changes.is_empty());
    assert_eq!(elapsed(&clock), 2_100);
    // Set before the call: it returns at once
    store
        .changes_until(Since::Now, STAYS, None, Some(&stop))
        .unwrap();
    assert_eq!(elapsed(&clock), 2_100);
}
