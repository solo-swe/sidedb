//! The statements of a [`CountPlan`]: a query's items grouped by SQLite, by a field's values.

use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, params_from_iter};

use super::{SqliteIndex, from_statement, limited};
use crate::Result;
use crate::page::IndexValue;
use crate::query::CountQuery;
use crate::store::index_plan::count::{CountPlan, CountedValues, ElementSource};
use crate::store::sqlite::index::{Statement, deleted_condition, index_value, sql_value};

/// The first `limit` values, or all of them, each with its number of items, in order; then the number of items with
/// nothing in the field, when there are any. The query's own limit is the caller's to pass.
///
/// # Errors
/// As [`CountPlan::of`].
pub(in crate::store) fn read(
    conn: &Connection,
    query: &CountQuery,
    limit: Option<u64>,
) -> Result<Vec<(IndexValue, u64)>> {
    let mut counts = Vec::new();
    let Some((values, nothing)) = statements(conn, query)? else {
        return Ok(counts);
    };
    let (sql, args) = limited(values, limit);
    let mut stmt = conn.prepare_cached(&sql)?;
    let rows = stmt.query_map(params_from_iter(args), |r| {
        Ok((index_value(r.get(0)?), r.get::<_, i64>(1)?))
    })?;
    for row in rows {
        let (value, count) = row?;
        counts.push((value, count.unsigned_abs()));
    }
    if limit.is_none_or(|limit| (counts.len() as u64) < limit) {
        let (sql, args) = nothing;
        let count: i64 = conn
            .prepare_cached(&sql)?
            .query_row(params_from_iter(args), |r| r.get(0))?;
        if count > 0 {
            counts.push((IndexValue::Nothing, count.unsigned_abs()));
        }
    }
    Ok(counts)
}

/// The statement that counts the items of each value, and the one that counts those with nothing in the field; `None`
/// when there is nothing to count.
///
/// # Errors
/// As [`read`].
pub(in crate::store) fn statements(
    conn: &Connection,
    query: &CountQuery,
) -> Result<Option<(Statement, Statement)>> {
    let Some(plan) = CountPlan::of(query, &SqliteIndex(conn))? else {
        return Ok(None);
    };
    let items = CountedItems {
        from: from_statement(&query.items, &plan.source),
        deleted: deleted_condition(query.items.with_deleted),
        plan,
    };
    let values = items.values();
    let (from, args) = items.from;
    let column = items.plan.column.column;
    let nothing = format!("SELECT count(*) {from} AND f.c{column} IS NULL");
    Ok(Some((values, (nothing, args))))
}

struct CountedItems {
    plan: CountPlan,
    /// As [`from_statement`] gives it.
    from: Statement,
    deleted: &'static str,
}

impl CountedItems {
    /// Each value after the position with its number of items, by value.
    fn values(&self) -> Statement {
        let (sql, args) = match self.plan.values {
            CountedValues::Column => self.by_column(),
            CountedValues::Elements(source) => self.by_element(source),
            CountedValues::Both(source) => {
                let (column, mut args) = self.by_column();
                let (elements, elements_args) = self.by_element(source);
                args.extend(elements_args);
                return (
                    format!(
                        "SELECT value, sum(items) FROM ({column} UNION ALL {elements}) GROUP BY value ORDER BY value"
                    ),
                    args,
                );
            }
        };
        (format!("{sql} ORDER BY 1"), args)
    }

    fn after(&self) -> Option<SqlValue> {
        self.plan.after.clone().map(sql_value)
    }

    fn by_column(&self) -> Statement {
        // The + keeps SQLite from the column's index, to start from a filter's
        let plus = if self.plan.every_item { "" } else { "+" };
        let column = format!("{plus}f.c{}", self.plan.column.column);
        let (from, mut args) = self.from.clone();
        let mut past = String::new();
        if let Some(value) = self.after() {
            past = format!(" AND {column} > ?");
            args.push(value);
        }
        // Below an empty blob: neither null nor a list's or a map's mark
        (
            format!(
                "SELECT {column} AS value, count(*) AS items {from}{past} AND {column} < x'' GROUP BY {column}"
            ),
            args,
        )
    }

    fn by_element(&self, source: ElementSource) -> Statement {
        let elements = format!(
            "e.table_number = {} AND e.column_number = {} AND e.{}",
            self.plan.column.table, self.plan.column.column, self.deleted
        );
        let after = self.after();
        let past = if after.is_some() {
            " AND e.value > ?"
        } else {
            ""
        };
        let (from, from_args) = self.from.clone();
        let mut args = Vec::new();
        let sql = match source {
            ElementSource::TheColumn => {
                args.extend(after);
                format!("FROM element_index e WHERE {elements}{past} GROUP BY e.value")
            }
            ElementSource::FewItems => {
                // CROSS JOIN: the few items are read first, and each one's elements looked up
                args.extend(from_args);
                args.extend(after);
                format!(
                    "FROM (SELECT f.item {from}) m CROSS JOIN element_index e INDEXED BY element_index_item
                     ON e.item = m.item WHERE {elements}{past} GROUP BY +e.value"
                )
            }
            ElementSource::TheColumnFiltered => {
                args.extend(after);
                args.extend(from_args);
                format!(
                    "FROM element_index e WHERE {elements}{past} AND e.item IN (SELECT f.item {from}) GROUP BY e.value"
                )
            }
        };
        (
            format!("SELECT e.value AS value, count(*) AS items {sql}"),
            args,
        )
    }
}
