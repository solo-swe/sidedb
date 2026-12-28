//! The store's SQLite file (design §4.1, option C): documents, their pending updates and the index, so that one
//! transaction writes them together and they can never disagree. All of sidedb's SQL is here and in [`index`]: a
//! [`Storage`] for the store's rules, which decide nothing here (ADR-013). What the index holds, and how a query reads
//! it, is decided in [`index_plan`](super::index_plan).
//!
//! - `items`: an item's last folded snapshot, its kind and its current version vector;
//! - `updates`: the updates written since that snapshot, in order: a write to an item with a large snapshot appends one
//!   instead of rewriting it, and every `FOLD_AT` of them are folded into a new one. A small snapshot is rewritten by
//!   every write;
//! - `meta`: what the store keeps about itself (its replica's ID, the Loro that last wrote it, the name its application
//!   opens it by, the deletions it applied);
//! - `change_log` and `sync_state`: what changed, by whom, and the sync schedule every process on the file shares (design
//!   §3.5);
//! - `set_aside`: the database's record, and the items a deletion in force set aside (design §3.6);
//! - the index's tables ([`index`]), derived from the documents and rebuilt from them at will.

mod health;
mod index;
mod opening;

pub(crate) use opening::database_in;

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Deref;
use std::path::Path;

use rusqlite::{
    Connection, OpenFlags, OptionalExtension, Transaction, TransactionBehavior, params,
};

use super::index_plan::fingerprint::IndexFingerprint;
use super::loro_document::{LoroSnapshot, LoroUpdate, LoroVersion, StoredDocument};
use super::storage::{
    AggregateKey, EventRow, ItemState, LOG_ROWS, LogBounds, LogEntry, LogRow, Storage,
    StorageDriver, StorageTransaction, StorageView, SyncRecord,
};
use crate::changes::{ChangeSource, Schedule, SyncFailure, SyncFailureKind, SyncUnderWay};
use crate::expression::PartValue;
use crate::page::{EventPlace, IndexValue, SortPlace};
use crate::query::{ClashQuery, CountQuery, Direction, Edge, Query, SearchQuery};
use crate::schema::{Combination, Schema};
use crate::{
    Clash, DerivedData, Error, EventQuery, Item, ItemId, Kind, KindSchema, Refusal, Result, Scalar,
};

/// The file's format, in SQLite's `user_version`; a later sidedb that changes it migrates from every earlier one.
/// 2 added `meta`, with the replica's ID; 3 added `remigrate`; 4 added the change log and the sync schedule; 5 added
/// `set_aside`, for deleting a database (design §3.6); 6 dropped `remigrate` and the change log's `version`, which
/// only the code migrations ADR-004 replaced used; 7 added the commits that wrote each value of a concurrent write
/// (ADR-006); 8 dropped the concurrent writes, which the index now finds in the documents, and marks the changes that
/// changed an item's clashes (ADR-010); 9 added what kind of failure the last failed sync ended in; 10 added the sync
/// under way (ADR-015).
pub(super) const FORMAT: i64 = 10;

/// The source a refusal's log row has.
const REFUSED: &str = "refused";

const SCHEMA: &str = "
    CREATE TABLE items (
        id TEXT PRIMARY KEY,
        kind TEXT NOT NULL,
        version BLOB NOT NULL,
        snapshot BLOB NOT NULL
    ) STRICT;
    CREATE TABLE updates (
        seq INTEGER PRIMARY KEY AUTOINCREMENT,
        item TEXT NOT NULL REFERENCES items (id),
        bytes BLOB NOT NULL
    ) STRICT;
    CREATE INDEX updates_item ON updates (item, seq);
";

/// Format 2's addition: what the store keeps about itself.
const META: &str = "CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL) STRICT;";

/// Format 3's addition, which format 6 drops: items an older application wrote, for a newer one's code migration.
const REMIGRATE: &str = "
    CREATE TABLE remigrate (
        item TEXT PRIMARY KEY REFERENCES items (id),
        from_version INTEGER NOT NULL
    ) STRICT;
";

