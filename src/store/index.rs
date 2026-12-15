//! The index (design §2.4): derived from the documents, never synced, and rebuilt from them whenever it's missing or
//! was built for another schema's indexed and searched fields.
//!
//! - `item_index`: each item's kind and tombstone;
//! - `field_index`: one row per indexed field with a value;
//! - `link_index`: each link, looked up from either end;
//! - `search`: FTS5, contentless: it keeps the words' index but not the text, which the documents hold. Measured on
//!   10,000 items like the spike's: 15.3 MB against 21.2 MB with FTS5's own copy, and a search as fast once its
//!   segments are merged (0.34 ms), which a rebuild does. `search_rows` maps its rows to items and fields.

use std::fmt::Write as _;

use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, Transaction, params, params_from_iter};

use crate::query::{Condition, Direction, Edge, Query};
use crate::{Item, ItemId, KindSchema, Result, Scalar, Schema, Value};

/// The index's own format: a change to its tables or to what it stores bumps it, and every index is rebuilt.
const INDEX_FORMAT: u32 = 1;

const TABLES: &str = "
    CREATE TABLE index_meta (key TEXT PRIMARY KEY, value TEXT NOT NULL) STRICT;
    CREATE TABLE item_index (
        id TEXT PRIMARY KEY REFERENCES items (id),
        kind TEXT NOT NULL,
        deleted INTEGER NOT NULL
    ) STRICT;
    CREATE INDEX item_index_kind ON item_index (kind, deleted, id);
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
";

const DROP: &str = "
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
pub(crate) fn ensure(
    tx: &Transaction<'_>,
    schema: &Schema,
    load: impl Fn(&Connection, ItemId) -> Result<Option<Item>>,
) -> Result<()> {
    let built: Option<String> = tx
        .query_row(
            "SELECT value FROM index_meta WHERE key = 'version'",
            [],
            |r| r.get(0),
        )
        .ok();
    let wanted = version(schema);
    if built.as_deref() == Some(wanted.as_str()) {
        return Ok(());
    }
    tx.execute_batch(DROP)?;
    tx.execute_batch(TABLES)?;
    let ids: Vec<String> = tx
        .prepare("SELECT id FROM items")?
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    for id in ids {
        let Ok(id) = id.parse::<ItemId>() else {
            continue;
        };
        if let Some(item) = load(tx, id)? {
            write(tx, &item, schema.get(item.kind()))?;
        }
    }
    tx.execute("INSERT INTO search (search) VALUES ('optimize')", [])?;
    tx.execute(
        "INSERT INTO index_meta (key, value) VALUES ('version', ?1)",
        [wanted],
    )?;
    Ok(())
}

/// Replaces the item's rows with what it holds now; `schema` is its kind's, `None` for a kind the application
/// doesn't know, whose items are indexed by kind and links only.
pub(crate) fn write(tx: &Transaction<'_>, item: &Item, schema: Option<&KindSchema>) -> Result<()> {
    let key = item.id().to_string();
    tx.execute(
        "DELETE FROM search WHERE rowid IN (SELECT row FROM search_rows WHERE item = ?1)",
        [&key],
    )?;
    for table in ["search_rows", "link_index", "field_index"] {
        tx.execute(&format!("DELETE FROM {table} WHERE item = ?1"), [&key])?;
    }
    tx.execute(
        "INSERT INTO item_index (id, kind, deleted) VALUES (?1, ?2, ?3)
         ON CONFLICT (id) DO UPDATE SET kind = excluded.kind, deleted = excluded.deleted",
        params![key, item.kind().as_str(), item.is_deleted()],
    )?;
    for (link, edge) in item.links() {
        tx.execute(
            "INSERT INTO link_index (item, link, rel, target) VALUES (?1, ?2, ?3, ?4)",
            params![key, link.to_string(), edge.rel, edge.target.to_string()],
        )?;
    }
    let Some(schema) = schema else {
        return Ok(());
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
    Ok(())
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
            return Ok(Vec::new());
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
    if !query.with_deleted {
        wheres.push("i.deleted = 0".into());
    }
    if !wheres.is_empty() {
        sql.push_str(" WHERE ");
        sql.push_str(&wheres.join(" AND "));
    }
    sql.push_str(" ORDER BY i.id");
    if let Some(limit) = query.limit {
        let _ = write!(sql, " LIMIT {limit}");
    }
    ids(conn, &sql, args)
}

pub(crate) fn links_of(
    conn: &Connection,
    id: ItemId,
    rel: Option<&str>,
    direction: Direction,
) -> Result<Vec<Edge>> {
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

/// Items whose searched fields match `fts`, an FTS5 query, best match first; items with the tombstone left out.
pub(crate) fn search(conn: &Connection, fts: &str, limit: u32) -> Result<Vec<ItemId>> {
    let sql = format!(
        "SELECT r.item FROM search s
         JOIN search_rows r ON r.row = s.rowid
         JOIN item_index i ON i.id = r.item
         WHERE search MATCH ?1 AND i.deleted = 0
         GROUP BY r.item
         ORDER BY min(s.rank), r.item
         LIMIT {limit}"
    );
    ids(conn, &sql, vec![SqlValue::Text(fts.to_owned())])
}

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
