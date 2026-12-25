//! The store's SQLite file (design §4.1, option C): documents, their pending updates and the index, so that one
//! transaction writes them together and they can never disagree.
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
//! - the index's tables ([`index`](super::index)), derived from the documents and rebuilt from them at will.

use std::path::Path;

use loro::{ExportMode, LoroDoc, LoroValue, VersionVector};
use rusqlite::{Connection, OpenFlags, OptionalExtension, Transaction, params};

use super::index;
use crate::changes::{ChangeSource, Schedule};
use crate::clash;
use crate::encoding::{LORO_VERSION, is_newer_loro};
use crate::{Clash, Error, Item, ItemId, Kind, KindSchema, Refusal, ReplicaId, Result};

/// The file's format, in SQLite's `user_version`; a later sidedb that changes it migrates from every earlier one.
/// 2 added `meta`, with the replica's ID; 3 added `remigrate`; 4 added the change log and the sync schedule; 5 added
/// `set_aside`, for deleting a database (design §3.6); 6 dropped `remigrate` and the change log's `version`, which
/// only the code migrations ADR-004 replaced used; 7 added the commits that wrote each value of a concurrent write
/// (ADR-006); 8 dropped the concurrent writes, which the index now finds in the documents, and marks the changes that
/// changed an item's clashes (ADR-010).
pub(crate) const FORMAT: i64 = 8;

/// The most rows the change log keeps: a write past it drops the oldest.
pub(crate) const LOG_ROWS: i64 = 10_000;

/// The source a refusal's log row has.
const REFUSED: &str = "refused";

/// How many pending updates an item with a large snapshot may have before a write folds them into it.
pub(crate) const FOLD_AT: i64 = 32;

/// The most bytes of a small snapshot, which every write replaces: Loro writes and reads one in microseconds, and takes
/// several times as long to import even a few pending updates, at each read and each write (SDB-81).
pub(crate) const SMALL_SNAPSHOT: i64 = 16 * 1024;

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

/// How many statements a connection keeps compiled.
const PREPARED_STATEMENTS: usize = 128;