/// Format 4's addition (design §3.5): a row per item a write, a merge or a resolve wrote, and per item a
/// sync refused (its `reason`); the concurrent writes a merge found, which format 8 drops; and the sync schedule, one row.
/// `AUTOINCREMENT`, so a number is never used twice, also after rows are dropped.
const CHANGES: &str = "
    CREATE TABLE change_log (
        seq INTEGER PRIMARY KEY AUTOINCREMENT,
        item TEXT NOT NULL,
        kind TEXT NOT NULL,
        version INTEGER NOT NULL,
        deleted INTEGER NOT NULL,
        source TEXT NOT NULL,
        reason TEXT,
        time INTEGER NOT NULL
    ) STRICT;
    CREATE TABLE change_conflicts (
        seq INTEGER NOT NULL REFERENCES change_log (seq) ON DELETE CASCADE,
        field TEXT NOT NULL,
        ours BLOB,
        theirs BLOB,
        kept BLOB
    ) STRICT;
    CREATE INDEX change_conflicts_seq ON change_conflicts (seq);
    CREATE TABLE sync_state (
        id INTEGER PRIMARY KEY CHECK (id = 1),
        last_attempt INTEGER,
        attempts INTEGER NOT NULL DEFAULT 0,
        last_success INTEGER,
        failures INTEGER NOT NULL DEFAULT 0,
        failure_time INTEGER,
        failure_message TEXT,
        pushed_through INTEGER NOT NULL DEFAULT 0,
        last_commit TEXT
    ) STRICT;
    INSERT INTO sync_state (id) VALUES (1);
";

/// Format 5's addition (design §3.6): documents that sync like items but that the application doesn't see: the
/// database's own record, and the items a deletion in force set aside. Kept whole, never indexed.
const SET_ASIDE: &str = "
    CREATE TABLE set_aside (
        id TEXT PRIMARY KEY,
        version BLOB NOT NULL,
        snapshot BLOB NOT NULL
    ) STRICT;
";

/// Format 6's change: what only the code migrations used goes (ADR-004).
const NO_MIGRATIONS: &str = "
    DROP TABLE remigrate;
    ALTER TABLE change_log DROP COLUMN version;
";

/// Format 7's addition (ADR-006): the commits that wrote each value of a concurrent write, `<peer>:<counter>`; `NULL`
/// in a row an older sidedb logged.
const CONFLICT_COMMITS: &str = "
    ALTER TABLE change_conflicts ADD COLUMN our_commit TEXT;
    ALTER TABLE change_conflicts ADD COLUMN their_commit TEXT;
";

/// Format 8's change (ADR-010): an item's clashes are the index's, and a log row says whether its change changed them.
const CLASH_CHANGES: &str = "
    DROP TABLE change_conflicts;
    ALTER TABLE change_log ADD COLUMN clashes INTEGER NOT NULL DEFAULT 0;
";

/// Format 9's addition (design §3.5): the last failure's kind, which an older sidedb didn't tell.
const FAILURE_KIND: &str =
    "ALTER TABLE sync_state ADD COLUMN failure_kind TEXT NOT NULL DEFAULT 'other';";

/// Format 10's addition (ADR-015): when the sync under way last showed it was alive, `NULL` with none; and the log's last
/// row when it started.
const SYNC_UNDER_WAY: &str = "
    ALTER TABLE sync_state ADD COLUMN sync_renewed INTEGER;
    ALTER TABLE sync_state ADD COLUMN sync_started_after INTEGER NOT NULL DEFAULT 0;
";

/// How many statements a connection keeps compiled.
const PREPARED_STATEMENTS: usize = 128;

/// A store's SQLite database: one connection to it.
#[derive(Debug)]
pub(super) struct SqliteStorage(Connection);

impl SqliteStorage {
    /// Opens the database, a path or one of SQLite's `file:` URIs, creating its tables when it's empty.
    pub(super) fn open(database: &Path) -> Result<Self> {
        Self::prepared(Connection::open(database)?)
    }

    /// A database in memory, gone with its connection.
    pub(super) fn in_memory() -> Result<Self> {
        Self::prepared(Connection::open_in_memory()?)
    }

