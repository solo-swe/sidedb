//! The index (design §2.4): derived from the documents, never synced, and rebuilt from them whenever it's missing or
//! was built for another schema's indexed and searched fields.
//!
//! - `item_index`: each item's kind and tombstone, as the schema's version reads them (ADR-004), and the version of its
//!   document they were read from;
//! - `fields_<n>`: a table per kind with indexed or derived fields, a row per item and a column per field, each with an
//!   SQLite index (ADR-011). `field_columns` says which column has which field: names come with the schema, from
//!   anywhere, so none is written into SQL. It is read for each statement, never worked out from a handle's own schema:
//!   another handle on this file may have rebuilt the index at another version;
//!   `declared_indexes` has the keys of each index over several fields the schema declares (`table_list`);
//! - `element_index`: a row per different element of an indexed list;
//! - `link_index`: each link, looked up from either end;
//! - `search`: FTS5, contentless: it keeps the words' index but not the text, which the documents hold. Measured on
//!   10,000 items like the spike's: 15.3 MB against 21.2 MB with FTS5's own copy, and a search as fast once its
//!   segments are merged (0.34 ms), which a rebuild does. `search_rows` maps its rows to items and fields;
//! - `clash_index` and `clash_sides`: each unsettled clash found in a document's history (ADR-010), and the writes it is
//!   between. A deleted item keeps its rows, which no list gives.

mod table_list;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::num::NonZeroU32;

use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, OptionalExtension, Transaction, params, params_from_iter};

use super::run;
use crate::expression::PartValue;
use crate::page::{EventPlace, IndexValue, SortPlace};
use crate::query::{
    ClashQuery, CountQuery, Direction, Edge, Order, Query, SearchQuery, Write, WriteCondition,
};
use crate::schema::{Combination, Schema};
use crate::store::index_plan::events::{EventStart, with_one_start};
use crate::store::index_plan::layout::{FieldColumn, KeyColumn, KindTable};
use crate::store::index_plan::list::{ColumnCondition, reads_a_kinds_table};
use crate::store::index_plan::section::{Section, counted_sections, listed_sections};
use crate::store::index_plan::values::{FieldEntry, derived_value, searched_texts};
use crate::store::loro_document::LoroVersion;
use crate::store::storage::{AggregateKey, EventRow};
use crate::{
    Author, Clash, ClashId, ClashSide, DerivedData, Error, Event, EventQuery, Item, ItemId, Kind,
    KindSchema, Result, Scalar,
};

/// The index's own format: a change to its tables or to what it stores bumps it, and every index is rebuilt.
/// 5 added `item_index.version`; 6, who created each item and who last updated it, and when (SDB-39); 7, an event's
/// group, and `what` renamed `subject` (SDB-47); 8, aggregates' parts (ADR-008); 9, a kind's items by time (ADR-009);
/// 10, the text of searched lists (SDB-71); 11, the unsettled clashes (ADR-010); 12, a kind's fields in one row per item,
/// and lists' elements (ADR-011).
const INDEX_FORMAT: u32 = 12;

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
    CREATE INDEX item_index_kind_created ON item_index (kind, deleted, created_at, id);
    CREATE INDEX item_index_kind_updated ON item_index (kind, deleted, updated_at, id);
    CREATE INDEX item_index_created ON item_index (created_at);
    CREATE INDEX item_index_updated ON item_index (updated_at);
    CREATE TABLE field_columns (
        kind TEXT NOT NULL,
        field TEXT NOT NULL,
        table_number INTEGER NOT NULL,
        column_number INTEGER NOT NULL,
        list INTEGER NOT NULL,
        PRIMARY KEY (kind, field)
    ) STRICT, WITHOUT ROWID;
    CREATE INDEX field_columns_field ON field_columns (field);
    CREATE TABLE declared_indexes (
        table_number INTEGER NOT NULL,
        index_number INTEGER NOT NULL,
        keys TEXT NOT NULL,
        PRIMARY KEY (table_number, index_number)
    ) STRICT, WITHOUT ROWID;
    CREATE TABLE element_index (
        table_number INTEGER NOT NULL,
        column_number INTEGER NOT NULL,
        deleted INTEGER NOT NULL,
        value ANY NOT NULL,
        item TEXT NOT NULL REFERENCES items (id),
        PRIMARY KEY (table_number, column_number, deleted, value, item)
    ) STRICT, WITHOUT ROWID;
    CREATE INDEX element_index_item ON element_index (item);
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
    CREATE TABLE aggregate_parts (
        target TEXT NOT NULL,
        kind TEXT NOT NULL,
        aggregate TEXT NOT NULL,
        item TEXT NOT NULL REFERENCES items (id),
        value ANY NOT NULL,
        PRIMARY KEY (target, kind, aggregate, item)
    ) STRICT, WITHOUT ROWID;
    CREATE INDEX aggregate_parts_item ON aggregate_parts (item);
    CREATE TABLE clash_index (
        item TEXT NOT NULL REFERENCES items (id),
        field TEXT NOT NULL,
        kept BLOB,
        PRIMARY KEY (item, field)
    ) STRICT, WITHOUT ROWID;
    CREATE TABLE clash_sides (
        item TEXT NOT NULL REFERENCES items (id),
        field TEXT NOT NULL,
        nth INTEGER NOT NULL,
        value BLOB,
        revision TEXT NOT NULL,
        author_name TEXT,
        author_email TEXT,
        time INTEGER,
        PRIMARY KEY (item, field, nth)
    ) STRICT, WITHOUT ROWID;
