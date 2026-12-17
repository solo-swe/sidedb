//! The index (design §2.4): derived from the documents, never synced, and rebuilt from them whenever it's missing or
//! was built for another schema's indexed and searched fields.
//!
//! - `item_index`: each item's kind and tombstone, as the schema's version reads them (ADR-004), and the version of its
//!   document they were read from: a store that merges without indexing (the `sidedb` command's sync) leaves a row
//!   behind its document, which the application's store finds and indexes again ([`stale`]);
//! - `field_index`: one row per indexed field with a value;
//! - `link_index`: each link, looked up from either end;
//! - `search`: FTS5, contentless: it keeps the words' index but not the text, which the documents hold. Measured on
//!   10,000 items like the spike's: 15.3 MB against 21.2 MB with FTS5's own copy, and a search as fast once its
//!   segments are merged (0.34 ms), which a rebuild does. `search_rows` maps its rows to items and fields.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, Transaction, params, params_from_iter};

use crate::query::{Condition, Direction, Edge, Order, Query, Write, WriteCondition};
use crate::{
    DerivedData, Event, EventQuery, Item, ItemId, KindSchema, Result, Scalar, Schema, Value,
};

/// The index's own format: a change to its tables or to what it stores bumps it, and every index is rebuilt.
/// 5 added `item_index.version`; 6, who created each item and who last updated it, and when (SDB-39); 7, an event's
/// group, and `what` renamed `subject` (SDB-47).
const INDEX_FORMAT: u32 = 7;

const TABLES: &str = "
    CREATE TABLE index_meta (key TEXT PRIMARY KEY, value TEXT NOT NULL) STRICT;
    CREATE TABLE item_index (
        id TEXT PRIMARY KEY REFERENCES items (id),
        kind TEXT NOT NULL,
        deleted INTEGER NOT NULL,
        version BLOB NOT NULL,
        created_name TEXT,
        created_email TEXT,
        created_at INTEGER,
        updated_name TEXT,
        updated_email TEXT,
        updated_at INTEGER
    ) STRICT;
    CREATE INDEX item_index_kind ON item_index (kind, deleted, id);
    CREATE INDEX item_index_created ON item_index (created_at);
    CREATE INDEX item_index_updated ON item_index (updated_at);
    CREATE TABLE field_index (
        item TEXT NOT NULL REFERENCES items (id),
        field TEXT NOT NULL,
        value ANY,
        PRIMARY KEY (item, field)
    ) STRICT, WITHOUT ROWID;
    CREATE INDEX field_index_value ON field_index (field, value, item);
    CREATE TABLE link_index (
        item TEXT NOT NULL REFERENCES items (id),
        link TEXT NOT NULL,
        rel TEXT NOT NULL,
        target TEXT NOT NULL,
        PRIMARY KEY (item, link)
    ) STRICT, WITHOUT ROWID;
    CREATE INDEX link_index_target ON link_index (target, rel, item);
    CREATE TABLE search_rows (
        row INTEGER PRIMARY KEY,
        item TEXT NOT NULL REFERENCES items (id),
        field TEXT NOT NULL
    ) STRICT;
    CREATE INDEX search_rows_item ON search_rows (item);
    CREATE VIRTUAL TABLE search USING fts5 (body, content = '', contentless_delete = 1);
    CREATE TABLE events (
        seq INTEGER PRIMARY KEY,
        item TEXT NOT NULL REFERENCES items (id),
        time INTEGER NOT NULL,
        kind TEXT NOT NULL,
        actor TEXT,
        subject TEXT NOT NULL,
        group_name TEXT
    ) STRICT;
    CREATE INDEX events_time ON events (time);
    CREATE INDEX events_item ON events (item, time);
    CREATE INDEX events_kind ON events (kind, time);
    CREATE INDEX events_actor ON events (actor, time);
    CREATE INDEX events_group ON events (group_name, time);
";

const DROP: &str = "
    DROP TABLE IF EXISTS events;
    DROP TABLE IF EXISTS search;
    DROP TABLE IF EXISTS search_rows;
    DROP TABLE IF EXISTS link_index;
    DROP TABLE IF EXISTS field_index;
    DROP TABLE IF EXISTS item_index;
    DROP TABLE IF EXISTS index_meta;
";

fn version(schema: &Schema) -> String {
    format!("{INDEX_FORMAT}\n{}", schema.index_signature())
}