/// Opens the connection's database, creating the tables in an empty one.
pub(crate) fn prepare(conn: &mut Connection) -> Result<()> {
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
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let found: i64 = tx.pragma_query_value(None, "user_version", |row| row.get(0))?;
    match found {
        0..=7 => {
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

/// Checks a file opened read-only is a store of this sidedb's format, which it reads without changing anything.
pub(crate) fn check_read_only(conn: &Connection) -> Result<()> {
    conn.busy_timeout(std::time::Duration::from_secs(5))?;
    let found: i64 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
    match found {
        FORMAT => Ok(()),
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

/// Opens the store's file to read it, checking it's of this sidedb's format.
pub(crate) fn open_read_only(database: &Path) -> Result<Connection> {
    let conn = Connection::open_with_flags(
        database,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    check_read_only(&conn)?;
    Ok(conn)
}

/// The store's replica ID as kept, without drawing one.
pub(crate) fn kept_replica(conn: &Connection) -> Result<Option<ReplicaId>> {
    Ok(meta(conn, "replica")?.and_then(|kept| kept.parse().ok()))
}

/// The store's replica ID, drawn the first time it's asked for and kept.
pub(crate) fn replica(conn: &Connection) -> Result<ReplicaId> {
    if let Some(id) = kept_replica(conn)? {
        return Ok(id);
    }
    let id = ReplicaId::generate();
    set_meta(conn, "replica", &id.to_string())?;
    Ok(id)
}

/// The Loro version that last wrote the store (design §4.3): `None` when it's this sidedb's or earlier, now recorded
/// as this one's; the later version when it's later, and the store is to be read and never written.
pub(crate) fn newer_loro(conn: &Connection) -> Result<Option<String>> {
    match meta(conn, "loro")? {
        Some(found) if is_newer_loro(&found) => Ok(Some(found)),
        Some(found) if found == LORO_VERSION => Ok(None),
        _ => {
            set_meta(conn, "loro", LORO_VERSION)?;
            Ok(None)
        }
    }
}

/// Replaces the item's stored document with `doc` whole, its pending updates folded in: how a trimmed document
/// replaces the full one (design §4.2). `item` is what it holds, the same as before, so its index rows stay, and record
/// that they hold for the new version too; but its clashes are read from its history, and looked for again: a trim of a
/// very large document can lose one, or leave few enough changes to look through (ADR-010).
pub(crate) fn replace_document(
    tx: &Transaction<'_>,
    item: &Item,
    doc: &LoroDoc,
    schema: Option<&KindSchema>,
    time: i64,
) -> Result<()> {
    let id = item.id();
    let key = id.to_string();
    let before: Vec<u8> = tx.query_row("SELECT version FROM items WHERE id = ?1", [&key], |r| {
        r.get(0)
    })?;
    let version = doc.oplog_vv().encode();
    let snapshot = doc.export(ExportMode::snapshot())?;
    tx.execute("DELETE FROM updates WHERE item = ?1", [&key])?;
    tx.execute(
        "UPDATE items SET version = ?2, snapshot = ?3 WHERE id = ?1",
        params![key, version, snapshot],
    )?;
    index::carry_version(tx, id, &before, &version)?;
    let listed = index::clashes_of(tx, id)?;
    index::write_clashes(tx, id, &clash::unsettled(doc, item, schema)?)?;
    if !clash::same_clashes(&index::clashes_of(tx, id)?, &listed) {
        log_change(tx, item, ChangeSource::Pull, time, true)?;
    }
    Ok(())
}

/// The item's document as it stands: its snapshot with its pending updates imported. `None` when there's no such item.
pub(crate) fn load(conn: &Connection, id: ItemId) -> Result<Option<LoroDoc>> {
    let key = id.to_string();
    let Some(snapshot) = one(
        conn,
        "SELECT snapshot FROM items WHERE id = ?1",
        [&key],
        |row| row.get::<_, Vec<u8>>(0),
    )
    .optional()?
    else {
        return Ok(None);
    };
    // Loro folds a peer's consecutive changes with one message into one, here and on import alike (ADR-007): every
    // write's message starts with its stamp, so only writes by one author with one message in one millisecond fold
    let doc = LoroDoc::new();
    doc.import(&snapshot)?;
    let mut stmt = conn.prepare_cached("SELECT bytes FROM updates WHERE item = ?1 ORDER BY seq")?;
    let updates = stmt.query_map([&key], |row| row.get::<_, Vec<u8>>(0))?;
    let updates = updates.collect::<rusqlite::Result<Vec<_>>>()?;
    if !updates.is_empty() {
        doc.import_batch(&updates)?;
    }
    Ok(Some(doc))
}

/// Every item's version, as its last write recorded it.
pub(crate) fn versions(conn: &Connection) -> Result<Vec<(ItemId, VersionVector)>> {
    versions_in(conn, "SELECT id, version FROM items ORDER BY id")
}

/// The versions a query lists, in its order.
fn versions_in(conn: &Connection, query: &str) -> Result<Vec<(ItemId, VersionVector)>> {
    let mut stmt = conn.prepare_cached(query)?;
    let rows = stmt.query_map([], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, Vec<u8>>(1)?))
    })?;
    let mut versions = Vec::new();
    for row in rows {
        let (id, version) = row?;
        if let Ok(id) = id.parse() {
            versions.push((id, VersionVector::decode(&version)?));
        }
    }
    Ok(versions)
}

/// Every document a sync compares and pushes, with its version: the items, and what is set aside (design §3.6).
pub(crate) fn synced_versions(conn: &Connection) -> Result<Vec<(ItemId, VersionVector)>> {
    let mut versions = self::versions(conn)?;
    versions.extend(set_aside_versions(conn)?);
    versions.sort_by_key(|(id, _)| *id);
    Ok(versions)
}

/// Every set-aside document's version, in ID order.
pub(crate) fn set_aside_versions(conn: &Connection) -> Result<Vec<(ItemId, VersionVector)>> {
    versions_in(conn, "SELECT id, version FROM set_aside ORDER BY id")
}

/// Every set-aside document's ID, in order, without its version.
pub(crate) fn set_aside_ids(conn: &Connection) -> Result<Vec<ItemId>> {
    ids_in(conn, "SELECT id FROM set_aside ORDER BY id", [])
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

/// The set-aside document `id`'s version as kept, encoded; `None` when there's none.
pub(crate) fn set_aside_version(conn: &Connection, id: ItemId) -> Result<Option<Vec<u8>>> {
    let mut stmt = conn.prepare_cached("SELECT version FROM set_aside WHERE id = ?1")?;
    Ok(stmt
        .query_row([id.to_string()], |row| row.get(0))
        .optional()?)
}

/// The IDs of the items it holds, at most `limit` of them, in no order.
pub(crate) fn item_ids(conn: &Connection, limit: usize) -> Result<Vec<ItemId>> {
    let limit = i64::try_from(limit).unwrap_or(i64::MAX);
    ids_in(conn, "SELECT id FROM items LIMIT ?1", [limit])
}

/// Whether the store holds the item `id` among its items.
pub(crate) fn holds(conn: &Connection, id: ItemId) -> Result<bool> {
    let mut stmt = conn.prepare_cached("SELECT EXISTS (SELECT 1 FROM items WHERE id = ?1)")?;
    Ok(stmt.query_row([id.to_string()], |row| row.get(0))?)
}

/// The set-aside document `id`, `None` when there's none.
pub(crate) fn load_set_aside(conn: &Connection, id: ItemId) -> Result<Option<LoroDoc>> {
    let Some(snapshot) = conn
        .query_row(
            "SELECT snapshot FROM set_aside WHERE id = ?1",
            [id.to_string()],
            |row| row.get::<_, Vec<u8>>(0),
        )
        .optional()?
    else {
        return Ok(None);
    };
    let doc = LoroDoc::new();
    doc.import(&snapshot)?;
    Ok(Some(doc))
}

/// Keeps `doc` set aside as `id`, replacing what was.
pub(crate) fn write_set_aside(tx: &Transaction<'_>, id: ItemId, doc: &LoroDoc) -> Result<()> {
    tx.execute(
        "INSERT INTO set_aside (id, version, snapshot) VALUES (?1, ?2, ?3)
         ON CONFLICT (id) DO UPDATE SET version = excluded.version, snapshot = excluded.snapshot",
        params![
            id.to_string(),
            doc.oplog_vv().encode(),
            doc.export(ExportMode::snapshot())?
        ],
    )?;
    Ok(())
}

pub(crate) fn remove_set_aside(tx: &Transaction<'_>, id: ItemId) -> Result<()> {
    tx.execute("DELETE FROM set_aside WHERE id = ?1", [id.to_string()])?;
    Ok(())
}

/// Takes the item out of the items, its index rows and its pending updates with it: what a deletion sets aside. Logs
/// it as deleted, by `source`.
pub(crate) fn remove_item(
    tx: &Transaction<'_>,
    item: &Item,
    source: ChangeSource,
    time: i64,
) -> Result<()> {
    let key = item.id().to_string();
    index::remove(tx, item.id())?;
    tx.execute("DELETE FROM updates WHERE item = ?1", [&key])?;
    tx.execute("DELETE FROM items WHERE id = ?1", [&key])?;
    let seq = tx
        .prepare_cached(
            "INSERT INTO change_log (item, kind, deleted, source, time) VALUES (?1, ?2, 1, ?3, ?4)",
        )?
        .insert(params![key, item.kind().as_str(), source.as_str(), time])?;
    trim_log(tx, seq)
}

/// A value the store keeps about itself in `meta`.
pub(crate) fn meta(conn: &Connection, key: &str) -> Result<Option<String>> {
    Ok(
        one(conn, "SELECT value FROM meta WHERE key = ?1", [key], |r| {
            r.get(0)
        })
        .optional()?,
    )
}

pub(crate) fn set_meta(conn: &Connection, key: &str, value: &str) -> Result<()> {
    conn.execute(
        "INSERT INTO meta (key, value) VALUES (?1, ?2)
         ON CONFLICT (key) DO UPDATE SET value = excluded.value",
        [key, value],
    )?;
    Ok(())
}

pub(crate) fn delete_meta(conn: &Connection, key: &str) -> Result<()> {
    conn.execute("DELETE FROM meta WHERE key = ?1", [key])?;
    Ok(())
}

/// How many items the application sees.
pub(crate) fn item_count(conn: &Connection) -> Result<usize> {
    let count: i64 = one(conn, "SELECT count(*) FROM items", [], |r| r.get(0))?;
    Ok(usize::try_from(count).unwrap_or(0))
}

/// The item's kind from the index, `None` when there's no such item.
pub(crate) fn kind_of(conn: &Connection, id: ItemId) -> Result<Option<Kind>> {
    Ok(one(
        conn,
        "SELECT kind FROM item_index WHERE id = ?1",
        [id.to_string()],
        |row| row.get::<_, String>(0),
    )
    .optional()?
    .map(Kind::new))
}

/// What a write stores for one item, in the caller's transaction.
pub(crate) struct ItemRow<'a> {
    pub item: &'a Item,
    pub doc: &'a LoroDoc,
    /// The version the document had when it was loaded; `None` for a new item.
    pub loaded: Option<&'a VersionVector>,
    /// The item's kind's schema; `None` for a kind the application doesn't know.
    pub schema: Option<&'a KindSchema>,
    /// Where the write came from, for its change log row.
    pub source: ChangeSource,
    /// When it was written, in milliseconds since the epoch, by the store's clock.
    pub time: i64,
    /// The document's unsettled clashes, when it holds changes new to this replica; `None` for this replica's own
    /// write, which knew every other one, so it can only settle a clash the index has already (ADR-010).
    pub clashes: Option<&'a [Clash]>,
}

/// Writes the item's document, its index rows and its change log row. The document is a new snapshot when the item is
/// new, its stored snapshot is at most [`SMALL_SNAPSHOT`] or it has [`FOLD_AT`] pending updates; otherwise the changes
/// since it was loaded are one more pending update. Returns the items it linked to before the write.
pub(crate) fn write(tx: &Transaction<'_>, row: &ItemRow<'_>) -> Result<Vec<ItemId>> {
    let id = row.item.id();
    let key = id.to_string();
    let had_clashes = index::has_clashes(tx, id)?;
    // As they were listed, before the index has the item's tombstone as it is now
    let listed = if had_clashes {
        index::clashes_of(tx, id)?
    } else {
        Vec::new()
    };
    let version = row.doc.oplog_vv().encode();
    // The stored snapshot's size, which SQLite reads without the snapshot, and when the item was last written
    let (stored, pending, written): (i64, i64, Option<i64>) = one(
        tx,
        "SELECT coalesce((SELECT length(snapshot) FROM items WHERE id = ?1), 0),
                (SELECT count(*) FROM updates WHERE item = ?1),
                (SELECT updated_at FROM item_index WHERE id = ?1)",
        [&key],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    match row.loaded {
        Some(loaded) if stored > SMALL_SNAPSHOT && pending + 1 < FOLD_AT => {
            let update = row.doc.export(ExportMode::updates(loaded))?;
            run(
                tx,
                "INSERT INTO updates (item, bytes) VALUES (?1, ?2)",
                params![key, update],
            )?;
            run(
                tx,
                "UPDATE items SET version = ?2 WHERE id = ?1",
                params![key, version],
            )?;
        }
        _ => {
            // This replica's own second write of a millisecond; a trimmed document has no change to fold from
            let folds = row.clashes.is_none()
                && written.is_some()
                && written == row.item.last_updated_at()
                && !row.doc.is_shallow();
            let snapshot = if folds {
                folded(row.doc)?.export(ExportMode::snapshot())?
            } else {
                row.doc.export(ExportMode::snapshot())?
            };
            run(tx, "DELETE FROM updates WHERE item = ?1", [&key])?;
            run(
                tx,
                "INSERT INTO items (id, kind, version, snapshot) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT (id) DO UPDATE SET version = excluded.version, snapshot = excluded.snapshot",
                params![key, row.item.kind().as_str(), version, snapshot],
            )?;
        }
    }
    let former_targets = index::write(tx, row.item, row.schema, &version)?;
    match row.clashes {
        Some(clashes) => index::write_clashes(tx, id, clashes)?,
        None if had_clashes => {
            index::write_clashes(tx, id, &clash::unsettled(row.doc, row.item, row.schema)?)?;
        }
        None => {}
    }
    let clashes_changed = (had_clashes || row.clashes.is_some_and(|found| !found.is_empty()))
        && !clash::same_clashes(&index::clashes_of(tx, id)?, &listed);
    log_change(tx, row.item, row.source, row.time, clashes_changed)?;
    Ok(former_targets)
}

/// The document with its writes of one millisecond folded into one revision, as a replica that imports them has them
/// (ADR-007): Loro folds changes it imports, and never one into a change it read from a snapshot.
fn folded(doc: &LoroDoc) -> Result<LoroDoc> {
    let folded = LoroDoc::new();
    folded.import(&doc.export(ExportMode::all_updates())?)?;
    // A field written empty is a root container no change holds: opened, the snapshot has it again
    if let LoroValue::Map(roots) = doc.get_deep_value() {
        for (name, value) in roots.iter() {
            match value {
                LoroValue::String(_) => drop(folded.get_text(name.as_str())),
                LoroValue::List(_) => drop(folded.get_list(name.as_str())),
                LoroValue::Double(_) => drop(folded.get_counter(name.as_str())),
                _ => drop(folded.get_map(name.as_str())),
            }
        }
    }
    Ok(folded)
}

/// Adds a change log row for the item as it now is, and whether its clashes changed, dropping the oldest rows past
/// [`LOG_ROWS`].
fn log_change(
    tx: &Transaction<'_>,
    item: &Item,
    source: ChangeSource,
    time: i64,
    clashes_changed: bool,
) -> Result<()> {
    // Cached: every write runs it
    let seq = tx
        .prepare_cached(
            "INSERT INTO change_log (item, kind, deleted, source, time, clashes) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        )?
        .insert(params![
            item.id().to_string(),
            item.kind().as_str(),
            item.is_deleted(),
            source.as_str(),
            time,
            clashes_changed
        ])?;
    trim_log(tx, seq)
}

/// Adds a row for a change to the database's own record: a cursor moves past it, as past any change, and a feed gives
/// nothing for it.
pub(crate) fn log_record(
    tx: &Transaction<'_>,
    kind: &str,
    source: ChangeSource,
    time: i64,
) -> Result<()> {
    let seq = tx
        .prepare_cached(
            "INSERT INTO change_log (item, kind, deleted, source, time) VALUES (?1, ?2, 0, ?3, ?4)",
        )?
        .insert(params![
            ItemId::DATABASE.to_string(),
            kind,
            source.as_str(),
            time
        ])?;
    trim_log(tx, seq)
}

/// Adds a row for an item a sync refused, with why; `kind` is the store's own copy's, or empty for an item it lacks.
pub(crate) fn log_refusal(
    tx: &Transaction<'_>,
    id: ItemId,
    kind: Option<&Kind>,
    reason: &Refusal,
    time: i64,
) -> Result<()> {
    tx.execute(
        "INSERT INTO change_log (item, kind, deleted, source, reason, time) VALUES (?1, ?2, 0, ?3, ?4, ?5)",
        params![
            id.to_string(),
            kind.map_or("", Kind::as_str),
            REFUSED,
            reason.encode(),
            time
        ],
    )?;
    trim_log(tx, tx.last_insert_rowid())
}

fn trim_log(tx: &Transaction<'_>, newest: i64) -> Result<()> {
    tx.prepare_cached("DELETE FROM change_log WHERE seq <= ?1")?
        .execute([newest - LOG_ROWS])?;
    Ok(())
}

/// The newest sequence number in the log, 0 when it's empty; and the oldest kept, `None` when it's empty. Each its own
/// query: SQLite looks one up, and reads the whole log for both at once.
pub(crate) const LOG_BOUNDS: &str = "SELECT coalesce((SELECT max(seq) FROM change_log), 0),
            (SELECT min(seq) FROM change_log)";

/// The log's bounds, by [`LOG_BOUNDS`].
pub(crate) fn log_bounds(conn: &Connection) -> Result<(i64, Option<i64>)> {
    Ok(one(conn, LOG_BOUNDS, [], |r| Ok((r.get(0)?, r.get(1)?)))?)
}

/// A number SQLite changes when another connection commits to the file, and never for this one's own commits: how a
/// waiting store learns of another process's write (design §3.5).
pub(crate) fn data_version(conn: &Connection) -> Result<i64> {
    Ok(conn.pragma_query_value(None, "data_version", |r| r.get(0))?)
}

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
pub(super) fn run(conn: &Connection, sql: &str, params: impl rusqlite::Params) -> Result<()> {
    conn.prepare_cached(sql)?.execute(params)?;
    Ok(())
}

/// A change log row.
#[derive(Debug)]
pub(crate) struct LogRow {
    pub seq: i64,
    pub item: ItemId,
    pub kind: Kind,
    pub deleted: bool,
    /// What changed it; `Err` with the refusal for a row of an item a sync refused.
    pub source: std::result::Result<ChangeSource, Refusal>,
    /// Whether it changed which unsettled clashes the item has.
    pub clashes_changed: bool,
}

/// The log's rows after `after`, oldest first. A row sidedb can't read back (an item ID that doesn't parse, a source
/// or a reason it doesn't know) is left out.
pub(crate) fn log_after(conn: &Connection, after: i64) -> Result<Vec<LogRow>> {
    let mut stmt = conn.prepare_cached(
        "SELECT seq, item, kind, deleted, source, reason, clashes FROM change_log WHERE seq > ?1 ORDER BY seq",
    )?;
    let rows = stmt.query_map([after], |r| {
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

/// The first write no sync has pushed, logged after `pushed_through`: read up the log from there, its first of the
/// store's own commits (a write, a migration, a resolve: what a sync pushes) ends the read. A sync moves `pushed_through` to the log's end, so what follows it is the store's own writes, seldom
/// anything else: a call never reads every write it holds (SDB-59).
pub(crate) const PENDING_SINCE: &str =
    "SELECT time FROM change_log WHERE seq > ?1 AND source IN ('write', 'migration', 'resolve')
     ORDER BY seq LIMIT 1";

/// The sync schedule as the file keeps it, with the time of the first write no sync has pushed.
pub(crate) fn schedule(conn: &Connection) -> Result<Schedule> {
    let (last_attempt, attempts, failures, pushed_through): (Option<i64>, u32, u32, i64) = one(
        conn,
        "SELECT last_attempt, attempts, failures, pushed_through FROM sync_state",
        [],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
    )?;
    let pending_since = conn
        .prepare_cached(PENDING_SINCE)?
        .query_row([pushed_through], |r| r.get(0))
        .optional()?;
    Ok(Schedule {
        last_attempt,
        attempts,
        failures,
        pending_since,
    })
}

/// What the file says of its last syncs: (last success, last failure's time and message, failures in a row, last
/// commit).
pub(crate) type SyncRecord = (Option<i64>, Option<(i64, String)>, u32, Option<String>);

pub(crate) fn sync_record(conn: &Connection) -> Result<SyncRecord> {
    Ok(one(
        conn,
        "SELECT last_success, failure_time, failure_message, failures, last_commit FROM sync_state",
        [],
        |r| {
            let failure = match (r.get::<_, Option<i64>>(1)?, r.get::<_, Option<String>>(2)?) {
                (Some(time), Some(message)) => Some((time, message)),
                _ => None,
            };
            Ok((r.get(0)?, failure, r.get(3)?, r.get(4)?))
        },
    )?)
}

/// Records that a sync starts now.
pub(crate) fn record_attempt(conn: &Connection, now: i64) -> Result<()> {
    run(
        conn,
        "UPDATE sync_state SET last_attempt = ?1, attempts = attempts + 1",
        [now],
    )
}

/// Records a sync that succeeded: the store's own writes through `pushed_through` are pushed.
pub(crate) fn record_success(
    conn: &Connection,
    now: i64,
    pushed_through: Option<i64>,
    last_commit: Option<&str>,
) -> Result<()> {
    run(
        conn,
        "UPDATE sync_state SET last_success = ?1, failures = 0,
         pushed_through = max(pushed_through, coalesce(?2, pushed_through)),
         last_commit = coalesce(?3, last_commit)",
        params![now, pushed_through, last_commit],
    )
}

/// Records a sync the transport failed.
pub(crate) fn record_failure(conn: &Connection, now: i64, message: &str) -> Result<()> {
    run(
        conn,
        "UPDATE sync_state SET failures = failures + 1, failure_time = ?1, failure_message = ?2",
        params![now, message],
    )
}

/// The first `write` row in `(start, end]`, a write some store on the file made while a sync ran: the sync may not
/// have pushed it.
pub(crate) fn first_write_between(conn: &Connection, start: i64, end: i64) -> Result<Option<i64>> {
    Ok(one(
        conn,
        "SELECT min(seq) FROM change_log WHERE seq > ?1 AND seq <= ?2 AND source = 'write'",
        [start, end],
        |r| r.get(0),
    )?)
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
pub(crate) fn pending_updates(conn: &Connection, id: ItemId) -> i64 {
    conn.query_row(
        "SELECT count(*) FROM updates WHERE item = ?1",
        [id.to_string()],
        |r| r.get(0),
    )
    .unwrap()
}
