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

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::num::NonZeroU32;

use loro::LoroDoc;
use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, OptionalExtension, Transaction, params, params_from_iter};

use self::table_list::KeyColumn;
use super::db::run;
use crate::clash;
use crate::expression::PartValue;
use crate::page::{EventPlace, SortPlace, SortValue};
use crate::query::{
    ClashQuery, Condition, CountQuery, Direction, Edge, Order, Query, SearchQuery, Write,
    WriteCondition,
};
use crate::schema::{Combination, Schema};
use crate::{
    Author, Clash, ClashId, ClashSide, DerivedData, Event, EventQuery, FieldType, Item, ItemId,
    Kind, KindSchema, Result, Scalar, Value,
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

/// Where the index holds a field of a kind: the column `c<column>` of `fields_<table>`, and `element_index`'s rows of
/// the two numbers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FieldColumn {
    table: i64,
    column: i64,
    /// Whether the field is a list, found by its elements alone; a scalar holding one isn't.
    list: bool,
}

/// A statement the index runs: its SQL and its arguments.
type Statement = (String, Vec<SqlValue>);

/// Creates each kind's table with its indexes, and says in `field_columns` and `declared_indexes` what they hold.
fn create_field_tables(tx: &Transaction<'_>, schema: &Schema) -> Result<()> {
    for (table, (kind, kind_schema)) in (0_i64..).zip(schema.tables()) {
        let fields = kind_schema.columns();
        let columns: String = (0..fields.len()).fold(String::new(), |mut sql, n| {
            let _ = write!(sql, ", c{n} ANY");
            sql
        });
        tx.execute_batch(&format!(
            "CREATE TABLE fields_{table} (
                 item TEXT PRIMARY KEY REFERENCES items (id), deleted INTEGER NOT NULL{columns}
             ) STRICT, WITHOUT ROWID;"
        ))?;
        for (column, field) in (0_i64..).zip(&fields) {
            tx.execute_batch(&format!(
                "CREATE INDEX fields_{table}_c{column} ON fields_{table} (deleted, c{column}, item);"
            ))?;
            tx.prepare_cached(
                "INSERT INTO field_columns (kind, field, table_number, column_number, list)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
            )?
            .execute(params![
                kind.as_str(),
                field,
                table,
                column,
                kind_schema.field_type(field) == Some(FieldType::List)
            ])?;
        }
        for (number, keys) in (0_i64..).zip(&kind_schema.indexes) {
            // A key there's no order by is refused where a schema is set: an index with one, forged, is left out
            let Some(keys) = keys
                .iter()
                .map(|key| {
                    let column = fields.iter().position(|field| *field == key.field)?;
                    let column = i64::try_from(column).ok()?;
                    kind_schema.sorts_by(&key.field).then_some(KeyColumn {
                        column,
                        descending: key.descending,
                    })
                })
                .collect::<Option<Vec<_>>>()
            else {
                continue;
            };
            let terms = KeyColumn::terms(&keys, "");
            tx.execute_batch(&format!(
                "CREATE INDEX fields_{table}_i{number} ON fields_{table} (deleted, {terms}item);"
            ))?;
            tx.prepare_cached(
                "INSERT INTO declared_indexes (table_number, index_number, keys) VALUES (?1, ?2, ?3)",
            )?
            .execute(params![table, number, KeyColumn::written(&keys)])?;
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
fn columns_of_kind(conn: &Connection, kind: &Kind) -> Result<Vec<(String, FieldColumn)>> {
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
        let value = item.field(field).filter(|_| !schema.is_derived(field));
        for element in value.into_iter().flat_map(elements) {
            tx.prepare_cached(
                "INSERT OR IGNORE INTO element_index (table_number, column_number, deleted, value, item)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
            )?
            .execute(params![table, column, item.is_deleted(), element, key])?;
        }
        row.push(value.map_or(SqlValue::Null, column_value));
        let _ = write!(names, ", c{column}");
        let _ = write!(updates, ", c{column} = excluded.c{column}");
    }
    let values = vec!["?"; row.len()].join(", ");
    tx.prepare_cached(&format!(
        "INSERT INTO fields_{table} (item, deleted{names}) VALUES ({values})
         ON CONFLICT (item) DO UPDATE SET deleted = excluded.deleted{updates}"
    ))?
    .execute(params_from_iter(row))?;
    Ok(())
}

fn version(schema: &Schema) -> String {
    format!("{INDEX_FORMAT}\n{}", schema.index_signature())
}

/// Rebuilds the index from the documents when it's missing or was built for another schema; `load` reads an item's.
/// Returns the items it indexed again, whose derived data is to be derived again: none when the index was current.
pub(crate) fn ensure(
    tx: &Transaction<'_>,
    schema: &Schema,
    load: impl Fn(&Connection, ItemId) -> Result<Option<LoroDoc>>,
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
    drop_tables(tx)?;
    tx.execute_batch(TABLES)?;
    create_field_tables(tx, schema)?;
    let rows: Vec<(String, Vec<u8>)> = tx
        .prepare("SELECT id, version FROM items")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut indexed = Vec::new();
    for (key, version) in rows {
        let Ok(id) = key.parse::<ItemId>() else {
            continue;
        };
        if let Some(doc) = load(tx, id)? {
            let item = schema.read(id, &doc)?;
            let kind = schema.get(item.kind());
            write(tx, &item, kind, &version)?;
            write_clashes(tx, id, &clash::unsettled(&doc, &item, kind)?)?;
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
/// go too, until they're derived again. Returns the items it linked to before and links to no more: a link it lost
/// changes what they derive. One it still links to is its neighbor, and sees the write as its other neighbors do.
pub(crate) fn write(
    tx: &Transaction<'_>,
    item: &Item,
    schema: Option<&KindSchema>,
    version: &[u8],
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
    for (field, value) in item.fields() {
        if let Some(entry_key) = schema.searched.get(field)
            && let Some(text) = searched_text(value, entry_key.as_deref())
            && !text.is_empty()
        {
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
    }
    Ok(former_targets)
}

/// Replaces the item's clashes with `clashes`.
pub(crate) fn write_clashes(tx: &Transaction<'_>, id: ItemId, clashes: &[Clash]) -> Result<()> {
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
pub(crate) fn has_clashes(conn: &Connection, id: ItemId) -> Result<bool> {
    Ok(conn
        .prepare_cached("SELECT EXISTS (SELECT 1 FROM clash_index WHERE item = ?1)")?
        .query_row([id.to_string()], |r| r.get(0))?)
}

/// The item's clashes as a list gives them: none when it's deleted.
pub(crate) fn clashes_of(conn: &Connection, id: ItemId) -> Result<Vec<Clash>> {
    clashes(conn, &ClashQuery::new().item(id), None, None)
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
pub(crate) fn clashes(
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
pub(crate) fn remove(tx: &Transaction<'_>, id: ItemId) -> Result<()> {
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
pub(crate) fn write_derived(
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
            if schema.is_derived(&field) && !schema.aggregates.contains_key(&field) {
                let value = derived.fields.get(&field).and_then(scalar_value);
                row.push(value.unwrap_or(SqlValue::Null));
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

/// One part an item gives to an aggregate (ADR-008): the target, the target's kind, and the aggregate's name.
pub(crate) type PartKey = (ItemId, Kind, String);

/// Replaces the parts `id` gives to aggregates with `parts`, each with its value. Returns the aggregates whose parts
/// changed, before or after: those it gave a part to and those it gives one to now.
pub(crate) fn replace_parts(
    tx: &Transaction<'_>,
    id: ItemId,
    parts: &BTreeMap<PartKey, PartValue>,
) -> Result<BTreeSet<PartKey>> {
    let key = id.to_string();
    let mut changed: BTreeSet<PartKey> = parts.keys().cloned().collect();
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
            let (target, kind, aggregate) = row?;
            if let Ok(target) = target.parse::<ItemId>() {
                changed.insert((target, Kind::new(kind), aggregate));
            }
        }
    }
    tx.prepare_cached("DELETE FROM aggregate_parts WHERE item = ?1")?
        .execute([&key])?;
    let mut insert = tx.prepare_cached(
        "INSERT INTO aggregate_parts (target, kind, aggregate, item, value) VALUES (?1, ?2, ?3, ?4, ?5)",
    )?;
    for ((target, kind, aggregate), value) in parts {
        let value = match value {
            PartValue::Float(f) => SqlValue::Real(*f),
            PartValue::Int(i) => SqlValue::Integer(*i),
        };
        insert.execute(params![
            target.to_string(),
            kind.as_str(),
            aggregate,
            key,
            value
        ])?;
    }
    Ok(changed)
}

/// Sums the parts of the aggregate `name` of `target`, an item of `kind`, by `combination`, and writes the total as the
/// target's derived field: a count is an integer; a sum an integer when every part is one and the sum fits, a double
/// otherwise; 0 with no parts. The parts are summed in the index's order, the same on every replica.
pub(crate) fn write_total(
    tx: &Transaction<'_>,
    target: ItemId,
    kind: &Kind,
    name: &str,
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
pub(crate) fn derived_fields(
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
                if let Some(value) = scalar_of(r.get(n)?) {
                    fields.insert(field.clone(), value);
                }
            }
            Ok(fields)
        })
        .optional()?;
    Ok(fields.unwrap_or_default())
}

/// The scalar a column holds: `None` for no value, or a list's or a map's mark.
fn scalar_of(value: SqlValue) -> Option<Scalar> {
    match value {
        SqlValue::Null | SqlValue::Blob(_) => None,
        SqlValue::Integer(i) => Some(Scalar::Int(i)),
        SqlValue::Real(f) => Some(Scalar::Float(f)),
        SqlValue::Text(s) => Some(Scalar::String(s)),
    }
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

/// An event as the index holds it: its row's number orders an item's events of one time, until it's derived again.
#[derive(Debug)]
pub(crate) struct EventRow {
    pub(crate) item: ItemId,
    pub(crate) event: Event,
    seq: i64,
}

/// The events the query matches after the row `after` (its time, item and number), at most `limit`.
fn events_statement(
    query: &EventQuery,
    after: Option<(i64, ItemId, i64)>,
    limit: Option<u64>,
) -> (String, Vec<SqlValue>) {
    let (past, direction) = if query.newest_first {
        ("<", " DESC")
    } else {
        (">", "")
    };
    // One bound where the list starts, the position's or the window's, whichever is further on: given both, SQLite may
    // seek to the window's and read every event up to the position
    let after = after.filter(|(time, ..)| {
        if query.newest_first {
            query.until.is_none_or(|until| *time < until)
        } else {
            query.from.is_none_or(|from| *time >= from)
        }
    });
    let mut query = query.clone();
    match (after, query.newest_first) {
        (None, _) => {}
        (Some(_), true) => query.until = None,
        (Some(_), false) => query.from = None,
    }
    let (mut wheres, mut args) = event_conditions(&query);
    if let Some((time, item, seq)) = after {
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
pub(crate) fn events(
    conn: &Transaction<'_>,
    query: &EventQuery,
    limit: Option<u64>,
) -> Result<Vec<EventRow>> {
    let after = match &query.after {
        Some(position) => {
            let place = position.in_events(query.newest_first)?;
            Some((place.time, place.item, event_row(conn, place)?))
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
pub(crate) fn event_place(conn: &Transaction<'_>, row: &EventRow) -> Result<EventPlace> {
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

/// What the field's column holds. An empty blob, which no scalar is, marks a value found by its elements or not at all
/// (a list, a map), so that only a field with nothing in it is null: missing, null, or an empty list.
fn column_value(value: &Value) -> SqlValue {
    match value {
        Value::Scalar(Scalar::List(entries)) | Value::List(entries) if entries.is_empty() => {
            SqlValue::Null
        }
        Value::Scalar(scalar) => scalar_value(scalar).unwrap_or(SqlValue::Blob(Vec::new())),
        Value::Counter(n) => SqlValue::Real(*n),
        Value::Text(_) | Value::List(_) => SqlValue::Blob(Vec::new()),
    }
}

/// The elements a list is found by: its strings, numbers and booleans.
fn elements(value: &Value) -> impl Iterator<Item = SqlValue> {
    let entries = match value {
        Value::List(entries) | Value::Scalar(Scalar::List(entries)) => entries.as_slice(),
        _ => &[],
    };
    entries
        .iter()
        .filter_map(scalar_value)
        // SQLite has no NaN: it would store null
        .filter(|value| {
            !matches!(value, SqlValue::Null) && !matches!(value, SqlValue::Real(n) if n.is_nan())
        })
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

/// Between two entries of a searched list: a private-use character, which FTS5 takes for a word of its own, so a phrase
/// can't begin in one entry and end in the next.
const ENTRY_BREAK: &str = " \u{E000} ";

/// The text a search finds the field's value by: for a list, its strings and its maps' strings under `key`, as one, so
/// that words from several entries match together as those of a text do.
fn searched_text<'a>(value: &'a Value, key: Option<&str>) -> Option<Cow<'a, str>> {
    let entries = match value {
        Value::Text(text) | Value::Scalar(Scalar::String(text)) => return Some(text.into()),
        Value::List(entries) | Value::Scalar(Scalar::List(entries)) => entries,
        _ => return None,
    };
    let texts: Vec<&str> = entries
        .iter()
        .filter_map(|entry| match entry {
            Scalar::Map(values) => values.get(key?),
            entry => Some(entry),
        })
        .filter_map(|text| match text {
            Scalar::String(text) if !text.is_empty() => Some(text.as_str()),
            _ => None,
        })
        .collect();
    Some(texts.join(ENTRY_BREAK).into())
}

/// The items one statement of a query reads (ADR-009, decision 6). A list by time is two, those with a time and then
/// those without: `ORDER BY time IS NULL, time` can't be read from an index, so it would sort every item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Section {
    /// All of them, by ID.
    ById,
    WithTime,
    WithoutTime,
}

/// The query's statements, in the order they're read: from the one its position is in. A query by fields has none:
/// `table_list` answers it.
///
/// # Errors
/// [`Error::InvalidArgument`] for a position made in another order.
fn sections(query: &Query) -> Result<&'static [Section]> {
    let after = query
        .after
        .as_ref()
        .map(|position| position.in_order(&query.order))
        .transpose()?;
    Ok(match (&query.order, after) {
        (Order::Id, _) => &[Section::ById],
        (_, Some((None, _))) => &[Section::WithoutTime],
        _ => &[Section::WithTime, Section::WithoutTime],
    })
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
pub(crate) fn query(
    conn: &Transaction<'_>,
    query: &Query,
    limit: Option<u64>,
) -> Result<Vec<(ItemId, SortPlace)>> {
    if table_list::answers(query) {
        return table_list::read(conn, query, limit);
    }
    let mut items = Vec::new();
    for section in sections(query)? {
        let left = limit.map(|limit| limit.saturating_sub(items.len() as u64));
        if left == Some(0) {
            break;
        }
        let Some((sql, args)) = query_statement(conn, query, *section, left)? else {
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
pub(crate) fn count(conn: &Transaction<'_>, query: &Query) -> Result<usize> {
    if table_list::answers(query) {
        let count = table_list::count(conn, query)?;
        return Ok(usize::try_from(count).unwrap_or(usize::MAX));
    }
    let sections = match sections(query)? {
        // Every item, so in any order: one statement
        _ if query.limit.is_none() && query.after.is_none() => &[Section::ById],
        sections => sections,
    };
    let mut count = 0;
    for section in sections {
        let left = query
            .limit
            .map(|limit| u64::from(limit).saturating_sub(count));
        let Some((sql, args)) = query_statement(conn, query, *section, left)? else {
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
pub(crate) fn count_by(
    conn: &Transaction<'_>,
    query: &CountQuery,
    limit: Option<u64>,
) -> Result<Vec<(SortValue, u64)>> {
    table_list::value_counts::read(conn, query, limit)
}

/// Whether a condition matches a field with no value, and the values it matches: a list or a map is none.
fn condition_values(condition: &Condition) -> (bool, Vec<SqlValue>) {
    let values: Vec<SqlValue> = match condition {
        Condition::Eq(value) => vec![value],
        Condition::In(values) => values.iter().collect(),
        Condition::Empty => vec![&Scalar::Null],
    }
    .into_iter()
    .filter_map(scalar_value)
    .collect();
    // Null never equals anything in SQL, and stands for no value
    let (nulls, others): (Vec<_>, Vec<_>) = values
        .into_iter()
        .partition(|v| matches!(v, SqlValue::Null));
    (!nulls.is_empty(), others)
}

/// On the tombstone of a row: every index of a field begins with it.
fn deleted_condition(query: &Query) -> &'static str {
    if query.with_deleted {
        "deleted IN (0, 1)"
    } else {
        "deleted = 0"
    }
}

/// The items a condition on a field keeps, as a `SELECT` of their IDs, its arguments added to `args`; `None` when it
/// can't match anything: a field that isn't indexed, or only values no column or element holds.
fn condition_statement(
    conn: &Connection,
    query: &Query,
    (field, condition): (&str, &Condition),
    args: &mut Vec<SqlValue>,
) -> Result<Option<String>> {
    let (none, others) = condition_values(condition);
    let deleted = deleted_condition(query);
    let values = vec!["?"; others.len()].join(", ");
    let mut selects = Vec::new();
    for place in columns_of_field(conn, query.kind.as_ref(), field)? {
        let FieldColumn {
            table,
            column,
            list,
        } = place;
        if !others.is_empty() {
            if !list {
                selects.push(format!(
                    "SELECT item FROM fields_{table} WHERE {deleted} AND c{column} IN ({values})"
                ));
                args.extend(others.iter().cloned());
            }
            // DISTINCT isn't needed for several of a list's elements: the set is one of an IN or an INTERSECT
            selects.push(format!(
                "SELECT item FROM element_index
                 WHERE table_number = {table} AND column_number = {column} AND {deleted} AND value IN ({values})"
            ));
            args.extend(others.iter().cloned());
        }
        if none {
            selects.push(format!(
                "SELECT item FROM fields_{table} WHERE {deleted} AND c{column} IS NULL"
            ));
        }
    }
    Ok(
        (!selects.is_empty())
            .then(|| format!("SELECT item FROM ({})", selects.join(" UNION ALL "))),
    )
}

/// The SQL of one section of a query, at most `limit` rows of it, and its arguments; `None` when a condition can't
/// match anything. The query's position is in this section or before it. `conn` tells where each field is held.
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
    for (field, condition) in &query.conditions {
        let Some(set) = condition_statement(conn, query, (field, condition), &mut args)? else {
            return Ok(None);
        };
        sets.push(set);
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
        Section::ById => {}
        Section::WithTime => wheres.push(format!("{time} IS NOT NULL")),
        Section::WithoutTime => wheres.push(format!("{time} IS NULL")),
    }
    // One of another order was refused with the sections
    let after = query
        .after
        .as_ref()
        .and_then(|position| position.in_order(&query.order).ok());
    match (section, after) {
        // A row value, which SQLite seeks to: the same condition written with OR reads every row before it
        (Section::WithTime, Some((Some(at), id))) => {
            wheres.push(format!("({time}, i.id) {past} (?, ?)"));
            args.push(SqlValue::Integer(at));
            args.push(SqlValue::Text(id.to_string()));
        }
        (Section::ById | Section::WithoutTime, Some((None, id))) => {
            wheres.push(format!("i.id {past} ?"));
            args.push(SqlValue::Text(id.to_string()));
        }
        // The start of the section
        _ => {}
    }
    if !wheres.is_empty() {
        sql.push_str(" WHERE ");
        sql.push_str(&wheres.join(" AND "));
    }
    let _ = match section {
        Section::WithTime => write!(sql, " ORDER BY {time}{direction}, i.id{direction}"),
        Section::ById | Section::WithoutTime => write!(sql, " ORDER BY i.id{direction}"),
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
pub(crate) fn kind_of(conn: &Connection, id: ItemId) -> Result<Option<Kind>> {
    Ok(conn
        .prepare_cached("SELECT kind FROM item_index WHERE id = ?1")?
        .query_row([id.to_string()], |r| r.get::<_, String>(0))
        .optional()?
        .map(Kind::new))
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
pub(crate) fn search(
    conn: &Connection,
    query: &SearchQuery,
    skipped: u32,
    limit: Option<u64>,
) -> Result<Vec<ItemId>> {
    let (sql, args) = search_statement(query, skipped, limit);
    ids(conn, sql, args)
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
