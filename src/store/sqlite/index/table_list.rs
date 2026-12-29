//! The statements of a [`ListPlan`]: lists answered from a kind's own table (ADR-011).

pub(super) mod value_counts;

use std::fmt::Write as _;

use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, params_from_iter};

use super::{
    Statement, columns_of_kind, deleted_condition, index_value, matching_items, placeholders,
    push_write_conditions, sql_value, sql_values,
};
use crate::page::{IndexValue, SortPlace};
use crate::query::Query;
use crate::store::index_plan::IndexContents;
use crate::store::index_plan::layout::{DeclaredIndex, FieldColumn, KeyColumn, KindTable};
use crate::store::index_plan::list::{
    Access, ColumnCondition, Filter, FilterTest, ItemSource, KeyBound, ListPart, ListPlan,
    OrderTerm,
};
use crate::{ItemId, Kind, Result};

struct SqliteIndex<'a>(&'a Connection);

impl IndexContents for SqliteIndex<'_> {
    fn table_of(&self, kind: &Kind) -> Result<Option<KindTable>> {
        let columns = columns_of_kind(self.0, kind)?;
        let Some(number) = columns.first().map(|(_, place)| place.table) else {
            return Ok(None);
        };
        let mut stmt = self.0.prepare_cached(
            "SELECT index_number, keys FROM declared_indexes WHERE table_number = ?1",
        )?;
        let rows = stmt.query_map([number], |r| Ok((r.get(0)?, r.get::<_, String>(1)?)))?;
        let mut indexes = Vec::new();
        for row in rows {
            let (number, keys) = row?;
            if let Some(keys) = KeyColumn::read(&keys) {
                indexes.push(DeclaredIndex { number, keys });
            }
        }
        Ok(Some(KindTable {
            number,
            columns: columns.into_iter().collect(),
            indexes,
        }))
    }

    fn holds_lists(&self, FieldColumn { table, column, .. }: FieldColumn) -> Result<bool> {
        Ok(self
            .0
            .prepare_cached(
                "SELECT EXISTS (SELECT 1 FROM element_index WHERE table_number = ?1 AND column_number = ?2)",
            )?
            .query_row([table, column], |r| r.get(0))?)
    }

    fn holds_element(
        &self,
        FieldColumn { table, column, .. }: FieldColumn,
        values: &[IndexValue],
    ) -> Result<bool> {
        let sql = format!(
            "SELECT EXISTS (SELECT 1 FROM element_index WHERE table_number = {table} AND column_number = {column}
                 AND deleted IN (0, 1) AND value IN ({}))",
            placeholders(values.len())
        );
        Ok(self
            .0
            .prepare_cached(&sql)?
            .query_row(params_from_iter(sql_values(values)), |r| r.get(0))?)
    }

    fn count_matches(&self, filter: &Filter, with_deleted: bool, up_to: i64) -> Result<i64> {
        let (items, args) = items_of(filter, with_deleted);
        let sql = format!("SELECT count(*) FROM (SELECT 1 FROM ({items}) LIMIT {up_to})");
        Ok(self
            .0
            .prepare_cached(&sql)?
            .query_row(params_from_iter(args), |r| r.get(0))?)
    }
}

/// The items the filter keeps, read alone.
fn items_of(filter: &Filter, with_deleted: bool) -> Statement {
    matching_items(&filter.any_of, with_deleted)
}

/// The terms of an `ORDER BY`, or of the index that has the order: a key's items without a value come last.
pub(super) fn key_terms(keys: &[KeyColumn]) -> String {
    keys.iter().fold(String::new(), |mut terms, key| {
        let n = key.column;
        let _ = write!(terms, "(c{n} IS NULL), c{n}{}, ", direction(*key));
        terms
    })
}

fn direction(key: KeyColumn) -> &'static str {
    if key.descending { " DESC" } else { "" }
}

fn order_terms(terms: &[OrderTerm]) -> String {
    terms.iter().fold(String::new(), |mut sql, term| {
        let _ = match term {
            OrderTerm::Value(key) => write!(sql, "f.c{}{}, ", key.column, direction(*key)),
            OrderTerm::ValueThenNothing(key) => {
                let n = key.column;
                write!(sql, "(f.c{n} IS NULL), f.c{n}{}, ", direction(*key))
            }
        };
        sql
    })
}