";

const DROP: &str = "
    DROP TABLE IF EXISTS clash_sides;
    DROP TABLE IF EXISTS clash_index;
    DROP TABLE IF EXISTS aggregate_parts;
    DROP TABLE IF EXISTS events;
    DROP TABLE IF EXISTS search;
    DROP TABLE IF EXISTS search_rows;
    DROP TABLE IF EXISTS link_index;
    DROP TABLE IF EXISTS element_index;
    DROP TABLE IF EXISTS declared_indexes;
    DROP TABLE IF EXISTS field_columns;
    DROP TABLE IF EXISTS field_index;
    DROP TABLE IF EXISTS item_index;
    DROP TABLE IF EXISTS index_meta;
";

/// A statement the index runs: its SQL and its arguments.
type Statement = (String, Vec<SqlValue>);

fn placeholders(count: usize) -> String {
    vec!["?"; count].join(", ")
}

/// An empty blob, which no scalar is, marks a list or a map.
fn sql_value(value: IndexValue) -> SqlValue {
    match value {
        IndexValue::Nothing => SqlValue::Null,
        IndexValue::Integer(n) => SqlValue::Integer(n),
        IndexValue::Real(bits) => SqlValue::Real(f64::from_bits(bits)),
        IndexValue::Text(text) => SqlValue::Text(text),
        IndexValue::Compound => SqlValue::Blob(Vec::new()),
    }
}

fn sql_values(values: &[IndexValue]) -> impl Iterator<Item = SqlValue> {
    values.iter().cloned().map(sql_value)
}

fn index_value(value: SqlValue) -> IndexValue {
    match value {
        SqlValue::Null => IndexValue::Nothing,
        SqlValue::Integer(n) => IndexValue::Integer(n),
        SqlValue::Real(n) => IndexValue::Real(n.to_bits()),
        SqlValue::Text(text) => IndexValue::Text(text),
        SqlValue::Blob(_) => IndexValue::Compound,
    }
}

/// Creates each kind's table with its indexes, and says in `field_columns` and `declared_indexes` what they hold.
fn create_field_tables(tx: &Transaction<'_>, schema: &Schema) -> Result<()> {
    for (table, (kind, kind_schema)) in (0_i64..).zip(schema.tables()) {
        let layout = KindTable::of(table, kind_schema);
        let columns: String = (0..layout.columns.len()).fold(String::new(), |mut sql, n| {
            let _ = write!(sql, ", c{n} ANY");
            sql
        });
        tx.execute_batch(&format!(
            "CREATE TABLE fields_{table} (
                 item TEXT PRIMARY KEY REFERENCES items (id), deleted INTEGER NOT NULL{columns}
             ) STRICT, WITHOUT ROWID;"
        ))?;
        for (field, FieldColumn { column, list, .. }) in &layout.columns {
            tx.execute_batch(&format!(
                "CREATE INDEX fields_{table}_c{column} ON fields_{table} (deleted, c{column}, item);"
            ))?;
            tx.prepare_cached(
                "INSERT INTO field_columns (kind, field, table_number, column_number, list)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
            )?
            .execute(params![kind.as_str(), field, table, column, list])?;
        }
        for index in &layout.indexes {
            let number = index.number;
            let terms = table_list::key_terms(&index.keys);
            tx.execute_batch(&format!(
                "CREATE INDEX fields_{table}_i{number} ON fields_{table} (deleted, {terms}item);"
            ))?;
            tx.prepare_cached(
                "INSERT INTO declared_indexes (table_number, index_number, keys) VALUES (?1, ?2, ?3)",
            )?
            .execute(params![table, number, KeyColumn::written(&index.keys)])?;
        }
    }
    Ok(())
}

fn drop_tables(tx: &Transaction<'_>) -> Result<()> {
    let tables: Vec<String> = tx
        .prepare(
            "SELECT name FROM sqlite_master WHERE type = 'table' AND name GLOB 'fields_[0-9]*'",
        )?
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    for table in tables {
        tx.execute_batch(&format!("DROP TABLE {table};"))?;
    }
    Ok(tx.execute_batch(DROP)?)
}