    fn prepared(mut conn: Connection) -> Result<Self> {
        prepare(&mut conn)?;
        Ok(Self(conn))
    }

    /// Opens the database's file to read it, changing nothing.
    ///
    /// # Errors
    /// [`Error::NewerStoreFormat`] or [`Error::OlderStoreFormat`] when it isn't of this sidedb's format.
    pub(super) fn open_read_only(database: &Path) -> Result<Self> {
        let conn = Self::connection_to_read(database)?;
        let found: i64 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
        match found {
            FORMAT => Ok(Self(conn)),
            newer if newer > FORMAT => Err(Error::NewerStoreFormat {
                found: newer,
                supported: FORMAT,
            }),
            older => Err(Error::OlderStoreFormat {
                found: older,
                current: FORMAT,
            }),
        }
    }

    /// Of a path or a `file:` URI, as [`SqliteStorage::open`] takes, whatever the file's format.
    fn connection_to_read(database: &Path) -> Result<Connection> {
        let conn = Connection::open_with_flags(
            database,
            OpenFlags::SQLITE_OPEN_READ_ONLY
                | OpenFlags::SQLITE_OPEN_NO_MUTEX
                | OpenFlags::SQLITE_OPEN_URI,
        )?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        Ok(conn)
    }
}

#[derive(Debug)]
pub(crate) struct SqliteDriver;

impl StorageDriver for SqliteDriver {
    fn open(&self, location: &Path) -> Result<Box<dyn Storage + Send>> {
        Ok(Box::new(SqliteStorage::open(location)?))
    }

    fn open_read_only(&self, location: &Path) -> Result<Box<dyn Storage + Send>> {
        Ok(Box::new(SqliteStorage::open_read_only(location)?))
    }

    fn open_scratch(&self) -> Result<Box<dyn Storage + Send>> {
        Ok(Box::new(SqliteStorage::in_memory()?))
    }

    fn read_meta(&self, location: &Path, key: &str) -> Option<String> {
        let conn = SqliteStorage::connection_to_read(location).ok()?;
        SqliteStorage(conn).meta(key).ok().flatten()
    }
}

impl Deref for SqliteStorage {
    type Target = Connection;

    fn deref(&self) -> &Connection {
        &self.0
    }
}

/// Readies the connection, creating the tables in an empty database and bringing an older one's up to date.
fn prepare(conn: &mut Connection) -> Result<()> {
    #[cfg(test)]
    assert_in_a_database_test();
    conn.busy_timeout(std::time::Duration::from_secs(5))?;
    // A write runs more different statements than the 16 rusqlite keeps: each would be compiled again every time
    conn.set_prepared_statement_cache_capacity(PREPARED_STATEMENTS);
    // WAL: readers in other processes don't block a writer. NORMAL: a power loss can lose the last commits, but a
    // crash or a kill never leaves a transaction half written
    conn.pragma_update(None, "journal_mode", "WAL")?;
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    conn.pragma_update(None, "foreign_keys", true)?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let found: i64 = tx.pragma_query_value(None, "user_version", |row| row.get(0))?;
    match found {
        0..=9 => {
            // Each format's changes, from the file's on
            let additions = [
                SCHEMA,
                META,
                REMIGRATE,
                CHANGES,
                SET_ASIDE,
                NO_MIGRATIONS,
                CONFLICT_COMMITS,
                CLASH_CHANGES,
                FAILURE_KIND,
                SYNC_UNDER_WAY,
            ];
            let from = usize::try_from(found).unwrap_or(0);
            for sql in &additions[from..] {
                tx.execute_batch(sql)?;
            }
        }
        FORMAT => {}
        newer => {
            return Err(Error::NewerStoreFormat {
                found: newer,
                supported: FORMAT,
            });
        }
    }
    tx.pragma_update(None, "user_version", FORMAT)?;
    tx.commit()?;
    Ok(())
}

/// The newest sequence number in the log, 0 when it's empty; and the oldest kept, `None` when it's empty. Each its own
/// query: SQLite looks one up, and reads the whole log for both at once.
pub(super) const LOG_BOUNDS: &str = "SELECT coalesce((SELECT max(seq) FROM change_log), 0),
            (SELECT min(seq) FROM change_log)";