/// Rebuilds the index from the documents when it's missing or was built for another schema; `load` reads an item.
/// Returns the items it indexed again, whose derived data is to be derived again: none when the index was current.
pub(crate) fn ensure(
    tx: &Transaction<'_>,
    schema: &Schema,
    load: impl Fn(&Connection, ItemId) -> Result<Option<Item>>,
) -> Result<Vec<ItemId>> {
    let built: Option<String> = tx
        .query_row(
            "SELECT value FROM index_meta WHERE key = 'version'",
            [],
            |r| r.get(0),
        )
        .ok();
    let wanted = version(schema);
    if built.as_deref() == Some(wanted.as_str()) {
        return Ok(Vec::new());
    }
    tx.execute_batch(DROP)?;
    tx.execute_batch(TABLES)?;
    let rows: Vec<(String, Vec<u8>)> = tx
        .prepare("SELECT id, version FROM items")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut indexed = Vec::new();
    for (key, version) in rows {
        let Ok(id) = key.parse::<ItemId>() else {
            continue;
        };
        if let Some(item) = load(tx, id)? {
            write(tx, &item, schema.get(item.kind()), &version)?;
            indexed.push(id);
        }
    }
    tx.execute("INSERT INTO search (search) VALUES ('optimize')", [])?;
    tx.execute(
        "INSERT INTO index_meta (key, value) VALUES ('version', ?1)",
        [wanted],
    )?;
    Ok(indexed)
}

/// Creates the index's tables, empty and built for no schema, when the file has none: a store that merges without
/// indexing still removes an item's rows when a deletion sets it aside. The application's store builds them.
pub(crate) fn create_missing(tx: &Transaction<'_>) -> Result<()> {
    let present: bool = tx.query_row(
        "SELECT count(*) > 0 FROM sqlite_master WHERE type = 'table' AND name = 'index_meta'",
        [],
        |r| r.get(0),
    )?;
    if !present {
        tx.execute_batch(TABLES)?;
    }
    Ok(())
}

/// The items whose rows weren't read from the document the store now holds: merged by a store that doesn't index, or
/// with none yet. In ID order, each with its document's version as the store keeps it.
pub(crate) fn stale(conn: &Connection) -> Result<Vec<(ItemId, Vec<u8>)>> {
    let mut stmt = conn.prepare(
        "SELECT d.id, d.version FROM items d LEFT JOIN item_index i ON i.id = d.id
         WHERE i.id IS NULL OR i.version != d.version ORDER BY d.id",
    )?;
    let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get(1)?)))?;
    let mut stale = Vec::new();
    for row in rows {
        let (id, version) = row?;
        if let Ok(id) = id.parse() {
            stale.push((id, version));
        }
    }
    Ok(stale)
}

/// Records that the item's rows were read from the document at `version` as well, when they were read from the one at
/// `before`: a trim changes the document's version, not what it holds (design §4.2).
pub(crate) fn carry_version(
    tx: &Transaction<'_>,
    id: ItemId,
    before: &[u8],
    version: &[u8],
) -> Result<()> {
    tx.execute(
        "UPDATE item_index SET version = ?3 WHERE id = ?1 AND version = ?2",
        params![id.to_string(), before, version],
    )?;
    Ok(())
}