/// The columns of the kind's table, in their order, each with its field; none for a kind with no table.
pub(super) fn columns_of_kind(
    conn: &Connection,
    kind: &Kind,
) -> Result<Vec<(String, FieldColumn)>> {
    let mut stmt = conn.prepare_cached(
        "SELECT field, table_number, column_number, list FROM field_columns WHERE kind = ?1 ORDER BY column_number",
    )?;
    let rows = stmt.query_map([kind.as_str()], |r| {
        let column = FieldColumn {
            table: r.get(1)?,
            column: r.get(2)?,
            list: r.get(3)?,
        };
        Ok((r.get(0)?, column))
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// The columns that hold `field`: the kind's, or each kind's that has it. None when it isn't indexed.
fn columns_of_field(
    conn: &Connection,
    kind: Option<&Kind>,
    field: &str,
) -> Result<Vec<FieldColumn>> {
    let mut stmt = conn.prepare_cached(
        "SELECT table_number, column_number, list FROM field_columns WHERE field = ?1 AND (?2 IS NULL OR kind = ?2)",
    )?;
    let rows = stmt.query_map(params![field, kind.map(Kind::as_str)], |r| {
        Ok(FieldColumn {
            table: r.get(0)?,
            column: r.get(1)?,
            list: r.get(2)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Replaces the item's row in its kind's table, its derived fields without a value until they're derived again, and
/// its lists' elements.
fn write_fields(tx: &Transaction<'_>, key: &str, item: &Item, schema: &KindSchema) -> Result<()> {
    tx.prepare_cached("DELETE FROM element_index WHERE item = ?1")?
        .execute([key])?;
    let columns = columns_of_kind(tx, item.kind())?;
    let Some((_, FieldColumn { table, .. })) = columns.first() else {
        return Ok(());
    };
    let mut row = vec![
        SqlValue::Text(key.to_owned()),
        SqlValue::Integer(item.is_deleted().into()),
    ];
    let (mut names, mut updates) = (String::new(), String::new());
    for (field, FieldColumn { table, column, .. }) in &columns {
        let entry = FieldEntry::of(item, schema, field);
        for element in entry.elements {
            let element = sql_value(element);
            tx.prepare_cached(
                "INSERT OR IGNORE INTO element_index (table_number, column_number, deleted, value, item)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
            )?
            .execute(params![table, column, item.is_deleted(), element, key])?;
        }
        row.push(sql_value(entry.column));
        let _ = write!(names, ", c{column}");
        let _ = write!(updates, ", c{column} = excluded.c{column}");
    }
    let values = placeholders(row.len());
    tx.prepare_cached(&format!(
        "INSERT INTO fields_{table} (item, deleted{names}) VALUES ({values})
         ON CONFLICT (item) DO UPDATE SET deleted = excluded.deleted{updates}"
    ))?
    .execute(params_from_iter(row))?;
    Ok(())
}

/// The version of an index built for `schema`.
pub(super) fn version(schema: &Schema) -> String {
    format!("{INDEX_FORMAT}\n{}", schema.index_signature())
}

/// The version of the index there is, `None` when there's none, or none that was finished.
pub(super) fn built_for(conn: &Connection) -> Option<String> {
    conn.query_row(
        "SELECT value FROM index_meta WHERE key = 'version'",
        [],
        |r| r.get(0),
    )
    .ok()
}

/// Drops the index there is, and makes an empty one for `schema`.
pub(super) fn reset(tx: &Transaction<'_>, schema: &Schema) -> Result<()> {
    drop_tables(tx)?;
    tx.execute_batch(TABLES)?;
    create_field_tables(tx, schema)
}

/// Merges the search's segments, and records the schema the index is built for.
pub(super) fn finish(tx: &Transaction<'_>, schema: &Schema) -> Result<()> {
    tx.execute("INSERT INTO search (search) VALUES ('optimize')", [])?;
    tx.execute(
        "INSERT INTO index_meta (key, value) VALUES ('version', ?1)",
        [version(schema)],
    )?;
    Ok(())
}

/// Records that the item's rows were read from the document at `version` as well, when they were read from the one at
/// `before`: a trim changes the document's version, not what it holds (design §4.2).
pub(super) fn carry_version(
    tx: &Transaction<'_>,
    id: ItemId,
    before: &LoroVersion,
    version: &LoroVersion,
) -> Result<()> {
    tx.execute(
        "UPDATE item_index SET version = ?3 WHERE id = ?1 AND version = ?2",
        params![id.to_string(), before.as_bytes(), version.as_bytes()],
    )?;
    Ok(())
}

/// Replaces the item's rows with what it holds now, read from its document at `version`; `schema` is its kind's,
/// `None` for a kind the application doesn't know, whose items are indexed by kind and links only. Its derived fields
/// go too, until they're derived again. Returns the items it linked to before and links to no more: a link it lost
/// changes what they derive. One it still links to is its neighbor, and sees the write as its other neighbors do.
pub(super) fn write(
    tx: &Transaction<'_>,
    item: &Item,
    schema: Option<&KindSchema>,
    version: &LoroVersion,
) -> Result<Vec<ItemId>> {
    let key = item.id().to_string();
    let mut former_targets = ids(
        tx,
        "SELECT target FROM link_index WHERE item = ?1",
        vec![SqlValue::Text(key.clone())],
    )?;
    former_targets.retain(|target| !item.links().any(|(_, link)| link.target == *target));
    run(
        tx,
        "DELETE FROM search WHERE rowid IN (SELECT row FROM search_rows WHERE item = ?1)",
        [&key],
    )?;
    for table in ["search_rows", "link_index"] {
        run(tx, &format!("DELETE FROM {table} WHERE item = ?1"), [&key])?;
    }
    let (created, updated) = (item.created_by(), item.last_updated_by());
    run(
        tx,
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
            version.as_bytes(),
            created.map(|a| &a.name),
            created.and_then(|a| a.email.as_ref()),
            item.created_at(),
            updated.map(|a| &a.name),
            updated.and_then(|a| a.email.as_ref()),
            item.last_updated_at(),
        ],
    )?;
    for (link, edge) in item.links() {
        run(
            tx,
            "INSERT INTO link_index (item, link, rel, target) VALUES (?1, ?2, ?3, ?4)",
            params![key, link.to_string(), edge.rel, edge.target.to_string()],
        )?;
    }
    let Some(schema) = schema else {
        return Ok(former_targets);
    };
    write_fields(tx, &key, item, schema)?;
    for (field, text) in searched_texts(item, schema) {
        run(
            tx,
            "INSERT INTO search_rows (item, field) VALUES (?1, ?2)",
            params![key, field],
        )?;
        run(
            tx,
            "INSERT INTO search (rowid, body) VALUES (last_insert_rowid(), ?1)",
            [text],
        )?;
    }
    Ok(former_targets)
}

/// Replaces the item's clashes with `clashes`.
pub(super) fn write_clashes(tx: &Transaction<'_>, id: ItemId, clashes: &[Clash]) -> Result<()> {
    let key = id.to_string();
    for table in ["clash_sides", "clash_index"] {
        tx.prepare_cached(&format!("DELETE FROM {table} WHERE item = ?1"))?
            .execute([&key])?;
    }
    let encoded = |value: &Option<Scalar>| value.as_ref().map(Scalar::encode);
    for clash in clashes {
        tx.prepare_cached("INSERT INTO clash_index (item, field, kept) VALUES (?1, ?2, ?3)")?
            .execute(params![key, clash.field, encoded(&clash.kept)])?;
        let mut insert = tx.prepare_cached(
            "INSERT INTO clash_sides (item, field, nth, value, revision, author_name, author_email, time)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        )?;
        for (nth, side) in (0_i64..).zip(&clash.sides) {
            insert.execute(params![
                key,
                clash.field,
                nth,
                encoded(&side.value),
                side.revision.to_string(),
                side.author.as_ref().map(|author| &author.name),
                side.author.as_ref().and_then(|a| a.email.as_ref()),
                side.time
            ])?;
        }
    }
    Ok(())
}

/// Whether the index holds a clash of the item, also a deleted one.
pub(super) fn has_clashes(conn: &Connection, id: ItemId) -> Result<bool> {
    Ok(conn
        .prepare_cached("SELECT EXISTS (SELECT 1 FROM clash_index WHERE item = ?1)")?
        .query_row([id.to_string()], |r| r.get(0))?)
}

fn clashes_statement(
    query: &ClashQuery,
    after: Option<(ItemId, &str)>,
    limit: Option<u64>,
) -> (String, Vec<SqlValue>) {
    // CROSS JOIN: the few clashes are read first, in the list's order, and each one's item looked up. Driven from the
    // kind instead, a list would read every item of it, then sort
    let mut sql =
        "SELECT c.item, c.field, c.kept FROM clash_index c CROSS JOIN item_index i ON i.id = c.item
         WHERE i.deleted = 0"
            .to_owned();
    let mut args = Vec::new();
    if let Some(kind) = &query.kind {
        sql.push_str(" AND i.kind = ?");
        args.push(SqlValue::Text(kind.as_str().to_owned()));
    }
    if let Some(item) = query.item {
        sql.push_str(" AND c.item = ?");
        args.push(SqlValue::Text(item.to_string()));
    }
    if let Some((item, field)) = after {
        sql.push_str(" AND (c.item, c.field) > (?, ?)");
        args.push(SqlValue::Text(item.to_string()));
        args.push(SqlValue::Text(field.to_owned()));
    }
    sql.push_str(" ORDER BY c.item, c.field");
    if let Some(limit) = limit {
        sql.push_str(" LIMIT ?");
        args.push(SqlValue::Integer(i64::try_from(limit).unwrap_or(i64::MAX)));
    }
    (sql, args)
}

/// The first `limit` unsettled clashes the query matches after the one of that item and field, or all of them. The
/// query's own limit and position aren't read.
pub(super) fn clashes(
    conn: &Connection,
    query: &ClashQuery,
    after: Option<(ItemId, &str)>,
    limit: Option<u64>,
) -> Result<Vec<Clash>> {
    let (sql, args) = clashes_statement(query, after, limit);
    let mut stmt = conn.prepare_cached(&sql)?;
    let rows = stmt.query_map(params_from_iter(args), |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, Option<Vec<u8>>>(2)?,
        ))
    })?;
    let mut clashes = Vec::new();
    for row in rows {
        let (key, field, kept) = row?;
        if let Ok(item) = key.parse() {
            let sides = clash_sides(conn, &key, &field)?;
            clashes.push(Clash {
                id: ClashId::new(item, &field, &sides),
                item,
                field,
                kept: kept.and_then(|bytes| Scalar::decode(&bytes)),
                sides,
            });
        }
    }
    Ok(clashes)
}

fn clash_sides(conn: &Connection, item: &str, field: &str) -> Result<Vec<ClashSide>> {
    let mut stmt = conn.prepare_cached(
        "SELECT value, revision, author_name, author_email, time FROM clash_sides
         WHERE item = ?1 AND field = ?2 ORDER BY nth",
    )?;
    let rows = stmt.query_map([item, field], |r| {
        Ok((
            r.get::<_, Option<Vec<u8>>>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, Option<String>>(2)?,
            r.get::<_, Option<String>>(3)?,
            r.get::<_, Option<i64>>(4)?,
        ))
    })?;
    let mut sides = Vec::new();
    for row in rows {
        let (value, revision, name, email, time) = row?;
        if let Ok(revision) = revision.parse() {
            sides.push(ClashSide {
                value: value.and_then(|bytes| Scalar::decode(&bytes)),
                revision,
                author: name.map(|name| Author { name, email }),
                time,
            });
        }
    }
    Ok(sides)
}

/// Removes every row of the item, its derived fields, events, aggregates' parts and clashes included: for an item set
/// aside (design §3.6), which a deletion does to every item of the database at once.
pub(super) fn remove(tx: &Transaction<'_>, id: ItemId) -> Result<()> {
    let key = id.to_string();
    tx.execute(
        "DELETE FROM search WHERE rowid IN (SELECT row FROM search_rows WHERE item = ?1)",
        [&key],
    )?;
    if let Some(kind) = kind_of(tx, id)?
        && let Some((_, FieldColumn { table, .. })) = columns_of_kind(tx, &kind)?.first()
    {
        tx.prepare_cached(&format!("DELETE FROM fields_{table} WHERE item = ?1"))?
            .execute([&key])?;
    }
    for table in [
        "search_rows",
        "link_index",
        "element_index",
        "events",
        "aggregate_parts",
        "clash_sides",
        "clash_index",
    ] {
        tx.execute(&format!("DELETE FROM {table} WHERE item = ?1"), [&key])?;
    }
    tx.execute("DELETE FROM item_index WHERE id = ?1", [&key])?;
    Ok(())
}

/// Replaces the item's derived fields and events with `derived`'s: only the fields its kind declares.
pub(super) fn write_derived(
    tx: &Transaction<'_>,
    id: ItemId,
    schema: Option<(&Kind, &KindSchema)>,
    derived: &DerivedData,
) -> Result<()> {
    let key = id.to_string();
    run(tx, "DELETE FROM events WHERE item = ?1", [&key])?;
    if let Some((kind, schema)) = schema
        && schema.derived_fields().next().is_some()
    {
        // Every derived field is written: one the item no longer derives (an item derived again as a neighbor, not
        // written) has no value from now on
        let mut row = vec![SqlValue::Text(key.clone())];
        let mut updates = Vec::new();
        let mut table = None;
        for (field, place) in columns_of_kind(tx, kind)? {
            if let Some(value) = derived_value(schema, derived, &field) {
                row.push(sql_value(value));
                updates.push(format!("c{} = ?{}", place.column, row.len()));
                table = Some(place.table);
            }
        }
        if let Some(table) = table {
            let updates = updates.join(", ");
            tx.prepare_cached(&format!(
                "UPDATE fields_{table} SET {updates} WHERE item = ?1"
            ))?
            .execute(params_from_iter(row))?;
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

/// Replaces the parts `id` gives to aggregates with `parts`, each with its value. Returns the aggregates whose parts
/// changed, before or after: those it gave a part to and those it gives one to now.
pub(super) fn replace_parts(
    tx: &Transaction<'_>,
    id: ItemId,
    parts: &BTreeMap<AggregateKey, PartValue>,
) -> Result<BTreeSet<AggregateKey>> {
    let key = id.to_string();
    let mut changed: BTreeSet<AggregateKey> = parts.keys().cloned().collect();
    {
        let mut stmt = tx.prepare_cached(
            "SELECT target, kind, aggregate FROM aggregate_parts WHERE item = ?1",
        )?;
        let rows = stmt.query_map([&key], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?;
        for row in rows {
            let (target, kind, name) = row?;
            if let Ok(target) = target.parse() {
                let kind = Kind::new(kind);
                changed.insert(AggregateKey { target, kind, name });
            }
        }
    }
    tx.prepare_cached("DELETE FROM aggregate_parts WHERE item = ?1")?
        .execute([&key])?;
    let mut insert = tx.prepare_cached(
        "INSERT INTO aggregate_parts (target, kind, aggregate, item, value) VALUES (?1, ?2, ?3, ?4, ?5)",
    )?;
    for (aggregate, value) in parts {
        let value = match value {
            PartValue::Float(f) => SqlValue::Real(*f),
            PartValue::Int(i) => SqlValue::Integer(*i),
        };
        insert.execute(params![
            aggregate.target.to_string(),
            aggregate.kind.as_str(),
            aggregate.name,
            key,
            value
        ])?;
    }
    Ok(changed)
}

/// The parts are summed in the index's order, the same on every replica.
pub(super) fn write_total(
    tx: &Transaction<'_>,
    AggregateKey { target, kind, name }: &AggregateKey,
    combination: Combination,
) -> Result<()> {
    let key = target.to_string();
    let args = params![key, kind.as_str(), name];
    let parts = "FROM aggregate_parts WHERE target = ?1 AND kind = ?2 AND aggregate = ?3";
    let total = match combination {
        Combination::Count => tx
            .prepare_cached(&format!("SELECT count(*) {parts}"))?
            .query_row(args, |r| r.get::<_, SqlValue>(0))?,
        // SQLite's sum fails on an integer overflow: the parts come from remote data, so a write never fails for it,
        // and the total is a double instead
        Combination::Sum => match tx
            .prepare_cached(&format!("SELECT coalesce(sum(value), 0) {parts}"))?
            .query_row(args, |r| r.get::<_, SqlValue>(0))
        {
            Ok(total) => total,
            Err(_) => tx
                .prepare_cached(&format!("SELECT total(value) {parts}"))?
                .query_row(args, |r| r.get::<_, SqlValue>(0))?,
        },
    };
    for FieldColumn { table, column, .. } in columns_of_field(tx, Some(kind), name)? {
        tx.prepare_cached(&format!(
            "UPDATE fields_{table} SET c{column} = ?2 WHERE item = ?1"
        ))?
        .execute(params![key, total])?;
    }
    Ok(())
}

/// The item's derived fields its kind declares, as the index holds them.
pub(super) fn derived_fields(
    conn: &Connection,
    id: ItemId,
    kind: &Kind,
    schema: &KindSchema,
) -> Result<BTreeMap<String, Scalar>> {
    if schema.expressions.is_empty() && schema.aggregates.is_empty() {
        return Ok(BTreeMap::new());
    }
    let mut columns = columns_of_kind(conn, kind)?;
    columns.retain(|(field, _)| schema.is_derived(field));
    let Some((_, FieldColumn { table, .. })) = columns.first() else {
        return Ok(BTreeMap::new());
    };
    let names: Vec<String> = columns
        .iter()
        .map(|(_, place)| format!("c{}", place.column))
        .collect();
    let sql = format!(
        "SELECT {} FROM fields_{table} WHERE item = ?1",
        names.join(", ")
    );
    let fields = conn
        .prepare_cached(&sql)?
        .query_row([id.to_string()], |r| {
            let mut fields = BTreeMap::new();
            for (n, (field, _)) in columns.iter().enumerate() {
                if let Some(value) = index_value(r.get(n)?).into_scalar() {
                    fields.insert(field.clone(), value);
                }
            }
            Ok(fields)
        })
        .optional()?;
    Ok(fields.unwrap_or_default())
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
        wheres.push(format!("kind IN ({})", placeholders(query.kinds.len())));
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

/// The events the query matches after the row `after`, at most `limit`.
fn events_statement(
    query: &EventQuery,
    after: Option<EventStart>,
    limit: Option<u64>,
) -> (String, Vec<SqlValue>) {
    let (past, direction) = if query.newest_first {
        ("<", " DESC")
    } else {
        (">", "")
    };
    let (query, after) = with_one_start(query, after);
    let (mut wheres, mut args) = event_conditions(&query);
    if let Some(EventStart { time, item, seq }) = after {
        wheres.push_str(if wheres.is_empty() { " WHERE" } else { " AND" });
        let _ = write!(wheres, " (time, item, seq) {past} (?, ?, ?)");
        args.push(SqlValue::Integer(time));
        args.push(SqlValue::Text(item.to_string()));
        args.push(SqlValue::Integer(seq));
    }
    let mut sql = format!(
        "SELECT item, time, kind, actor, subject, group_name, seq FROM events{wheres} \
         ORDER BY time{direction}, item{direction}, seq{direction}"
    );
    if let Some(limit) = limit {
        sql.push_str(" LIMIT ?");
        args.push(SqlValue::Integer(i64::try_from(limit).unwrap_or(i64::MAX)));
    }
    (sql, args)
}

/// The first `limit` events the query matches, or all of them. The query's own limit is the caller's to pass. `conn` is
/// in a transaction: the position's row is found first.
///
/// # Errors
/// [`Error::InvalidArgument`] for a position made in another order or kind of list.
pub(super) fn events(
    conn: &Connection,
    query: &EventQuery,
    limit: Option<u64>,
) -> Result<Vec<EventRow>> {
    let after = match &query.after {
        Some(position) => {
            let place = position.in_events(query.newest_first)?;
            Some(EventStart {
                time: place.time,
                item: place.item,
                seq: event_row(conn, place)?,
            })
        }
        None => None,
    };
    let (sql, args) = events_statement(query, after, limit);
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
            r.get(6)?,
        ))
    })?;
    let mut events = Vec::new();
    for row in rows {
        let (item, event, seq) = row?;
        if let Ok(item) = item.parse() {
            events.push(EventRow { item, event, seq });
        }
    }
    Ok(events)
}

/// The number of the row at `place`. When the item has fewer events at that time by now, it's past them all.
fn event_row(conn: &Connection, place: EventPlace) -> Result<i64> {
    let row = conn
        .prepare_cached(
            "SELECT seq FROM events WHERE item = ?1 AND time = ?2 ORDER BY seq LIMIT 1 OFFSET ?3",
        )?
        .query_row(
            params![place.item.to_string(), place.time, place.nth.get() - 1],
            |r| r.get(0),
        )
        .optional()?;
    Ok(row.unwrap_or(i64::MAX))
}

/// The place of an event [`events`] gave, in the same transaction.
pub(super) fn event_place(conn: &Connection, row: &EventRow) -> Result<EventPlace> {
    let nth: u32 = conn
        .prepare_cached("SELECT count(*) FROM events WHERE item = ?1 AND time = ?2 AND seq <= ?3")?
        .query_row(
            params![row.item.to_string(), row.event.time, row.seq],
            |r| r.get(0),
        )?;
    Ok(EventPlace {
        time: row.event.time,
        item: row.item,
        // The row itself is counted
        nth: NonZeroU32::new(nth).unwrap_or(NonZeroU32::MIN),
    })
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

pub(super) fn event_counts(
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

pub(super) fn event_counts_by_group(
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

/// The first `limit` items the query matches, or all of them, each with its place in the query's order. The query's own
/// limit is the caller's to pass. `conn` is in a transaction: a query may be several statements.
///
/// Each condition is a set of items read from the indexes of its field's columns alone, the sets are intersected, and
/// only then joined with `item_index` for the times: driven from the kind instead, a query probes every item of the kind
/// (measured: 2.2 ms against well under one for 10,000 items).
///
/// # Errors
/// [`Error::InvalidArgument`] for a position made in another order, or an order there can't be ([`Order::by`]).
pub(super) fn query(
    conn: &Connection,
    query: &Query,
    limit: Option<u64>,
) -> Result<Vec<(ItemId, SortPlace)>> {
    if reads_a_kinds_table(query) {
        return table_list::read(conn, query, limit);
    }
    let mut items = Vec::new();
    for section in listed_sections(query)? {
        let left = limit.map(|limit| limit.saturating_sub(items.len() as u64));
        if left == Some(0) {
            break;
        }
        let Some((sql, args)) = query_statement(conn, query, section, left)? else {
            break;
        };
        let mut stmt = conn.prepare_cached(&sql)?;
        let rows = stmt.query_map(params_from_iter(args), |r| {
            Ok((r.get::<_, String>(0)?, r.get(1)?))
        })?;
        for row in rows {
            let (id, time) = row?;
            if let Ok(id) = id.parse() {
                items.push((id, SortPlace::Time(time)));
            }
        }
    }
    Ok(items)
}

/// How many items [`query`] lists, up to the query's limit, counted by SQLite: no ID leaves it.
///
/// # Errors
/// As [`query`].
pub(super) fn count(conn: &Connection, query: &Query) -> Result<usize> {
    if reads_a_kinds_table(query) {
        let count = table_list::count(conn, query)?;
        return Ok(usize::try_from(count).unwrap_or(usize::MAX));
    }
    let mut count = 0;
    for section in counted_sections(query)? {
        let left = query
            .limit
            .map(|limit| u64::from(limit).saturating_sub(count));
        let Some((sql, args)) = query_statement(conn, query, section, left)? else {
            break;
        };
        let counted: i64 = conn
            .prepare_cached(&format!("SELECT count(*) FROM ({sql})"))?
            .query_row(params_from_iter(args), |r| r.get(0))?;
        count += counted.unsigned_abs();
    }
    Ok(usize::try_from(count).unwrap_or(usize::MAX))
}

/// The first `limit` values of the count's field, or all of them, each with how many items have it, as
/// [`table_list::value_counts::read`] gives them.
pub(super) fn count_by(
    conn: &Connection,
    query: &CountQuery,
    limit: Option<u64>,
) -> Result<Vec<(IndexValue, u64)>> {
    table_list::value_counts::read(conn, query, limit)
}

/// On the tombstone of a row: every index of a field begins with it.
fn deleted_condition(with_deleted: bool) -> &'static str {
    if with_deleted {
        "deleted IN (0, 1)"
    } else {
        "deleted = 0"
    }
}

/// The items that match one of the conditions, of which there is one at least, as a `SELECT` of their IDs: one that matches
/// several is there more than once.
fn matching_items(any_of: &[ColumnCondition], with_deleted: bool) -> Statement {
    let deleted = deleted_condition(with_deleted);
    let mut args = Vec::new();
    let mut selects = Vec::new();
    for ColumnCondition { column, condition } in any_of {
        let FieldColumn {
            table,
            column,
            list,
        } = column;
        let values = placeholders(condition.values.len());
        if !condition.values.is_empty() {
            if !list {
                selects.push(format!(
                    "SELECT item FROM fields_{table} WHERE {deleted} AND c{column} IN ({values})"
                ));
                args.extend(sql_values(&condition.values));
            }
            // DISTINCT isn't needed for several of a list's elements: the set is one of an IN or an INTERSECT
            selects.push(format!(
                "SELECT item FROM element_index
                 WHERE table_number = {table} AND column_number = {column} AND {deleted} AND value IN ({values})"
            ));
            args.extend(sql_values(&condition.values));
        }
        if condition.nothing {
            selects.push(format!(
                "SELECT item FROM fields_{table} WHERE {deleted} AND c{column} IS NULL"
            ));
        }
    }
    let sql = format!("SELECT item FROM ({})", selects.join(" UNION ALL "));
    (sql, args)
}

/// The SQL of one section of a query, at most `limit` rows of it, and its arguments; `None` when a condition can't
/// match anything. `conn` tells where each field is held.
fn query_statement(
    conn: &Connection,
    query: &Query,
    section: Section,
    limit: Option<u64>,
) -> Result<Option<(String, Vec<SqlValue>)>> {
    let (time, newest_first) = match query.order {
        Order::Id | Order::By(_) => ("NULL", false),
        Order::Creation => ("i.created_at", false),
        Order::CreationNewestFirst => ("i.created_at", true),
        Order::LastUpdate => ("i.updated_at", false),
        Order::LastUpdateNewestFirst => ("i.updated_at", true),
    };
    let mut sql = format!("SELECT i.id, {time} FROM item_index i");
    let mut args: Vec<SqlValue> = Vec::new();
    let mut wheres: Vec<String> = Vec::new();
    let mut sets: Vec<String> = Vec::new();
    for conditions in &query.conditions {
        let any_of = ColumnCondition::any_of(conditions, |field| {
            columns_of_field(conn, query.kind.as_ref(), field)
        })?;
        if any_of.is_empty() {
            return Ok(None);
        }
        let (set, set_args) = matching_items(&any_of, query.with_deleted);
        sets.push(set);
        args.extend(set_args);
    }
    if !sets.is_empty() {
        wheres.push(format!("i.id IN ({})", sets.join(" INTERSECT ")));
    }
    if let Some(kind) = &query.kind {
        wheres.push("i.kind = ?".into());
        args.push(SqlValue::Text(kind.as_str().to_owned()));
    }
    push_write_conditions(query, &mut wheres, &mut args);
    if !query.with_deleted {
        wheres.push("i.deleted = 0".into());
    }
    let (past, direction) = if newest_first {
        ("<", " DESC")
    } else {
        (">", "")
    };
    match section {
        Section::ById { .. } => {}
        Section::WithTime { .. } => wheres.push(format!("{time} IS NOT NULL")),
        Section::WithoutTime { .. } => wheres.push(format!("{time} IS NULL")),
    }
    match section {
        // A row value, which SQLite seeks to: the same condition written with OR reads every row before it
        Section::WithTime {
            after: Some((at, id)),
        } => {
            wheres.push(format!("({time}, i.id) {past} (?, ?)"));
            args.push(SqlValue::Integer(at));
            args.push(SqlValue::Text(id.to_string()));
        }
        Section::ById { after: Some(id) } | Section::WithoutTime { after: Some(id) } => {
            wheres.push(format!("i.id {past} ?"));
            args.push(SqlValue::Text(id.to_string()));
        }
        _ => {}
    }
    if !wheres.is_empty() {
        sql.push_str(" WHERE ");
        sql.push_str(&wheres.join(" AND "));
    }
    let _ = match section {
        Section::WithTime { .. } => write!(sql, " ORDER BY {time}{direction}, i.id{direction}"),
        Section::ById { .. } | Section::WithoutTime { .. } => {
            write!(sql, " ORDER BY i.id{direction}")
        }
    };
    if let Some(limit) = limit {
        sql.push_str(" LIMIT ?");
        args.push(SqlValue::Integer(i64::try_from(limit).unwrap_or(i64::MAX)));
    }
    Ok(Some((sql, args)))
}

/// Adds the query's conditions on who wrote an item and when, each with its arguments.
fn push_write_conditions(query: &Query, wheres: &mut Vec<String>, args: &mut Vec<SqlValue>) {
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
}

/// The kind of the item `id`, as the index holds it: `None` for an item it doesn't hold.
pub(super) fn kind_of(conn: &Connection, id: ItemId) -> Result<Option<Kind>> {
    Ok(conn
        .prepare_cached("SELECT kind FROM item_index WHERE id = ?1")?
        .query_row([id.to_string()], |r| r.get::<_, String>(0))
        .optional()?
        .map(Kind::new))
}

pub(super) fn links_of(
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
    let ends = match direction {
        Direction::Outgoing => "item = ?1",
        Direction::Incoming => "target = ?1",
        // An index for each end: SQLite answers the two from both and joins them
        Direction::Both => "(item = ?1 OR target = ?1)",
    };
    let mut sql = format!("SELECT link, rel, item, target FROM link_index WHERE {ends}");
    let mut args = vec![SqlValue::Text(id.to_string())];
    if let Some(rel) = rel {
        sql.push_str(" AND rel = ?2");
        args.push(SqlValue::Text(rel.to_owned()));
    }
    sql.push_str(" ORDER BY item, link");
    (sql, args)
}

/// Items of the query's kind whose searched fields match its text, best match first; items with the tombstone left out.
/// The first `skipped` are left out too, and at most `limit` given: the query's own limit and position aren't read.
pub(super) fn search(
    conn: &Connection,
    query: &SearchQuery,
    skipped: u32,
    limit: Option<u64>,
) -> Result<Vec<ItemId>> {
    let (sql, args) = search_statement(query, skipped, limit);
    let mut stmt = conn.prepare_cached(sql)?;
    ids_of(&mut stmt, args).map_err(|error| match error {
        rusqlite::Error::SqliteFailure(failure, Some(reason))
            if failure.extended_code.get() == rusqlite::ffi::SQLITE_ERROR
                && finds_a_valid_text(conn) =>
        {
            Error::InvalidArgument(format!("the search text can't be parsed: {reason}"))
        }
        error => error.into(),
    })
}

fn finds_a_valid_text(conn: &Connection) -> bool {
    let (sql, args) = search_statement(&SearchQuery::new("valid"), 0, Some(1));
    ids(conn, sql, args).is_ok()
}

fn search_statement(
    query: &SearchQuery,
    skipped: u32,
    limit: Option<u64>,
) -> (&'static str, Vec<SqlValue>) {
    let sql = "SELECT r.item FROM search s
         JOIN search_rows r ON r.row = s.rowid
         JOIN item_index i ON i.id = r.item
         WHERE search MATCH ?1 AND i.deleted = 0 AND (?4 IS NULL OR i.kind = ?4)
         GROUP BY r.item
         ORDER BY min(s.rank), r.item
         LIMIT ?2 OFFSET ?3";
    // SQLite reads a negative limit as none
    let limit = limit.map_or(-1, |limit| i64::try_from(limit).unwrap_or(i64::MAX));
    let args = vec![
        SqlValue::Text(query.text.clone()),
        SqlValue::Integer(limit),
        SqlValue::Integer(skipped.into()),
        query.kind.as_ref().map_or(SqlValue::Null, |kind| {
            SqlValue::Text(kind.as_str().to_owned())
        }),
    ];
    (sql, args)
}

#[cfg(test)]
mod database_tests;

fn ids(conn: &Connection, sql: &str, args: Vec<SqlValue>) -> Result<Vec<ItemId>> {
    let mut stmt = conn.prepare_cached(sql)?;
    Ok(ids_of(&mut stmt, args)?)
}

fn ids_of(
    stmt: &mut rusqlite::Statement<'_>,
    args: Vec<SqlValue>,
) -> rusqlite::Result<Vec<ItemId>> {
    let rows = stmt.query_map(params_from_iter(args), |r| r.get::<_, String>(0))?;
    let mut ids = Vec::new();
    for row in rows {
        if let Ok(id) = row?.parse() {
            ids.push(id);
        }
    }
    Ok(ids)
}