/// The bound on a row of the table, its arguments added to `args`. `declared`: as an index of the schema's has it, whose
/// first term for a key is whether there's no value.
fn bound_condition(bound: &KeyBound, declared: bool, args: &mut Vec<SqlValue>) -> String {
    let has_value = |key: &KeyColumn| {
        if declared {
            format!("(f.c{} IS NULL) = 0", key.column)
        } else {
            format!("f.c{} IS NOT NULL", key.column)
        }
    };
    let mut compared = |key: &KeyColumn, comparison: &str, value: &IndexValue| {
        args.push(sql_value(value.clone()));
        format!("{} AND f.c{} {comparison} ?", has_value(key), key.column)
    };
    match bound {
        // The column too, or SQLite sorts what is all null
        KeyBound::Is(key, IndexValue::Nothing) if declared => {
            format!("(f.c{0} IS NULL) = 1 AND f.c{0} IS NULL", key.column)
        }
        KeyBound::Is(key, IndexValue::Nothing) => format!("f.c{} IS NULL", key.column),
        KeyBound::Is(key, value) => compared(key, "=", value),
        KeyBound::HasValue(key) => has_value(key),
        KeyBound::IsPast(key, value) => {
            compared(key, if key.descending { "<" } else { ">" }, value)
        }
        KeyBound::HasLaterId(id) => {
            args.push(SqlValue::Text(id.to_string()));
            "f.item > ?".into()
        }
    }
}

/// The plan's statements, read one after another until the query's limit: each gives an item's ID, then its value for
/// each key.
///
/// # Errors
/// As [`ListPlan::of`].
pub(super) fn statements(conn: &Connection, query: &Query) -> Result<Vec<Statement>> {
    let Some(plan) = ListPlan::of(query, &SqliteIndex(conn))? else {
        return Ok(Vec::new());
    };
    let (from, args) = from_statement(query, &plan.source);
    let columns = plan.keys.iter().fold(String::new(), |mut columns, key| {
        let _ = write!(columns, ", f.c{}", key.column);
        columns
    });
    let base = format!("SELECT f.item{columns} {from}");
    let declared = matches!(plan.source.access, Access::Declared(_));
    Ok(plan
        .parts
        .iter()
        .map(|part| part_statement(part, declared, (&base, &args)))
        .collect())
}

fn part_statement(part: &ListPart, declared: bool, (base, args): (&str, &[SqlValue])) -> Statement {
    let mut args = args.to_vec();
    let within: Vec<String> = part
        .within
        .iter()
        .map(|bounds| {
            let bounds: Vec<String> = bounds
                .iter()
                .map(|bound| bound_condition(bound, declared, &mut args))
                .collect();
            bounds.join(" AND ")
        })
        .collect();
    let condition = match within.as_slice() {
        [] => String::new(),
        [one] => format!(" AND {one}"),
        several => format!(" AND (({}))", several.join(") OR (")),
    };
    let order = order_terms(&part.order);
    (format!("{base}{condition} ORDER BY {order}f.item"), args)
}

/// That a row's columns match one of the conditions, its arguments added to `args`.
fn row_condition(any_of: &[ColumnCondition], args: &mut Vec<SqlValue>) -> String {
    let mut matches = Vec::new();
    for ColumnCondition { column, condition } in any_of {
        if !condition.values.is_empty() {
            args.extend(sql_values(&condition.values));
            let values = placeholders(condition.values.len());
            matches.push(format!("f.c{} IN ({values})", column.column));
        }
        if condition.nothing {
            matches.push(format!("f.c{} IS NULL", column.column));
        }
    }
    format!("({})", matches.join(" OR "))
}