/// Replaces the item's rows with what it holds now, read from its document at `version`; `schema` is its kind's,
/// `None` for a kind the application doesn't know, whose items are indexed by kind and links only. Its derived fields
/// go too, until they're derived again. Returns the items it linked to before: a link it lost changes what they derive.
pub(crate) fn write(
    tx: &Transaction<'_>,
    item: &Item,
    schema: Option<&KindSchema>,
    version: &[u8],
) -> Result<Vec<ItemId>> {
    let key = item.id().to_string();
    let former_targets = ids(
        tx,
        "SELECT target FROM link_index WHERE item = ?1",
        vec![SqlValue::Text(key.clone())],
    )?;
    tx.execute(
        "DELETE FROM search WHERE rowid IN (SELECT row FROM search_rows WHERE item = ?1)",
        [&key],
    )?;
    for table in ["search_rows", "link_index", "field_index"] {
        tx.execute(&format!("DELETE FROM {table} WHERE item = ?1"), [&key])?;
    }
    let (created, updated) = (item.created_by(), item.last_updated_by());
    tx.execute(
        "INSERT INTO item_index (id, kind, deleted, version, created_name, created_email, created_at,
             updated_name, updated_email, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
         ON CONFLICT (id) DO UPDATE SET kind = excluded.kind, deleted = excluded.deleted,
             version = excluded.version, created_name = excluded.created_name,
             created_email = excluded.created_email, created_at = excluded.created_at,
             updated_name = excluded.updated_name, updated_email = excluded.updated_email,
             updated_at = excluded.updated_at",
        params![
            key,
            item.kind().as_str(),
            item.is_deleted(),
            version,
            created.map(|a| &a.name),
            created.and_then(|a| a.email.as_ref()),
            item.created_at(),
            updated.map(|a| &a.name),
            updated.and_then(|a| a.email.as_ref()),
            item.last_updated_at(),
        ],
    )?;
    for (link, edge) in item.links() {
        tx.execute(
            "INSERT INTO link_index (item, link, rel, target) VALUES (?1, ?2, ?3, ?4)",
            params![key, link.to_string(), edge.rel, edge.target.to_string()],
        )?;
    }
    let Some(schema) = schema else {
        return Ok(former_targets);
    };
    for (field, value) in item.fields() {
        if schema.is_indexed(field)
            && let Some(value) = indexed_value(value)
        {
            tx.execute(
                "INSERT INTO field_index (item, field, value) VALUES (?1, ?2, ?3)",
                params![key, field, value],
            )?;
        }
        if schema.is_searched(field)
            && let Some(text) = searched_text(value)
            && !text.is_empty()
        {
            tx.execute(
                "INSERT INTO search_rows (item, field) VALUES (?1, ?2)",
                params![key, field],
            )?;
            tx.execute(
                "INSERT INTO search (rowid, body) VALUES (last_insert_rowid(), ?1)",
                [text],
            )?;
        }
    }
    Ok(former_targets)
}

/// Removes every row of the item, its derived fields and events included: for an item set aside (design §3.6).
pub(crate) fn remove(tx: &Transaction<'_>, id: ItemId) -> Result<()> {
    let key = id.to_string();
    tx.execute(
        "DELETE FROM search WHERE rowid IN (SELECT row FROM search_rows WHERE item = ?1)",
        [&key],
    )?;
    for table in ["search_rows", "link_index", "field_index", "events"] {
        tx.execute(&format!("DELETE FROM {table} WHERE item = ?1"), [&key])?;
    }
    tx.execute("DELETE FROM item_index WHERE id = ?1", [&key])?;
    Ok(())
}

/// Replaces the item's derived fields and events with `derived`'s: only the fields its kind declares.
pub(crate) fn write_derived(
    tx: &Transaction<'_>,
    id: ItemId,
    schema: Option<&KindSchema>,
    derived: &DerivedData,
) -> Result<()> {
    let key = id.to_string();
    tx.execute("DELETE FROM events WHERE item = ?1", [&key])?;
    if let Some(schema) = schema {
        // Every derived field goes first: one the item no longer derives (an item derived again as a neighbor, not
        // written) has no value from now on
        let mut delete =
            tx.prepare_cached("DELETE FROM field_index WHERE item = ?1 AND field = ?2")?;
        for field in schema.derived.iter().filter(|f| schema.is_derived(f)) {
            delete.execute(params![key, field])?;
        }
        let mut insert =
            tx.prepare_cached("INSERT INTO field_index (item, field, value) VALUES (?1, ?2, ?3)")?;
        for (field, value) in &derived.fields {
            if schema.is_derived(field)
                && let Some(value) = scalar_value(value)
            {
                insert.execute(params![key, field, value])?;
            }
        }
    }
    let mut insert = tx.prepare_cached(
        "INSERT INTO events (item, time, kind, actor, subject, group_name) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
    )?;
    for event in &derived.events {
        insert.execute(params![
            key,
            event.time,
            event.kind,
            event.actor,
            event.subject,
            event.group
        ])?;
    }
    Ok(())
}

/// The item's derived fields its kind declares, as the index holds them.
pub(crate) fn derived_fields(
    conn: &Connection,
    id: ItemId,
    schema: &KindSchema,
) -> Result<BTreeMap<String, Scalar>> {
    let mut stmt = conn.prepare_cached("SELECT field, value FROM field_index WHERE item = ?1")?;
    let rows = stmt.query_map([id.to_string()], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, SqlValue>(1)?))
    })?;
    let mut fields = BTreeMap::new();
    for row in rows {
        let (field, value) = row?;
        if schema.is_derived(&field) {
            let scalar = match value {
                SqlValue::Null | SqlValue::Blob(_) => Scalar::Null,
                SqlValue::Integer(i) => Scalar::Int(i),
                SqlValue::Real(f) => Scalar::Float(f),
                SqlValue::Text(s) => Scalar::String(s),
            };
            fields.insert(field, scalar);
        }
    }
    Ok(fields)
}

