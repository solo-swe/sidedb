use crate::changes::SyncPolicy;
use crate::schema::Schema;
use crate::store::Store;
use crate::{Change, Error, FieldType, KindSchema};

fn store() -> Store {
    let task = KindSchema::new().field("title", FieldType::Scalar);
    Store::in_memory(Schema::new().kind("task", task)).unwrap()
}

fn add(store: &mut Store, title: &str) {
    store
        .put(Change::create("task").set("title", title))
        .unwrap();
}

#[test]
fn the_log_keeps_its_last_rows_and_never_reuses_a_number() {
    let mut store = store();
    let rows = crate::store::storage::LOG_ROWS;
    store
        .conn()
        .execute(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < ?1)
             INSERT INTO change_log (item, kind, deleted, source, time)
             SELECT '01a27ddc-804f-755b-a4f4-fb8e8a3ca53d', 'task', 0, 'write', 0 FROM n",
            [rows],
        )
        .unwrap();
    add(&mut store, "One more");
    let (count, oldest, newest): (i64, i64, i64) = store
        .conn()
        .query_row(
            "SELECT count(*), min(seq), max(seq) FROM change_log",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    // The first write logs the schema it publishes too
    assert_eq!((count, oldest, newest), (rows, 3, rows + 2));
}

/// A transport maker for [`Store::sync_due_through`]: none to sync with.
type NoTransport = fn(&Store) -> crate::Result<Option<Box<dyn crate::sync::Transport + Send>>>;

#[test]
fn a_call_with_nothing_to_sync_through_reads_no_schedule() {
    let mut store = store();
    add(&mut store, "One");
    // A schedule that can't be read: a call that reads it fails
    store.conn().execute_batch("DROP TABLE sync_state").unwrap();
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
        Err(Error::Storage(_))
    ));
}

#[test]
fn the_pending_write_is_the_first_of_the_stores_own_after_the_last_push() {
    let store = store();
    let log = |source: &str, time: i64| {
        store
            .conn()
            .execute(
                "INSERT INTO change_log (item, kind, deleted, source, time) VALUES ('i', 'task', 0, ?1, ?2)",
                rusqlite::params![source, time],
            )
            .unwrap();
    };
    let pending = || store.storage.schedule().unwrap().pending_since;
    assert_eq!(pending(), None, "an empty log");
    log("pull", 5);
    assert_eq!(pending(), None, "none of the store's own");
    // A merge first, then writes, the later one at an earlier time (a clock set back): the first write counts
    log("write", 30);
    log("write", 20);
    assert_eq!(pending(), Some(30));
    // Pushed through the first write: the next one is pending, and a migration or a resolve counts as one
    store
        .conn()
        .execute("UPDATE sync_state SET pushed_through = 2", [])
        .unwrap();
    assert_eq!(pending(), Some(20));
    store
        .conn()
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
    assert_eq!(
        plan(&store(), crate::store::sqlite::PENDING_SINCE, [0]),
        ["SEARCH change_log USING INTEGER PRIMARY KEY (rowid>?)"],
        "no sort, no scan"
    );
}

/// Prints the longest a sync that pulls 10,000 items goes without showing it is alive, while another process writes all
/// along: what `SILENCE` is chosen by (ADR-015).
#[test]
#[ignore = "a measurement, by hand: cargo test --release --lib longest_silence -- --ignored --nocapture"]
fn the_longest_silence_of_a_sync_of_10_000_items() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    let schema = || Schema::new().kind("task", KindSchema::new().field("title", FieldType::Scalar));
    let mut remote = crate::store::memory_transport_tests::SharedTransport::default();
    let mut elsewhere = store();
    let tasks =
        |count| (0..count).map(|n| Change::create("task").set("title", format!("Item {n}")));
    elsewhere.put_all(tasks(10_000)).unwrap();
    elsewhere.sync(&mut remote).unwrap();

    let dir = std::env::temp_dir().join(format!("sidedb-silence-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("store");
    let open = || {
        let store = Store::open(&path, schema()).unwrap();
        store.with_clock(std::sync::Arc::new(crate::clock::SystemClock))
    };
    let (mut syncing, mut writing, watching) = (open(), open(), open());
    let ended = AtomicBool::new(false);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            // Bounded, and with room for the sync between: a writer that never rests holds the sync up for good
            for _ in 0..200 {
                if ended.load(Ordering::Relaxed) {
                    break;
                }
                writing.put_all(tasks(100)).unwrap();
                std::thread::sleep(Duration::from_millis(50));
            }
        });
        let watched = &ended;
        let longest = scope.spawn(move || {
            let mut longest = 0;
            while !watched.load(Ordering::Relaxed) {
                if let Some(sync) = watching.storage.schedule().unwrap().under_way {
                    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
                    let now = i64::try_from(now.as_millis()).unwrap();
                    longest = longest.max(now - sync.renewed);
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            longest
        });
        let start = Instant::now();
        syncing.sync(&mut remote).unwrap();
        let took = start.elapsed();
        ended.store(true, Ordering::Relaxed);
        let longest = longest.join().unwrap();
        println!("a sync of {took:?}, silent for {longest} ms at most");
    });
    drop((syncing, writing));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn the_logs_bounds_are_looked_up_never_scanned_for() {
    let plan = plan(&store(), crate::store::sqlite::LOG_BOUNDS, []);
    let looked_up = plan.iter().filter(|step| step.contains("SEARCH")).count();
    assert_eq!(looked_up, 2, "{plan:?}");
    assert!(!plan.iter().any(|step| step.contains("SCAN change_log")));
}

/// SQLite's plan for the statement, one line per step.
fn plan(store: &Store, sql: &str, params: impl rusqlite::Params) -> Vec<String> {
    store
        .conn()
        .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
        .unwrap()
        .query_map(params, |row| row.get(3))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}