/// The first write no sync has pushed, logged after `pushed_through`: read up the log from there, its first of the
/// store's own commits (a write, a migration, a resolve: what a sync pushes) ends the read. A sync moves `pushed_through` to the log's end, so what follows it is the store's own writes, seldom
/// anything else: a call never reads every write it holds (SDB-59).
pub(super) const PENDING_SINCE: &str =
    "SELECT time FROM change_log WHERE seq > ?1 AND source IN ('write', 'migration', 'resolve')
     ORDER BY seq LIMIT 1";

/// The first write logged after a sync started. Not what it resolves or pulls itself: its own log rows follow too.
const WRITTEN_SINCE: &str =
    "SELECT time FROM change_log WHERE seq > ?1 AND source = 'write' ORDER BY seq LIMIT 1";

/// The one row a query returns, its statement kept compiled for the next call: compiling one takes several times as
/// long as running it (SDB-81).
fn one<T>(
    conn: &Connection,
    sql: &str,
    params: impl rusqlite::Params,
    read: impl FnOnce(&rusqlite::Row<'_>) -> rusqlite::Result<T>,
) -> rusqlite::Result<T> {
    conn.prepare_cached(sql)?.query_row(params, read)
}

/// Runs a statement that returns no rows, kept compiled as [`one`]'s is.
fn run(conn: &Connection, sql: &str, params: impl rusqlite::Params) -> Result<()> {
    conn.prepare_cached(sql)?.execute(params)?;
    Ok(())
}

/// The IDs and versions a query lists, in its order; one whose ID doesn't parse is left out.
fn versions_in(conn: &Connection, query: &str) -> Result<Vec<(ItemId, LoroVersion)>> {
    let mut stmt = conn.prepare_cached(query)?;
    let rows = stmt.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            LoroVersion::from_bytes(row.get(1)?),
        ))
    })?;
    let mut versions = Vec::new();
    for row in rows {
        let (id, version) = row?;
        if let Ok(id) = id.parse() {
            versions.push((id, version));
        }
    }
    Ok(versions)
}

/// The IDs a query lists, in its order; one that doesn't parse is left out.
fn ids_in(conn: &Connection, query: &str, params: impl rusqlite::Params) -> Result<Vec<ItemId>> {
    let mut stmt = conn.prepare_cached(query)?;
    let ids = stmt.query_map(params, |row| row.get::<_, String>(0))?;
    let mut parsed = Vec::new();
    for id in ids {
        if let Ok(id) = id?.parse() {
            parsed.push(id);
        }
    }
    Ok(parsed)
}

/// The connection, and a transaction on it.
impl<C: Deref<Target = Connection>> StorageView for C {
    fn document(&self, id: ItemId) -> Result<Option<StoredDocument>> {
        let key = id.to_string();
        let sql = "SELECT snapshot FROM items WHERE id = ?1";
        let Some(snapshot) = one(self, sql, [&key], |row| row.get(0)).optional()? else {
            return Ok(None);
        };
        let mut stmt =
            self.prepare_cached("SELECT bytes FROM updates WHERE item = ?1 ORDER BY seq")?;
        let updates_since = stmt
            .query_map([&key], |row| Ok(LoroUpdate::from_bytes(row.get(0)?)))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(Some(StoredDocument {
            snapshot: LoroSnapshot::from_bytes(snapshot),
            updates_since,
        }))
    }

    fn versions(&self) -> Result<Vec<(ItemId, LoroVersion)>> {
        versions_in(self, "SELECT id, version FROM items ORDER BY id")
    }

    fn item_ids(&self, limit: usize) -> Result<Vec<ItemId>> {
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        ids_in(self, "SELECT id FROM items LIMIT ?1", [limit])
    }

    fn item_count(&self) -> Result<usize> {
        let count: i64 = one(self, "SELECT count(*) FROM items", [], |r| r.get(0))?;
        Ok(usize::try_from(count).unwrap_or(0))
    }

