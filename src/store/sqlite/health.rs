//! What a health check reads of the file (ADR-017): SQLite's own checks, and the index's rows as fingerprints.

use std::collections::BTreeMap;

use rusqlite::types::ValueRef;
use rusqlite::{Connection, Params};

use super::index::columns_of_kind;
use crate::schema::Schema;
use crate::store::index_plan::fingerprint::{IndexFingerprint, IndexPart};
use crate::{ItemId, Result};

const TABLES_WITH_ORPHANS: &str = "SELECT DISTINCT \"table\" FROM pragma_foreign_key_check";

/// What SQLite finds wrong with the file, and the tables with rows of items it doesn't hold.
pub(super) fn damage(conn: &Connection) -> Result<Vec<String>> {
    let mut found = texts(conn, "PRAGMA integrity_check")?;
    found.retain(|line| line != "ok");
    let orphaned = texts(conn, TABLES_WITH_ORPHANS)?;
    found.extend(
        orphaned
            .iter()
            .map(|table| format!("{table} has rows of an item that isn't there")),
    );
    Ok(found)
}

fn texts(conn: &Connection, sql: &str) -> Result<Vec<String>> {
    let mut stmt = conn.prepare(sql)?;
    let rows = stmt.query_map([], |row| row.get(0))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Each item's fingerprint. An item ID that doesn't parse is left out.
pub(super) fn fingerprints(
    conn: &Connection,
    schema: &Schema,
) -> Result<BTreeMap<ItemId, IndexFingerprint>> {
    let mut reader = FingerprintReader {
        conn,
        found: BTreeMap::new(),
    };
    for (part, sql) in ROWS {
        reader.add_rows(part, sql, [])?;
    }
    for (kind, kind_schema) in schema.tables() {
        for (field, place) in columns_of_kind(conn, kind)? {
            let part = if kind_schema.aggregates.contains_key(&field) {
                IndexPart::Aggregates
            } else if kind_schema.is_derived(&field) {
                IndexPart::DerivedFields
            } else {
                IndexPart::Fields
            };
            let sql = format!(
                "SELECT item, ?1, deleted, c{} FROM fields_{}",
                place.column, place.table
            );
            reader.add_rows(part, &sql, [&field])?;
        }
    }
    conn.execute_batch(LIST_SEARCH_TERMS)?;
    reader.add_rows(IndexPart::Search, SEARCHED_TERMS, [])?;
    conn.execute_batch("DROP TABLE temp.search_terms")?;
    Ok(reader.found)
}

/// Every row of the index but the kinds' tables' and the searched terms: the item, then what is compared.
const ROWS: [(IndexPart, &str); 8] = [
    (
        IndexPart::Record,
        "SELECT id, kind, deleted, version, created_name, created_email, created_at, updated_name,
             updated_email, updated_at
         FROM item_index",
    ),
    (
        IndexPart::Fields,
        "SELECT item, table_number, column_number, deleted, value FROM element_index",
    ),
    (
        IndexPart::Links,
        "SELECT item, link, rel, target FROM link_index",
    ),
    (IndexPart::Search, "SELECT item, field FROM search_rows"),
    (
        IndexPart::Aggregates,
        "SELECT item, target, kind, aggregate, value FROM aggregate_parts",
    ),
    (
        IndexPart::Events,
        "SELECT item, row_number() OVER (PARTITION BY item ORDER BY seq), time, kind, actor, subject, group_name
         FROM events",
    ),
    (
        IndexPart::Clashes,
        "SELECT item, field, kept FROM clash_index",
    ),
    (
        IndexPart::Clashes,
        "SELECT item, field, nth, value, revision, author_name, author_email, time FROM clash_sides",
    ),
];

/// A view of the search's own index, in the connection alone: a database opened to read only takes it too.
const LIST_SEARCH_TERMS: &str = "CREATE VIRTUAL TABLE IF NOT EXISTS temp.search_terms
    USING fts5vocab (main, search, instance)";

// CROSS JOIN: the terms are read once, in their own order, and each one's row looked up; the other way around, every
// term would be read again for each row
const SEARCHED_TERMS: &str = "
    SELECT r.item, r.field, t.term, t.\"offset\"
    FROM temp.search_terms t CROSS JOIN search_rows r ON r.row = t.doc";

struct FingerprintReader<'a> {
    conn: &'a Connection,
    found: BTreeMap<ItemId, IndexFingerprint>,
}

impl FingerprintReader<'_> {
    /// Adds each row the query gives to the fingerprint of the item its first column names.
    fn add_rows(&mut self, part: IndexPart, sql: &str, params: impl Params) -> Result<()> {
        let mut stmt = self.conn.prepare(sql)?;
        let columns = stmt.column_count();
        let mut rows = stmt.query(params)?;
        while let Some(row) = rows.next()? {
            let Ok(item) = row.get::<_, String>(0)?.parse() else {
                continue;
            };
            let cells = (1..columns)
                .map(|n| row.get_ref(n).map(HashedCell::of))
                .collect::<rusqlite::Result<Vec<_>>>()?;
            self.found.entry(item).or_default().add(part, &cells);
        }
        Ok(())
    }
}

#[derive(Hash)]
enum HashedCell<'a> {
    Null,
    Integer(i64),
    Real(u64),
    Text(&'a [u8]),
    Blob(&'a [u8]),
}

impl<'a> HashedCell<'a> {
    fn of(value: ValueRef<'a>) -> Self {
        match value {
            ValueRef::Null => Self::Null,
            ValueRef::Integer(n) => Self::Integer(n),
            ValueRef::Real(x) => Self::Real(x.to_bits()),
            ValueRef::Text(text) => Self::Text(text),
            ValueRef::Blob(bytes) => Self::Blob(bytes),
        }
    }
}