/// Where the query's items are read from, with every filter's condition: `FROM … WHERE …`, their rows as `f`.
fn from_statement(query: &Query, source: &ItemSource) -> Statement {
    let mut args = Vec::new();
    let table = source.table;
    let from = match source.access {
        Access::Declared(number) => {
            format!("fields_{table} f INDEXED BY fields_{table}_i{number}")
        }
        Access::Column(column) => format!("fields_{table} f INDEXED BY fields_{table}_c{column}"),
        Access::Matches(n) => {
            let (items, items_args) = items_of(&source.filters[n], query.with_deleted);
            args.extend(items_args);
            // CROSS JOIN: the few matches are read first, and each one's row looked up
            format!(
                "(SELECT DISTINCT item FROM ({items})) m CROSS JOIN fields_{table} f ON f.item = m.item"
            )
        }
        Access::Any => format!("fields_{table} f"),
    };
    // The + keeps SQLite from the columns' indexes, all of which begin with the tombstone
    let plus = if source.looks_items_up { "+" } else { "" };
    let mut wheres = vec![format!("{plus}f.{}", deleted_condition(query.with_deleted))];
    for (n, filter) in source.filters.iter().enumerate() {
        if source.access == Access::Matches(n) {
            continue;
        }
        wheres.push(match &filter.test {
            FilterTest::ColumnHasNothing(column) => format!("f.c{} IS NULL", column.column),
            FilterTest::ColumnHasOneOf(column, values) => {
                args.extend(sql_values(values));
                format!("f.c{} IN ({})", column.column, placeholders(values.len()))
            }
            FilterTest::RowMatchesACondition if source.access.has_the_order() => {
                row_condition(&filter.any_of, &mut args)
            }
            FilterTest::RowMatchesACondition | FilterTest::ItemIsAMatch => {
                let (items, items_args) = items_of(filter, query.with_deleted);
                args.extend(items_args);
                format!("f.item IN ({items})")
            }
        });
        // As the index's terms have it, for SQLite to seek by
        if let (Access::Declared(_), Some(column)) = (source.access, filter.column_of_one_value()) {
            let nothing = u8::from(matches!(filter.test, FilterTest::ColumnHasNothing(_)));
            wheres.push(format!("(f.c{column} IS NULL) = {nothing}"));
        }
    }
    if !query.writes.is_empty() {
        let mut writes = Vec::new();
        push_write_conditions(query, &mut writes, &mut args);
        wheres.push(format!(
            "EXISTS (SELECT 1 FROM item_index i WHERE i.id = f.item AND {})",
            writes.join(" AND ")
        ));
    }
    (format!("FROM {from} WHERE {}", wheres.join(" AND ")), args)
}

/// The first `limit` items of the statements, or all of them, each with its place in the order.
pub(super) fn read(
    conn: &Connection,
    query: &Query,
    limit: Option<u64>,
) -> Result<Vec<(ItemId, SortPlace)>> {
    let mut items = Vec::new();
    for statement in statements(conn, query)? {
        let left = limit.map(|limit| limit.saturating_sub(items.len() as u64));
        if left == Some(0) {
            break;
        }
        let (sql, args) = limited(statement, left);
        let mut stmt = conn.prepare_cached(&sql)?;
        let keys = stmt.column_count() - 1;
        let rows = stmt.query_map(params_from_iter(args), |r| {
            let values = (1..=keys)
                .map(|n| r.get(n).map(index_value))
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok((r.get::<_, String>(0)?, values))
        })?;
        for row in rows {
            let (id, values) = row?;
            let place = if keys == 0 {
                SortPlace::Time(None)
            } else {
                SortPlace::Fields(values)
            };
            if let Ok(id) = id.parse() {
                items.push((id, place));
            }
        }
    }
    Ok(items)
}

/// How many items [`read`] gives, counted by SQLite.
pub(super) fn count(conn: &Connection, query: &Query) -> Result<u64> {
    let mut count = 0;
    for statement in statements(conn, query)? {
        let left = query
            .limit
            .map(|limit| u64::from(limit).saturating_sub(count));
        let (sql, args) = limited(statement, left);
        let counted: i64 = conn
            .prepare_cached(&format!("SELECT count(*) FROM ({sql})"))?
            .query_row(params_from_iter(args), |r| r.get(0))?;
        count += counted.unsigned_abs();
    }
    Ok(count)
}

fn limited((mut sql, mut args): Statement, limit: Option<u64>) -> Statement {
    if let Some(limit) = limit {
        sql.push_str(" LIMIT ?");
        args.push(SqlValue::Integer(i64::try_from(limit).unwrap_or(i64::MAX)));
    }
    (sql, args)
}