    fn holds(&self, id: ItemId) -> Result<bool> {
        let sql = "SELECT EXISTS (SELECT 1 FROM items WHERE id = ?1)";
        Ok(one(self, sql, [id.to_string()], |row| row.get(0))?)
    }

    fn item_state(&self, id: ItemId) -> Result<ItemState> {
        // The snapshot's size, which SQLite reads without the snapshot
        Ok(one(
            self,
            "SELECT coalesce((SELECT length(snapshot) FROM items WHERE id = ?1), 0),
                    (SELECT count(*) FROM updates WHERE item = ?1),
                    (SELECT updated_at FROM item_index WHERE id = ?1)",
            [id.to_string()],
            |r| {
                Ok(ItemState {
                    snapshot_bytes: r.get(0)?,
                    pending_updates: r.get(1)?,
                    written_at: r.get(2)?,
                })
            },
        )?)
    }

    fn set_aside(&self, id: ItemId) -> Result<Option<LoroSnapshot>> {
        let sql = "SELECT snapshot FROM set_aside WHERE id = ?1";
        let bytes = one(self, sql, [id.to_string()], |row| row.get(0)).optional()?;
        Ok(bytes.map(LoroSnapshot::from_bytes))
    }

    fn set_aside_version(&self, id: ItemId) -> Result<Option<LoroVersion>> {
        let sql = "SELECT version FROM set_aside WHERE id = ?1";
        let bytes = one(self, sql, [id.to_string()], |row| row.get(0)).optional()?;
        Ok(bytes.map(LoroVersion::from_bytes))
    }

    fn set_aside_versions(&self) -> Result<Vec<(ItemId, LoroVersion)>> {
        versions_in(self, "SELECT id, version FROM set_aside ORDER BY id")
    }

    fn set_aside_ids(&self) -> Result<Vec<ItemId>> {
        ids_in(self, "SELECT id FROM set_aside ORDER BY id", [])
    }

    fn meta(&self, key: &str) -> Result<Option<String>> {
        let sql = "SELECT value FROM meta WHERE key = ?1";
        Ok(one(self, sql, [key], |r| r.get(0)).optional()?)
    }

    fn damage(&self) -> Result<Vec<String>> {
        health::damage(self)
    }

    fn log_bounds(&self) -> Result<LogBounds> {
        Ok(one(self, LOG_BOUNDS, [], |r| {
            Ok(LogBounds {
                newest: r.get(0)?,
                oldest: r.get(1)?,
            })
        })?)
    }