/// The conditions of an event query, as SQL and its arguments.
fn event_conditions(query: &EventQuery) -> (String, Vec<SqlValue>) {
    let mut wheres = Vec::new();
    let mut args = Vec::new();
    if let Some(from) = query.from {
        wheres.push("time >= ?".to_owned());
        args.push(SqlValue::Integer(from));
    }
    if let Some(until) = query.until {
        wheres.push("time < ?".to_owned());
        args.push(SqlValue::Integer(until));
    }
    if !query.kinds.is_empty() {
        wheres.push(format!(
            "kind IN ({})",
            vec!["?"; query.kinds.len()].join(", ")
        ));
        args.extend(query.kinds.iter().cloned().map(SqlValue::Text));
    }
    if let Some(item) = query.item {
        wheres.push("item = ?".to_owned());
        args.push(SqlValue::Text(item.to_string()));
    }
    if let Some(actor) = &query.actor {
        wheres.push("actor = ?".to_owned());
        args.push(SqlValue::Text(actor.clone()));
    }
    if let Some(group) = &query.group {
        wheres.push("group_name = ?".to_owned());
        args.push(SqlValue::Text(group.clone()));
    }
    let sql = if wheres.is_empty() {
        String::new()
    } else {
        format!(" WHERE {}", wheres.join(" AND "))
    };
    (sql, args)
}

fn events_statement(query: &EventQuery) -> (String, Vec<SqlValue>) {
    let (wheres, args) = event_conditions(query);
    let sql = format!(
        "SELECT item, time, kind, actor, subject, group_name FROM events{wheres} ORDER BY time, item, seq"
    );
    (sql, args)
}

pub(crate) fn events(conn: &Connection, query: &EventQuery) -> Result<Vec<(ItemId, Event)>> {
    let (sql, args) = events_statement(query);
    let mut stmt = conn.prepare_cached(&sql)?;
    let rows = stmt.query_map(params_from_iter(args), |r| {
        Ok((
            r.get::<_, String>(0)?,
            Event {
                time: r.get(1)?,
                kind: r.get(2)?,
                actor: r.get(3)?,
                subject: r.get(4)?,
                group: r.get(5)?,
            },
        ))
    })?;
    let mut events = Vec::new();
    for row in rows {
        let (item, event) = row?;
        if let Ok(item) = item.parse() {
            events.push((item, event));
        }
    }
    Ok(events)
}

/// The start of a time's bucket, the multiple of the width ?1 at or below it, for negative times too. Nothing in it
/// overflows where that start is an `i64`: a remainder is never added to the width. A bucket that would start before
/// the earliest `i64` (a time near it, a width past half the range) starts there: SQLite's overflow gives a REAL, which
/// `CAST` brings back to the earliest integer.
const BUCKET: &str =
    "CAST(CASE WHEN time % ?1 < 0 THEN time - time % ?1 - ?1 ELSE time - time % ?1 END AS INTEGER)";

/// The width [`BUCKET`] reads, ahead of the conditions' arguments. SQLite numbers each bare `?` of the conditions one
/// past the largest before it, so they are ?2, ?3, …
fn with_bucket_args(width: i64, mut args: Vec<SqlValue>) -> Vec<SqlValue> {
    args.insert(0, SqlValue::Integer(width));
    args
}

/// How many events fall in each bucket of `width`: buckets start at multiples of `width`, and only those with events
/// are given, in time order.
fn event_counts_statement(query: &EventQuery, width: i64) -> (String, Vec<SqlValue>) {
    let (wheres, args) = event_conditions(query);
    let sql = format!(
        "SELECT {BUCKET} AS bucket, count(*) FROM events{wheres} GROUP BY bucket ORDER BY bucket"
    );
    (sql, with_bucket_args(width, args))
}

pub(crate) fn event_counts(
    conn: &Connection,
    query: &EventQuery,
    width: i64,
) -> Result<Vec<(i64, u64)>> {
    let (sql, args) = event_counts_statement(query, width);
    let mut stmt = conn.prepare_cached(&sql)?;
    let rows = stmt.query_map(params_from_iter(args), |r| {
        Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))
    })?;
    let mut counts = Vec::new();
    for row in rows {
        let (bucket, count) = row?;
        counts.push((bucket, u64::try_from(count).unwrap_or(0)));
    }
    Ok(counts)
}

