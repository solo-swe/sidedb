//! How many of a query's items have each value of a field (ADR-011, decision 7): grouped by SQLite, from the field's
//! column, and from the elements of its lists.

use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, params_from_iter};

use super::{
    Access, FieldColumn, Filter, KindTable, from_statement, limited, sort_value, sql_value,
};
use crate::page::SortValue;
use crate::query::CountQuery;
use crate::store::sqlite::index::{Statement, deleted_condition};
use crate::{Error, Result};

/// The first `limit` values, or all of them, each with its number of items, in order; then the number of items with
/// nothing in the field, when there are any. The query's own limit is the caller's to pass.
///
/// # Errors
/// [`Error::InvalidArgument`] for a query without a kind, or with a limit or a position of its own; for a field with no
/// column; for a position in the values of another field.
pub(in crate::store) fn read(
    conn: &Connection,
    query: &CountQuery,
    limit: Option<u64>,
) -> Result<Vec<(SortValue, u64)>> {
    let mut counts = Vec::new();
    let Some((values, nothing)) = statements(conn, query)? else {
        return Ok(counts);
    };
    let (sql, args) = limited(values, limit);
    let mut stmt = conn.prepare_cached(&sql)?;
    let rows = stmt.query_map(params_from_iter(args), |r| {
        Ok((sort_value(r.get(0)?), r.get::<_, i64>(1)?))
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
            counts.push((SortValue::Nothing, count.unsigned_abs()));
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
    let after = query
        .after
        .as_ref()
        .map(|position| position.in_values(&query.field))
        .transpose()?;
    let (items, field) = (&query.items, &query.field);
    if items.limit.is_some() || items.after.is_some() {
        return Err(Error::InvalidArgument(
            "a count by value is of every item its query matches: a limit or a position is the CountQuery's own".into(),
        ));
    }
    let Some(kind) = &items.kind else {
        return Err(Error::InvalidArgument(format!(
            "a count by {field} is of one kind's items: its query names none"
        )));
    };
    let table = KindTable::read(conn, kind)?;
    let Some((table, place)) = table.and_then(|table| {
        let place = *table.columns.get(field)?;
        Some((table, place))
    }) else {
        return Err(Error::InvalidArgument(format!(
            "there is no count by {field}: it isn't an indexed or derived field of {kind}"
        )));
    };
    // Nothing comes after the items with no value
    if after == Some(&SortValue::Nothing) {
        return Ok(None);
    }
    let Some(filters) = Filter::all(conn, items, &table)? else {
        return Ok(None);
    };
    let counted = CountedItems {
        from: from_statement(items, &table, (&[], &filters), &Access::Any),
        every: filters.is_empty() && items.writes.is_empty(),
        few: few(conn, &filters)?,
        deleted: deleted_condition(items),
    };
    let values = counted.values(conn, place, after)?;
    let (from, args) = counted.from;
    let nothing = format!("SELECT count(*) {from} AND f.c{} IS NULL", place.column);
    Ok(Some((values, (nothing, args))))
}

/// Whether a filter keeps few items, to start from.
fn few(conn: &Connection, filters: &[Filter]) -> Result<bool> {
    for filter in filters {
        if filter.matches_few(conn)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The items a count is of.
struct CountedItems {
    /// As [`from_statement`] gives it.
    from: Statement,
    /// Whether they are all of the kind's.
    every: bool,
    few: bool,
    deleted: &'static str,
}

impl CountedItems {
    /// Each value after the position with its number of items, by value.
    fn values(
        &self,
        conn: &Connection,
        place: FieldColumn,
        after: Option<&SortValue>,
    ) -> Result<Statement> {
        let after = after.map(sql_value);
        if place.list {
            let (sql, args) = self.by_element(place, after);
            return Ok((format!("{sql} ORDER BY 1"), args));
        }
        let (sql, mut args) = self.by_column(place, after.clone());
        // Few scalar fields hold a list: without one, SQLite counts value by value, up to the limit
        let lists: bool = conn
            .prepare_cached(
                "SELECT EXISTS (SELECT 1 FROM element_index WHERE table_number = ?1 AND column_number = ?2)",
            )?
            .query_row([place.table, place.column], |r| r.get(0))?;
        if !lists {
            return Ok((format!("{sql} ORDER BY 1"), args));
        }
        let (elements, elements_args) = self.by_element(place, after);
        args.extend(elements_args);
        Ok((
            format!(
                "SELECT value, sum(items) FROM ({sql} UNION ALL {elements}) GROUP BY value ORDER BY value"
            ),
            args,
        ))
    }

    fn by_column(&self, place: FieldColumn, after: Option<SqlValue>) -> Statement {
        // Along the column's index when every item counts; else the + keeps SQLite from it, to start from a filter's
        let plus = if self.every { "" } else { "+" };
        let column = format!("{plus}f.c{}", place.column);
        let (from, mut args) = self.from.clone();
        let mut past = String::new();
        if let Some(value) = after {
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

    fn by_element(&self, place: FieldColumn, after: Option<SqlValue>) -> Statement {
        let elements = format!(
            "e.table_number = {} AND e.column_number = {} AND e.{}",
            place.table, place.column, self.deleted
        );
        let past = if after.is_some() {
            " AND e.value > ?"
        } else {
            ""
        };
        let (from, from_args) = self.from.clone();
        let mut args = Vec::new();
        let sql = if self.every {
            args.extend(after);
            format!("FROM element_index e WHERE {elements}{past} GROUP BY e.value")
        } else if self.few {
            // CROSS JOIN: the few items are read first, and each one's elements looked up
            args.extend(from_args);
            args.extend(after);
            format!(
                "FROM (SELECT f.item {from}) m CROSS JOIN element_index e INDEXED BY element_index_item
                     ON e.item = m.item WHERE {elements}{past} GROUP BY +e.value"
            )
        } else {
            args.extend(after);
            args.extend(from_args);
            format!(
                "FROM element_index e WHERE {elements}{past} AND e.item IN (SELECT f.item {from}) GROUP BY e.value"
            )
        };
        (
            format!("SELECT e.value AS value, count(*) AS items {sql}"),
            args,
        )
    }
}