    fn log_after(&self, seq: i64) -> Result<Vec<LogRow>> {
        let mut stmt = self.prepare_cached(
            "SELECT seq, item, kind, deleted, source, reason, clashes FROM change_log WHERE seq > ?1 ORDER BY seq",
        )?;
        let rows = stmt.query_map([seq], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, bool>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, Option<String>>(5)?,
                r.get::<_, bool>(6)?,
            ))
        })?;
        let mut found = Vec::new();
        for row in rows {
            let (seq, item, kind, deleted, source, reason, clashes_changed) = row?;
            // An item ID that doesn't parse, a source or a reason it doesn't know: left out
            let source = if source == REFUSED {
                reason.as_deref().and_then(Refusal::decode).map(Err)
            } else {
                ChangeSource::parse(&source).map(Ok)
            };
            if let (Ok(item), Some(source)) = (item.parse(), source) {
                found.push(LogRow {
                    seq,
                    item,
                    kind: Kind::new(kind),
                    deleted,
                    source,
                    clashes_changed,
                });
            }
        }
        Ok(found)
    }

    fn first_write_between(&self, after: i64, through: i64) -> Result<Option<i64>> {
        Ok(one(
            self,
            "SELECT min(seq) FROM change_log WHERE seq > ?1 AND seq <= ?2 AND source = 'write'",
            [after, through],
            |r| r.get(0),
        )?)
    }

    fn schedule(&self) -> Result<Schedule> {
        let (mut schedule, pushed_through, renewed, started_after) = one(
            self,
            "SELECT last_attempt, attempts, failures, pushed_through, sync_renewed, sync_started_after
             FROM sync_state",
            [],
            |r| {
                let schedule = Schedule {
                    last_attempt: r.get(0)?,
                    attempts: r.get(1)?,
                    failures: r.get(2)?,
                    ..Schedule::default()
                };
                Ok((
                    schedule,
                    r.get::<_, i64>(3)?,
                    r.get::<_, Option<i64>>(4)?,
                    r.get::<_, i64>(5)?,
                ))
            },
        )?;
        schedule.pending_since =
            one(self, PENDING_SINCE, [pushed_through], |r| r.get(0)).optional()?;
        if let Some(renewed) = renewed {
            let written_since =
                one(self, WRITTEN_SINCE, [started_after], |r| r.get(0)).optional()?;
            schedule.under_way = Some(SyncUnderWay {
                renewed,
                written_since,
            });
        }
        Ok(schedule)
    }

    fn sync_record(&self) -> Result<SyncRecord> {
        Ok(one(
            self,
            "SELECT last_success, failure_time, failure_message, failures, last_commit, failure_kind
             FROM sync_state",
            [],
            |r| {
                let kind = SyncFailureKind::parse(&r.get::<_, String>(5)?);
                let last_failure = match (r.get(1)?, r.get(2)?) {
                    (Some(time), Some(message)) => Some(SyncFailure {
                        time,
                        kind,
                        message,
                    }),
                    _ => None,
                };
                Ok(SyncRecord {
                    last_success: r.get(0)?,
                    last_failure,
                    failures_in_a_row: r.get(3)?,
                    last_commit: r.get(4)?,
                })
            },
        )?)
    }

    fn has_index_for(&self, schema: &Schema) -> Result<bool> {
        Ok(index::built_for(self).as_deref() == Some(index::version(schema).as_str()))
    }

    fn fingerprints(&self, schema: &Schema) -> Result<BTreeMap<ItemId, IndexFingerprint>> {
        health::fingerprints(self, schema)
    }

    fn kind_of(&self, id: ItemId) -> Result<Option<Kind>> {
        index::kind_of(self, id)
    }

    fn links_of(&self, id: ItemId, rel: Option<&str>, direction: Direction) -> Result<Vec<Edge>> {
        index::links_of(self, id, rel, direction)
    }

    fn clashes(
        &self,
        query: &ClashQuery,
        after: Option<(ItemId, &str)>,
        limit: Option<u64>,
    ) -> Result<Vec<Clash>> {
        index::clashes(self, query, after, limit)
    }

    fn has_clashes(&self, id: ItemId) -> Result<bool> {
        index::has_clashes(self, id)
    }

    fn derived_fields(
        &self,
        id: ItemId,
        kind: &Kind,
        schema: &KindSchema,
    ) -> Result<BTreeMap<String, Scalar>> {
        index::derived_fields(self, id, kind, schema)
    }

    fn list(&self, query: &Query, limit: Option<u64>) -> Result<Vec<(ItemId, SortPlace)>> {
        index::query(self, query, limit)
    }

    fn count(&self, query: &Query) -> Result<usize> {
        index::count(self, query)
    }

    fn count_by(&self, query: &CountQuery, limit: Option<u64>) -> Result<Vec<(IndexValue, u64)>> {
        index::count_by(self, query, limit)
    }

    fn search(&self, query: &SearchQuery, skipped: u32, limit: Option<u64>) -> Result<Vec<ItemId>> {
        index::search(self, query, skipped, limit)
    }

    fn events(&self, query: &EventQuery, limit: Option<u64>) -> Result<Vec<EventRow>> {
        index::events(self, query, limit)
    }

    fn event_place(&self, row: &EventRow) -> Result<EventPlace> {
        index::event_place(self, row)
    }

    fn event_counts(&self, query: &EventQuery, width: i64) -> Result<Vec<(i64, u64)>> {
        index::event_counts(self, query, width)
    }

    fn event_counts_by_group(
        &self,
        query: &EventQuery,
        width: i64,
    ) -> Result<Vec<(String, i64, u64)>> {
        index::event_counts_by_group(self, query, width)
    }
}

