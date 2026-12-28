use std::sync::Arc;
use std::time::Duration;

use crate::changes::{ChangeSource, Since, SyncPolicy};
use crate::clock::{Clock, FakeClock};
use crate::schema::Schema;
use crate::store::Store;
use crate::store::fake_storage::FakeStorage;
use crate::store::memory_transport_tests::SharedTransport;
use crate::store::storage::{LOG_ROWS, LogEntry};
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
    Store::on_fake_storage(schema())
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

#[test]
fn a_store_without_a_transport_reports_its_own_changes_and_syncs_nothing() {
    let clock = clock();
    let mut store = store_at(&clock);
    let first = store.changes(Since::Now, NOW).unwrap();
    assert!(first.is_empty() && first.complete);
    assert_eq!(first.sync.next_due, None);
    assert!(!first.sync.pending_writes);
    assert_eq!(store.cursor().unwrap(), first.cursor);
    let id = add(&mut store, "One");
    let changes = store.changes(Since::After(first.cursor), NOW).unwrap();
    assert_eq!(store.cursor().unwrap(), changes.cursor);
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
    // One item written until the log is 3 rows past its bound: the schema's and two tasks' are dropped, and a cursor
    // before them may have missed some
    let written = LogEntry {
        item: crate::ItemId::generate(),
        kind: "task",
        deleted: false,
        source: Ok(ChangeSource::Write),
        time: T0,
        clashes_changed: false,
    };
    let tx = store.storage.begin().unwrap();
    for _ in current.cursor.seq..LOG_ROWS + 3 {
        tx.log(&written).unwrap();
    }
    tx.commit().unwrap();
    let missed = store.changes(Since::After(start), NOW).unwrap();
    assert!(!missed.complete);
    assert_eq!(missed.items.len(), 3, "two tasks and the item written");
    let mut at_bound = start;
    at_bound.seq = 3;
    assert!(store.changes(Since::After(at_bound), NOW).unwrap().complete);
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

/// A transport maker for [`Store::sync_due_through`]
type TransportMaker = fn(&Store) -> crate::Result<Option<Box<dyn crate::sync::Transport + Send>>>;

#[test]
fn a_call_with_nothing_to_sync_through_attempts_no_sync() {
    let mut store = store_at(&clock());
    add(&mut store, "One");
    let synced_by_hand: Option<TransportMaker> = None;
    let without_remote: Option<TransportMaker> = Some(|_| Ok(None));
    for transport in [synced_by_hand, without_remote] {
        let synced = store.sync_due_through(&SyncPolicy::default(), true, transport);
        assert!(synced.unwrap().is_none());
    }
    assert_eq!(store.storage.schedule().unwrap().attempts, 0);
}

#[test]
fn a_sync_another_process_takes_while_the_transport_is_made_is_not_made_twice() {
    let mut store = store_at(&clock());
    let taken_meanwhile: TransportMaker = |store| {
        let tx = store.storage.begin()?;
        tx.record_attempt(T0)?;
        tx.commit()?;
        Ok(Some(Box::new(SharedTransport::default())))
    };
    let synced = store.sync_due_through(&SyncPolicy::default(), true, Some(taken_meanwhile));
    assert!(synced.unwrap().is_none());
    assert_eq!(store.storage.schedule().unwrap().attempts, 1);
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
    assert_eq!(failure.kind, crate::SyncFailureKind::Other);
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
    let storage = FakeStorage::default();
    let clock = clock();
    let remote = SharedTransport::default();
    let open = || {
        let mut store = storage.open(schema()).unwrap().with_clock(clock.clone());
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
}

#[test]
fn a_write_another_process_makes_while_a_sync_runs_stays_pending_until_the_next() {
    let storage = FakeStorage::default();
    let clock = clock();
    let remote = SharedTransport::default();
    let mut syncing = storage.open(schema()).unwrap().with_clock(clock.clone());
    syncing
        .sync_through(remote.clone(), SyncPolicy::default())
        .unwrap();
    add(&mut syncing, "Before");
    let mut other = storage.open(schema()).unwrap().with_clock(clock.clone());
    remote.with(|t| {
        t.during_finish = Some(Box::new(move || {
            add(&mut other, "Meanwhile");
        }));
    });
    let items = |remote: &SharedTransport| remote.with(|t| t.items.len());
    assert!(syncing.sync_if_due().unwrap().pending_writes);
    // The database's record, and the item written before
    assert_eq!(items(&remote), 2);
    assert!(!syncing.sync_if_due().unwrap().pending_writes);
    assert_eq!(items(&remote), 3);
}

/// Two stores on one file, each syncing through a remote of its own, so what each syncs can be told apart.
struct Neighbors {
    clock: Arc<FakeClock>,
    syncing: Store,
    remote: SharedTransport,
    other: Arc<std::sync::Mutex<Store>>,
    others_remote: SharedTransport,
}

impl Neighbors {
    /// With a write no sync has pushed, though both synced before.
    fn with_a_pending_write() -> Self {
        let storage = FakeStorage::default();
        let clock = clock();
        let open = |remote: &SharedTransport| {
            let mut store = storage.open(schema()).unwrap().with_clock(clock.clone());
            store
                .sync_through(remote.clone(), SyncPolicy::default())
                .unwrap();
            store
        };
        let (remote, others_remote) = (SharedTransport::default(), SharedTransport::default());
        let (mut syncing, other) = (open(&remote), open(&others_remote));
        syncing.sync_if_due().unwrap();
        add(&mut syncing, "Pending");
        clock.advance(Duration::from_secs(5));
        Self {
            clock,
            syncing,
            remote,
            other: Arc::new(std::sync::Mutex::new(other)),
            others_remote,
        }
    }

    /// Syncs, `steps` happening one after another while the push waits for the remote.
    fn sync_while(&mut self, steps: Vec<Box<dyn FnOnce() + Send>>) -> crate::SyncStatus {
        self.remote.with(|t| t.while_pushing = steps);
        self.syncing.sync_if_due().unwrap()
    }

    /// The other store calls a method (`immediate`: is dropped); how many syncs it has made since the start.
    fn others_call(&self, immediate: bool) -> impl Fn() -> usize + Send + Clone + 'static {
        let (other, remote) = (self.other.clone(), self.others_remote.clone());
        move || {
            other.lock().unwrap().sync_due(immediate).unwrap();
            lists(&remote)
        }
    }

    fn others_write(&self) -> impl Fn() + Send + 'static {
        let other = self.other.clone();
        move || {
            add(&mut other.lock().unwrap(), "Meanwhile");
        }
    }
}