/// [`event_counts_statement`] for each group: the events with none are left out, and the rows are in group order,
/// then time order.
fn event_counts_by_group_statement(query: &EventQuery, width: i64) -> (String, Vec<SqlValue>) {
    let (wheres, args) = event_conditions(query);
    let grouped = if wheres.is_empty() {
        " WHERE group_name IS NOT NULL".to_owned()
    } else {
        format!("{wheres} AND group_name IS NOT NULL")
    };
    let sql = format!(
        "SELECT group_name, {BUCKET} AS bucket, count(*) FROM events{grouped}
         GROUP BY group_name, bucket ORDER BY group_name, bucket"
    );
    (sql, with_bucket_args(width, args))
}

pub(crate) fn event_counts_by_group(
    conn: &Connection,
    query: &EventQuery,
    width: i64,
) -> Result<Vec<(String, i64, u64)>> {
    let (sql, args) = event_counts_by_group_statement(query, width);
    let mut stmt = conn.prepare_cached(&sql)?;
    let rows = stmt.query_map(params_from_iter(args), |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, i64>(1)?,
            r.get::<_, i64>(2)?,
        ))
    })?;
    let mut counts = Vec::new();
    for row in rows {
        let (group, bucket, count) = row?;
        counts.push((group, bucket, u64::try_from(count).unwrap_or(0)));
    }
    Ok(counts)
}

fn indexed_value(value: &Value) -> Option<SqlValue> {
    match value {
        Value::Scalar(scalar) => scalar_value(scalar),
        Value::Counter(n) => Some(SqlValue::Real(*n)),
        Value::Text(_) | Value::List(_) => None,
    }
}

fn scalar_value(scalar: &Scalar) -> Option<SqlValue> {
    Some(match scalar {
        Scalar::Null => SqlValue::Null,
        Scalar::Bool(b) => SqlValue::Integer(i64::from(*b)),
        Scalar::Int(i) => SqlValue::Integer(*i),
        Scalar::Float(f) => SqlValue::Real(*f),
        Scalar::String(s) => SqlValue::Text(s.clone()),
        Scalar::List(_) | Scalar::Map(_) => return None,
    })
}

fn searched_text(value: &Value) -> Option<&str> {
    match value {
        Value::Text(text) | Value::Scalar(Scalar::String(text)) => Some(text),
        _ => None,
    }
}

/// Each condition is a set of items read from `field_index_value` alone, the sets are intersected, and only then
/// joined with `item_index` for the kind and the tombstone: driven from the kind instead, a query probes every item of
/// the kind (measured: 2.2 ms against well under one for 10,000 items).
pub(crate) fn query(conn: &Connection, query: &Query) -> Result<Vec<ItemId>> {
    match query_statement(query) {
        Some((sql, args)) => ids(conn, &sql, args),
        None => Ok(Vec::new()),
    }
}