impl Storage for SqliteStorage {
    fn begin(&self) -> Result<Box<dyn StorageTransaction + '_>> {
        // Immediate: what a transaction reads is read under the write lock, so another process's write can't land
        // between its reads and its writes
        let tx = Transaction::new_unchecked(&self.0, TransactionBehavior::Immediate)?;
        Ok(Box::new(tx))
    }

    fn snapshot(&self) -> Result<Box<dyn StorageView + '_>> {
        Ok(Box::new(self.0.unchecked_transaction()?))
    }

    fn data_version(&self) -> Result<i64> {
        Ok(self
            .0
            .pragma_query_value(None, "data_version", |r| r.get(0))?)
    }

    #[cfg(test)]
    fn connection(&self) -> &Connection {
        &self.0
    }
}

impl StorageTransaction for Transaction<'_> {
    fn write_snapshot(
        &self,
        id: ItemId,
        kind: &Kind,
        version: &LoroVersion,
        snapshot: &LoroSnapshot,
    ) -> Result<()> {
        let key = id.to_string();
        run(self, "DELETE FROM updates WHERE item = ?1", [&key])?;
        run(
            self,
            "INSERT INTO items (id, kind, version, snapshot) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (id) DO UPDATE SET version = excluded.version, snapshot = excluded.snapshot",
            params![key, kind.as_str(), version.as_bytes(), snapshot.as_bytes()],
        )
    }

    fn append_update(&self, id: ItemId, version: &LoroVersion, update: &LoroUpdate) -> Result<()> {
        let key = id.to_string();
        run(
            self,
            "INSERT INTO updates (item, bytes) VALUES (?1, ?2)",
            params![key, update.as_bytes()],
        )?;
        run(
            self,
            "UPDATE items SET version = ?2 WHERE id = ?1",
            params![key, version.as_bytes()],
        )
    }

    fn replace_document(
        &self,
        id: ItemId,
        version: &LoroVersion,
        snapshot: &LoroSnapshot,
    ) -> Result<()> {
        let key = id.to_string();
        let sql = "SELECT version FROM items WHERE id = ?1";
        let before = LoroVersion::from_bytes(one(self, sql, [&key], |r| r.get(0))?);
        run(self, "DELETE FROM updates WHERE item = ?1", [&key])?;
        run(
            self,
            "UPDATE items SET version = ?2, snapshot = ?3 WHERE id = ?1",
            params![key, version.as_bytes(), snapshot.as_bytes()],
        )?;
        index::carry_version(self, id, &before, version)
    }

    fn remove_item(&self, id: ItemId) -> Result<()> {
        index::remove(self, id)?;
        let key = id.to_string();
        run(self, "DELETE FROM updates WHERE item = ?1", [&key])?;
        run(self, "DELETE FROM items WHERE id = ?1", [&key])
    }

    fn write_set_aside(
        &self,
        id: ItemId,
        version: &LoroVersion,
        snapshot: &LoroSnapshot,
    ) -> Result<()> {
        run(
            self,
            "INSERT INTO set_aside (id, version, snapshot) VALUES (?1, ?2, ?3)
             ON CONFLICT (id) DO UPDATE SET version = excluded.version, snapshot = excluded.snapshot",
            params![id.to_string(), version.as_bytes(), snapshot.as_bytes()],
        )
    }

    fn remove_set_aside(&self, id: ItemId) -> Result<()> {
        run(
            self,
            "DELETE FROM set_aside WHERE id = ?1",
            [id.to_string()],
        )
    }

    fn set_meta(&self, key: &str, value: &str) -> Result<()> {
        run(
            self,
            "INSERT INTO meta (key, value) VALUES (?1, ?2)
             ON CONFLICT (key) DO UPDATE SET value = excluded.value",
            [key, value],
        )
    }

    fn delete_meta(&self, key: &str) -> Result<()> {
        run(self, "DELETE FROM meta WHERE key = ?1", [key])
    }

    fn log(&self, entry: &LogEntry<'_>) -> Result<()> {
        let (source, reason) = match entry.source {
            Ok(source) => (source.as_str(), None),
            Err(refusal) => (REFUSED, Some(refusal.encode())),
        };
        let seq = self
            .prepare_cached(
                "INSERT INTO change_log (item, kind, deleted, source, reason, time, clashes)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            )?
            .insert(params![
                entry.item.to_string(),
                entry.kind,
                entry.deleted,
                source,
                reason,
                entry.time,
                entry.clashes_changed
            ])?;
        run(
            self,
            "DELETE FROM change_log WHERE seq <= ?1",
            [seq - LOG_ROWS],
        )
    }

    fn record_attempt(&self, now: i64) -> Result<u32> {
        Ok(one(
            self,
            "UPDATE sync_state SET last_attempt = ?1, attempts = attempts + 1, sync_renewed = ?1,
             sync_started_after = (SELECT coalesce(max(seq), 0) FROM change_log)
             RETURNING attempts",
            [now],
            |r| r.get(0),
        )?)
    }

    fn renew_sync(&self, attempt: u32, now: i64) -> Result<()> {
        run(
            self,
            "UPDATE sync_state SET sync_renewed = ?2 WHERE attempts = ?1 AND sync_renewed IS NOT NULL",
            params![attempt, now],
        )
    }

    fn end_sync(&self, attempt: u32) -> Result<()> {
        run(
            self,
            "UPDATE sync_state SET sync_renewed = NULL WHERE attempts = ?1",
            [attempt],
        )
    }

    fn record_success(
        &self,
        now: i64,
        pushed_through: Option<i64>,
        last_commit: Option<&str>,
    ) -> Result<()> {
        run(
            self,
            "UPDATE sync_state SET last_success = ?1, failures = 0,
             pushed_through = max(pushed_through, coalesce(?2, pushed_through)),
             last_commit = coalesce(?3, last_commit)",
            params![now, pushed_through, last_commit],
        )
    }

    fn record_failure(&self, failure: &SyncFailure) -> Result<()> {
        run(
            self,
            "UPDATE sync_state SET failures = failures + 1,
             failure_time = ?1, failure_kind = ?2, failure_message = ?3",
            params![failure.time, failure.kind.as_str(), failure.message],
        )
    }

    fn reset_index(&self, schema: &Schema) -> Result<()> {
        index::reset(self, schema)
    }

    fn finish_index(&self, schema: &Schema) -> Result<()> {
        index::finish(self, schema)
    }

    fn write_index(
        &self,
        item: &Item,
        schema: Option<&KindSchema>,
        version: &LoroVersion,
    ) -> Result<Vec<ItemId>> {
        index::write(self, item, schema, version)
    }

    fn write_clashes(&self, id: ItemId, clashes: &[Clash]) -> Result<()> {
        index::write_clashes(self, id, clashes)
    }

    fn write_derived(
        &self,
        id: ItemId,
        schema: Option<(&Kind, &KindSchema)>,
        derived: &DerivedData,
    ) -> Result<()> {
        index::write_derived(self, id, schema, derived)
    }

    fn replace_parts(
        &self,
        id: ItemId,
        parts: &BTreeMap<AggregateKey, PartValue>,
    ) -> Result<BTreeSet<AggregateKey>> {
        index::replace_parts(self, id, parts)
    }

    fn write_total(&self, aggregate: &AggregateKey, combination: Combination) -> Result<()> {
        index::write_total(self, aggregate, combination)
    }

    fn commit(self: Box<Self>) -> Result<()> {
        Ok(Transaction::commit(*self)?)
    }
}

/// Fails a unit test that opens a database: that is an integration test, in a module named `database_tests` (AGENTS.md,
/// Testing conventions). The test's name is its thread's; one run on the main thread, or a thread a test starts, has none.
#[cfg(test)]
fn assert_in_a_database_test() {
    let thread = std::thread::current();
    let name = thread.name().unwrap_or_default();
    assert!(
        !name.contains("::") || name.contains("database_tests::"),
        "{name} opens a database: it belongs in a `database_tests` module"
    );
}

#[cfg(test)]
mod database_tests;