#[test]
fn a_store_starts_no_sync_while_anothers_is_under_way_but_for_its_own_write_as_it_is_dropped() {
    let mut stores = Neighbors::with_a_pending_write();
    let (call, last_call) = (stores.others_call(false), stores.others_call(true));
    let write = stores.others_write();
    let status = stores.sync_while(vec![Box::new(move || {
        assert_eq!(call(), 0, "the write is being pushed");
        assert_eq!(last_call(), 0);
        write();
        assert_eq!(call(), 0, "due once the sync ends");
        assert_eq!(last_call(), 1, "pushed before it's gone");
    })]);
    assert_eq!((status.failures, lists(&stores.remote)), (0, 2));
}

#[test]
fn a_write_made_during_a_sync_is_due_by_the_schedule_once_it_ends() {
    let mut stores = Neighbors::with_a_pending_write();
    let call = stores.others_call(false);
    let write = stores.others_write();
    assert!(stores.sync_while(vec![Box::new(write)]).pending_writes);
    assert_eq!(call(), 0);
    stores.clock.advance(Duration::from_secs(5));
    assert_eq!(call(), 1);
}

#[test]
fn a_feed_waits_out_anothers_sync_and_a_sync_asked_for_doesnt() {
    let mut stores = Neighbors::with_a_pending_write();
    let (other, others_remote) = (stores.other.clone(), stores.others_remote.clone());
    let clock = stores.clock.clone();
    stores.sync_while(vec![Box::new(move || {
        let mut other = other.lock().unwrap();
        let since = clock.now_millis();
        let waited = other.changes(Since::Now, Duration::from_secs(10)).unwrap();
        assert_eq!(clock.now_millis(), since + 10_000);
        assert_eq!(waited.sync.next_due, Some(since + 15_000));
        assert_eq!(lists(&others_remote), 0);
        other.sync(&mut others_remote.clone()).unwrap();
        assert_eq!(lists(&others_remote), 1);
    })]);
}