/// The SQL of a query and its arguments; `None` when a condition can't match anything (only values that aren't
/// indexed).
fn query_statement(query: &Query) -> Option<(String, Vec<SqlValue>)> {
    let mut sql = String::from("SELECT i.id FROM item_index i");
    let mut args: Vec<SqlValue> = Vec::new();
    let mut wheres: Vec<String> = Vec::new();
    let mut sets: Vec<String> = Vec::new();
    for (field, condition) in &query.conditions {
        let values: Vec<SqlValue> = match condition {
            Condition::Eq(value) => vec![value],
            Condition::In(values) => values.iter().collect(),
        }
        .into_iter()
        .filter_map(scalar_value)
        .collect();
        if values.is_empty() {
            return None;
        }
        // Null never equals anything in SQL: a condition on null matches a field indexed as null
        let (nulls, others): (Vec<_>, Vec<_>) = values
            .into_iter()
            .partition(|v| matches!(v, SqlValue::Null));
        args.push(SqlValue::Text(field.clone()));
        let mut matches = Vec::new();
        if !others.is_empty() {
            matches.push(format!("value IN ({})", vec!["?"; others.len()].join(", ")));
        }
        if !nulls.is_empty() {
            matches.push("value IS NULL".to_owned());
        }
        sets.push(format!(
            "SELECT item FROM field_index WHERE field = ? AND ({})",
            matches.join(" OR ")
        ));
        args.extend(others);
    }
    if !sets.is_empty() {
        wheres.push(format!("i.id IN ({})", sets.join(" INTERSECT ")));
    }
    if let Some(kind) = &query.kind {
        wheres.push("i.kind = ?".into());
        args.push(SqlValue::Text(kind.as_str().to_owned()));
    }
    for (write, condition) in &query.writes {
        let column = match write {
            Write::Creation => "created",
            Write::LastUpdate => "updated",
        };
        match condition {
            WriteCondition::By(who) => {
                wheres.push(format!("(i.{column}_email = ? OR i.{column}_name = ?)"));
                args.push(SqlValue::Text(who.clone()));
                args.push(SqlValue::Text(who.clone()));
            }
            WriteCondition::Between(start, end) => {
                wheres.push(format!("i.{column}_at >= ? AND i.{column}_at < ?"));
                args.push(SqlValue::Integer(*start));
                args.push(SqlValue::Integer(*end));
            }
        }
    }
    if !query.with_deleted {
        wheres.push("i.deleted = 0".into());
    }
    if !wheres.is_empty() {
        sql.push_str(" WHERE ");
        sql.push_str(&wheres.join(" AND "));
    }
    sql.push_str(match query.order {
        Order::Id => " ORDER BY i.id",
        Order::Creation => " ORDER BY i.created_at IS NULL, i.created_at, i.id",
        Order::CreationNewestFirst => {
            " ORDER BY i.created_at IS NULL, i.created_at DESC, i.id DESC"
        }
        Order::LastUpdate => " ORDER BY i.updated_at IS NULL, i.updated_at, i.id",
        Order::LastUpdateNewestFirst => {
            " ORDER BY i.updated_at IS NULL, i.updated_at DESC, i.id DESC"
        }
    });
    if let Some(limit) = query.limit {
        let _ = write!(sql, " LIMIT {limit}");
    }
    Some((sql, args))
}

pub(crate) fn links_of(
    conn: &Connection,
    id: ItemId,
    rel: Option<&str>,
    direction: Direction,
) -> Result<Vec<Edge>> {
    let (sql, args) = links_statement(id, rel, direction);
    let mut stmt = conn.prepare_cached(&sql)?;
    let rows = stmt.query_map(params_from_iter(args), |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
        ))
    })?;
    let mut edges = Vec::new();
    for row in rows {
        let (link, rel, from, to) = row?;
        if let (Ok(link), Ok(from), Ok(to)) = (link.parse(), from.parse(), to.parse()) {
            edges.push(Edge {
                link,
                rel,
                from,
                to,
            });
        }
    }
    Ok(edges)
}

fn links_statement(id: ItemId, rel: Option<&str>, direction: Direction) -> (String, Vec<SqlValue>) {
    let end = match direction {
        Direction::Outgoing => "item",
        Direction::Incoming => "target",
    };
    let mut sql = format!("SELECT link, rel, item, target FROM link_index WHERE {end} = ?1");
    let mut args = vec![SqlValue::Text(id.to_string())];
    if let Some(rel) = rel {
        sql.push_str(" AND rel = ?2");
        args.push(SqlValue::Text(rel.to_owned()));
    }
    sql.push_str(" ORDER BY item, link");
    (sql, args)
}

/// Items whose searched fields match `fts`, an FTS5 query, best match first; items with the tombstone left out.
pub(crate) fn search(conn: &Connection, fts: &str, limit: u32) -> Result<Vec<ItemId>> {
    let (sql, args) = search_statement(fts, limit);
    ids(conn, &sql, args)
}

fn search_statement(fts: &str, limit: u32) -> (String, Vec<SqlValue>) {
    let sql = format!(
        "SELECT r.item FROM search s
         JOIN search_rows r ON r.row = s.rowid
         JOIN item_index i ON i.id = r.item
         WHERE search MATCH ?1 AND i.deleted = 0
         GROUP BY r.item
         ORDER BY min(s.rank), r.item
         LIMIT {limit}"
    );
    (sql, vec![SqlValue::Text(fts.to_owned())])
}

#[cfg(test)]
mod plan_tests;
#[cfg(test)]
mod tests;

fn ids(conn: &Connection, sql: &str, args: Vec<SqlValue>) -> Result<Vec<ItemId>> {
    let mut stmt = conn.prepare_cached(sql)?;
    let rows = stmt.query_map(params_from_iter(args), |r| r.get::<_, String>(0))?;
    let mut ids = Vec::new();
    for row in rows {
        if let Ok(id) = row?.parse() {
            ids.push(id);
        }
    }
    Ok(ids)
}