#[test]
fn a_long_sync_stays_under_way_while_it_beats_and_a_silent_one_for_15_seconds() {
    let mut stores = Neighbors::with_a_pending_write();
    let steps = (0..20).map(|_| {
        let (clock, call) = (stores.clock.clone(), stores.others_call(true));
        Box::new(move || {
            clock.advance(Duration::from_secs(1));
            assert_eq!(call(), 0);
        }) as Box<dyn FnOnce() + Send>
    });
    let steps = steps.collect();
    stores.sync_while(steps);

    let mut stores = Neighbors::with_a_pending_write();
    let (clock, call) = (stores.clock.clone(), stores.others_call(false));
    stores.sync_while(vec![Box::new(move || {
        clock.advance(Duration::from_millis(14_999));
        assert_eq!(call(), 0);
        clock.advance(Duration::from_millis(1));
        assert_eq!(call(), 1, "taken for killed: its write is due again");
    })]);
}

#[test]
fn a_sync_that_ends_is_no_longer_under_way_however_it_ends_and_leaves_anothers_mark() {
    let mut stores = Neighbors::with_a_pending_write();
    let under_way = |store: &Store| store.storage.schedule().unwrap().under_way;
    stores.sync_while(vec![]);
    assert_eq!(under_way(&stores.syncing), None);

    add(&mut stores.syncing, "Another");
    stores.remote.with(|t| t.failing = true);
    assert_eq!(stores.syncing.sync_if_due().unwrap().failures, 1);
    assert_eq!(under_way(&stores.syncing), None);

    stores.remote.with(|t| t.failing = false);
    let other = stores.other.clone();
    stores.remote.with(|t| {
        t.while_pushing = vec![Box::new(move || {
            let other = other.lock().unwrap();
            let tx = other.storage.begin().unwrap();
            tx.record_attempt(T0).unwrap();
            tx.commit().unwrap();
        })];
    });
    stores.syncing.sync(&mut stores.remote.clone()).unwrap();
    assert_eq!(
        under_way(&stores.syncing).map(|sync| sync.renewed),
        Some(T0),
        "the other's sync goes on"
    );
}

#[test]
fn conflicts_a_merge_found_are_seen_by_another_store_on_the_file() {
    let storage = FakeStorage::default();
    let clock = clock();
    let remote = SharedTransport::default();
    let mut elsewhere = attached(&clock, &remote);
    let id = add(&mut elsewhere, "Shared");
    elsewhere.sync_if_due().unwrap();
    let mut syncing = storage.open(schema()).unwrap().with_clock(clock.clone());
    syncing
        .sync_through(remote.clone(), SyncPolicy::default())
        .unwrap();
    syncing.sync_if_due().unwrap();
    let mut waiting = storage.open(schema()).unwrap();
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
    let mut store = Store::on_fake_storage(first_owner_wins())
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
    let mut store = Store::on_fake_storage(schema()).unwrap();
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
    let storage = FakeStorage::default();
    let id = add(&mut storage.open(schema()).unwrap(), "One");
    let mut reader = storage.open_read_only().unwrap();
    reader
        .sync_through(SharedTransport::default(), SyncPolicy::default())
        .unwrap();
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
    assert_eq!(reader.storage.schedule().unwrap().attempts, 0);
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
    let storage = FakeStorage::default();
    let clock = clock();
    let open = || storage.open(schema()).unwrap().with_clock(clock.clone());
    let mut waiting = open();
    let mut author = open();
    let mut reader = storage.open_read_only().unwrap().with_clock(clock.clone());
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
