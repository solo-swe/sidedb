//! Lists answered from a kind's own table (ADR-011): in the order of its fields, or by ID with filters on them.
//!
//! SQLite has no statistics on a store, so what it reads from is chosen here ([`Access`]). A page in an index's order is
//! read in steps, nearest first, each a seek: one condition for "after this item" in keys of mixed directions would read
//! every row before it.

pub(super) mod value_counts;

use std::collections::BTreeMap;
use std::fmt::Write as _;

use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, params_from_iter};

use super::{
    FieldColumn, Statement, columns_of_kind, condition_statement, condition_values,
    push_write_conditions,
};
use crate::page::{SortPlace, SortValue};
use crate::query::{Order, Query};
use crate::{Error, ItemId, Kind, Result, SortKey};

/// How many matches of a filter are few enough to read them all and sort them, rather than to look for them along the
/// order's index: that reads the whole index when a page's worth isn't there.
const FEW_MATCHES: i64 = 1_000;

/// A key of an order or an index: its column, and its direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct KeyColumn {
    pub(super) column: i64,
    pub(super) descending: bool,
}

impl KeyColumn {
    fn past(self) -> &'static str {
        if self.descending { "<" } else { ">" }
    }

    fn direction(self) -> &'static str {
        if self.descending { " DESC" } else { "" }
    }

    /// As `declared_indexes` keeps the keys of an index: `2d 1a 0a`.
    pub(super) fn written(keys: &[Self]) -> String {
        let keys: Vec<String> = keys
            .iter()
            .map(|key| format!("{}{}", key.column, if key.descending { 'd' } else { 'a' }))
            .collect();
        keys.join(" ")
    }

    fn read(text: &str) -> Option<Vec<Self>> {
        text.split(' ')
            .map(|key| {
                let descending = key.ends_with('d');
                let column = key.strip_suffix(['a', 'd'])?.parse().ok()?;
                Some(Self { column, descending })
            })
            .collect()
    }

    /// The terms of an `ORDER BY`, or of the index that has the order: a key's items without a value come last.
    pub(super) fn terms(keys: &[Self], alias: &str) -> String {
        keys.iter().fold(String::new(), |mut terms, key| {
            let (n, direction) = (key.column, key.direction());
            let _ = write!(terms, "({alias}c{n} IS NULL), {alias}c{n}{direction}, ");
            terms
        })
    }
}

struct DeclaredIndex {
    number: i64,
    keys: Vec<KeyColumn>,
}

/// A kind's table, as the index says it is now.
struct KindTable {
    number: i64,
    columns: BTreeMap<String, FieldColumn>,
    indexes: Vec<DeclaredIndex>,
}

impl KindTable {
    fn read(conn: &Connection, kind: &Kind) -> Result<Option<Self>> {
        let columns: BTreeMap<_, _> = columns_of_kind(conn, kind)?.into_iter().collect();
        let Some(number) = columns.values().next().map(|place| place.table) else {
            return Ok(None);
        };
        let mut stmt = conn.prepare_cached(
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
        Ok(Some(Self {
            number,
            columns,
            indexes,
        }))
    }

    /// The column of each key.
    ///
    /// # Errors
    /// [`Error::InvalidArgument`] for a field there's no order by.
    fn keys(&self, kind: &Kind, keys: &[SortKey]) -> Result<Vec<KeyColumn>> {
        keys.iter()
            .map(|key| match self.columns.get(&key.field) {
                Some(place) if !place.list => Ok(KeyColumn {
                    column: place.column,
                    descending: key.descending,
                }),
                Some(_) => Err(refused(&format!("by {}, a list", key.field))),
                None => Err(not_a_column(kind, &key.field)),
            })
            .collect()
    }
}

fn refused(what: &str) -> Error {
    Error::InvalidArgument(format!("a list can't be ordered {what}"))
}

fn not_a_column(kind: &Kind, field: &str) -> Error {
    refused(&format!(
        "by {field}, which isn't an indexed or derived field of {kind}"
    ))
}

/// A condition of the query on a field.
struct Filter {
    column: i64,
    /// On a row of the kind's table, as `f`.
    predicate: Statement,
    /// The items it keeps, read alone.
    items: Statement,
    /// When all its items have one value in the column: whether that's none. An index can then begin with it.
    one_value: Option<bool>,
    /// Whether the predicate is that the item is one of `items`, not a condition on its column.
    looked_up: bool,
}

impl Filter {
    /// The query's filters; `None` when one can't match anything.
    fn all(conn: &Connection, query: &Query, table: &KindTable) -> Result<Option<Vec<Self>>> {
        let mut filters = Vec::new();
        for (field, condition) in &query.conditions {
            let Some(place) = table.columns.get(field) else {
                return Ok(None);
            };
            let mut items = Vec::new();
            let Some(statement) = condition_statement(conn, query, (field, condition), &mut items)?
            else {
                return Ok(None);
            };
            let (none, values) = condition_values(condition);
            let column = format!("f.c{}", place.column);
            // One condition on the column says it, unless some of its items are found elsewhere: by a list's elements
            // (few scalar fields hold lists, and those that don't are worth telling), or among those without a value
            let on_column = if values.is_empty() {
                Some(format!("{column} IS NULL"))
            } else if none || place.list || is_element(conn, *place, &values)? {
                None
            } else {
                let marks = vec!["?"; values.len()].join(", ");
                Some(format!("{column} IN ({marks})"))
            };
            filters.push(match on_column {
                Some(predicate) => Self {
                    column: place.column,
                    one_value: (values.len() <= 1).then_some(values.is_empty()),
                    predicate: (predicate, values),
                    items: (statement, items),
                    looked_up: false,
                },
                None => Self {
                    column: place.column,
                    one_value: None,
                    predicate: (format!("f.item IN ({statement})"), items.clone()),
                    items: (statement, items),
                    looked_up: true,
                },
            });
        }
        Ok(Some(filters))
    }

    fn matches_few(&self, conn: &Connection) -> Result<bool> {
        let (items, args) = &self.items;
        let sql = format!(
            "SELECT count(*) FROM (SELECT 1 FROM ({items}) LIMIT {})",
            FEW_MATCHES + 1
        );
        let found: i64 = conn
            .prepare_cached(&sql)?
            .query_row(params_from_iter(args), |r| r.get(0))?;
        Ok(found <= FEW_MATCHES)
    }
}

/// Whether any of `values` is an element of a list an item has in the column.
fn is_element(conn: &Connection, place: FieldColumn, values: &[SqlValue]) -> Result<bool> {
    let sql = format!(
        "SELECT EXISTS (SELECT 1 FROM element_index WHERE table_number = {} AND column_number = {}
             AND deleted IN (0, 1) AND value IN ({}))",
        place.table,
        place.column,
        vec!["?"; values.len()].join(", ")
    );
    Ok(conn
        .prepare_cached(&sql)?
        .query_row(params_from_iter(values), |r| r.get(0))?)
}

/// What a list is read from.
enum Access<'a> {
    /// An index the schema declares: the keys it begins with, each filtered to one value, then the order's.
    Declared(&'a DeclaredIndex),
    /// The index of the order's one key.
    Column,
    /// The items of a filter that has few, by its place among them, then sorted.
    Matches(usize),
    /// Whatever SQLite finds best, then sorted. By ID nothing is sorted: each column's index has its items by ID.
    Any,
}

impl<'a> Access<'a> {
    fn choose(
        conn: &Connection,
        query: &Query,
        table: &'a KindTable,
        (keys, filters): (&[KeyColumn], &[Filter]),
    ) -> Result<Self> {
        // Every index has the deleted items apart from the others: a list of both is sorted
        if keys.is_empty() || query.with_deleted {
            return Ok(Self::Any);
        }
        let declared = table
            .indexes
            .iter()
            .filter(|index| {
                index.keys.strip_suffix(keys).is_some_and(|before| {
                    before.iter().all(|key| {
                        filters
                            .iter()
                            .any(|f| f.column == key.column && f.one_value.is_some())
                    })
                })
            })
            .max_by_key(|index| index.keys.len());
        let begins_with = declared.map_or(&[][..], |index| {
            &index.keys[..index.keys.len() - keys.len()]
        });
        for (n, filter) in filters.iter().enumerate() {
            if !begins_with.iter().any(|key| key.column == filter.column)
                && filter.matches_few(conn)?
            {
                return Ok(Self::Matches(n));
            }
        }
        Ok(match declared {
            Some(index) => Self::Declared(index),
            None if keys.len() == 1 => Self::Column,
            None => Self::Any,
        })
    }
}

/// A part of the list: the items equal to the position's in its first `equal` keys, and then as `then` says.
#[derive(Clone, Copy)]
struct Step {
    equal: usize,
    then: StepItems,
}

#[derive(Clone, Copy)]
enum StepItems {
    All,
    /// Equal in every key, with a later ID.
    LaterIds,
    /// With a value for the next key: past the position's, when there is one.
    Values,
    /// With none for the next key.
    NoValue,
}

impl Step {
    /// The steps from the position, nearest first; all of the list without one.
    fn all(after: Option<&[SortValue]>, access: &Access<'_>) -> Vec<Self> {
        let step = |equal, then| Self { equal, then };
        let Some(values) = after else {
            return match access {
                // This index has the items without a value first
                Access::Column => vec![step(0, StepItems::Values), step(0, StepItems::NoValue)],
                _ => vec![step(0, StepItems::All)],
            };
        };
        let mut steps = vec![step(values.len(), StepItems::LaterIds)];
        for equal in (0..values.len()).rev() {
            if values[equal] != SortValue::Nothing {
                steps.push(step(equal, StepItems::Values));
                steps.push(step(equal, StepItems::NoValue));
            }
        }
        steps
    }

    /// Its condition on a row of the table, its arguments added to `args`. `declared`: as an index of the schema's has
    /// it, whose first term for a key is whether there's no value.
    fn condition(
        self,
        keys: &[KeyColumn],
        after: Option<(&[SortValue], ItemId)>,
        declared: bool,
        args: &mut Vec<SqlValue>,
    ) -> String {
        let has_none = |key: KeyColumn, none: bool| match (declared, none) {
            // The column too, or SQLite sorts what is all null
            (true, true) => format!("(f.c{0} IS NULL) = 1 AND f.c{0} IS NULL", key.column),
            (true, false) => format!("(f.c{} IS NULL) = 0", key.column),
            (false, true) => format!("f.c{} IS NULL", key.column),
            (false, false) => format!("f.c{} IS NOT NULL", key.column),
        };
        let mut parts = Vec::new();
        let (values, id) = after.map_or((&[][..], None), |(values, id)| (values, Some(id)));
        for (key, value) in keys.iter().zip(values).take(self.equal) {
            parts.push(has_none(*key, *value == SortValue::Nothing));
            if *value != SortValue::Nothing {
                parts.push(format!("f.c{} = ?", key.column));
                args.push(sql_value(value));
            }
        }
        match self.then {
            StepItems::All => {}
            StepItems::LaterIds => {
                parts.push("f.item > ?".into());
                args.extend(id.map(|id| SqlValue::Text(id.to_string())));
            }
            StepItems::Values => {
                let key = keys[self.equal];
                parts.push(has_none(key, false));
                if let Some(value) = values.get(self.equal) {
                    parts.push(format!("f.c{} {} ?", key.column, key.past()));
                    args.push(sql_value(value));
                }
            }
            StepItems::NoValue => parts.push(has_none(keys[self.equal], true)),
        }
        parts.join(" AND ")
    }

    /// The order of its items: by the keys they differ in.
    fn order(self, keys: &[KeyColumn]) -> String {
        let (first, rest) = match self.then {
            StepItems::All => (String::new(), keys),
            StepItems::LaterIds => (String::new(), &[][..]),
            StepItems::Values => {
                let key = keys[self.equal];
                (
                    format!("f.c{}{}, ", key.column, key.direction()),
                    &keys[self.equal + 1..],
                )
            }
            StepItems::NoValue => (String::new(), &keys[self.equal + 1..]),
        };
        format!("{first}{}f.item", KeyColumn::terms(rest, "f."))
    }
}

fn sql_value(value: &SortValue) -> SqlValue {
    match value {
        SortValue::Nothing => SqlValue::Null,
        SortValue::Integer(n) => SqlValue::Integer(*n),
        SortValue::Real(bits) => SqlValue::Real(f64::from_bits(*bits)),
        SortValue::Text(text) => SqlValue::Text(text.clone()),
        SortValue::Compound => SqlValue::Blob(Vec::new()),
    }
}

fn sort_value(value: SqlValue) -> SortValue {
    match value {
        SqlValue::Null => SortValue::Nothing,
        SqlValue::Integer(n) => SortValue::Integer(n),
        SqlValue::Real(n) => SortValue::Real(n.to_bits()),
        SqlValue::Text(text) => SortValue::Text(text),
        SqlValue::Blob(_) => SortValue::Compound,
    }
}

/// Whether the query is answered here: those by fields, and those by ID of a kind with filters on its fields.
pub(super) fn answers(query: &Query) -> bool {
    match &query.order {
        Order::By(_) => true,
        Order::Id => query.kind.is_some() && !query.conditions.is_empty(),
        _ => false,
    }
}

/// The query's statements, read one after another until its limit: each gives an item's ID, then its value for each key.
///
/// # Errors
/// [`Error::InvalidArgument`] for a position made in another order, and an order there can't be ([`Order::by`]).
pub(super) fn statements(conn: &Connection, query: &Query) -> Result<Vec<Statement>> {
    let after = query
        .after
        .as_ref()
        .map(|position| position.in_fields(&query.order))
        .transpose()?;
    let Some(kind) = &query.kind else {
        return Err(refused("by fields without a kind: they are one kind's"));
    };
    let by = match &query.order {
        Order::By(keys) if keys.is_empty() => return Err(refused("by no field")),
        Order::By(keys) => keys.as_slice(),
        _ => &[],
    };
    if let Some(twice) = (1..by.len()).find(|n| by[..*n].iter().any(|k| k.field == by[*n].field)) {
        return Err(refused(&format!("by {} twice", by[twice].field)));
    }
    let Some(table) = KindTable::read(conn, kind)? else {
        return by
            .first()
            .map_or(Ok(Vec::new()), |key| Err(not_a_column(kind, &key.field)));
    };
    let keys = table.keys(kind, by)?;
    let Some(filters) = Filter::all(conn, query, &table)? else {
        return Ok(Vec::new());
    };
    let access = Access::choose(conn, query, &table, (&keys, &filters))?;
    let (from, args) = from_statement(query, &table, (&keys, &filters), &access);
    let columns = keys.iter().fold(String::new(), |mut columns, key| {
        let _ = write!(columns, ", f.c{}", key.column);
        columns
    });
    let base = format!("SELECT f.item{columns} {from}");
    let steps = Step::all(after.map(|(values, _)| values), &access);
    let declared = matches!(access, Access::Declared(_));
    if declared || matches!(access, Access::Column) {
        return Ok(steps
            .into_iter()
            .map(|step| {
                let mut args = args.clone();
                let condition = step.condition(&keys, after, declared, &mut args);
                (with_condition(&base, &condition, &step.order(&keys)), args)
            })
            .collect());
    }
    // Sorted in any case: one statement
    let mut args = args;
    let conditions: Vec<String> = steps
        .iter()
        .map(|step| step.condition(&keys, after, false, &mut args))
        .filter(|condition| !condition.is_empty())
        .collect();
    let condition = match conditions.as_slice() {
        [] => String::new(),
        [one] => one.clone(),
        several => format!("(({}))", several.join(") OR (")),
    };
    let order = Step {
        equal: 0,
        then: StepItems::All,
    }
    .order(&keys);
    Ok(vec![(with_condition(&base, &condition, &order), args)])
}

fn with_condition(base: &str, condition: &str, order: &str) -> String {
    let and = if condition.is_empty() { "" } else { " AND " };
    format!("{base}{and}{condition} ORDER BY {order}")
}

/// Where the query's items are read from, with every filter's condition: `FROM … WHERE …`, their rows as `f`.
fn from_statement(
    query: &Query,
    table: &KindTable,
    (keys, filters): (&[KeyColumn], &[Filter]),
    access: &Access<'_>,
) -> Statement {
    let mut args = Vec::new();
    let number = table.number;
    let from = match access {
        Access::Declared(index) => {
            format!(
                "fields_{number} f INDEXED BY fields_{number}_i{}",
                index.number
            )
        }
        Access::Column => {
            format!(
                "fields_{number} f INDEXED BY fields_{number}_c{}",
                keys[0].column
            )
        }
        Access::Matches(n) => {
            let (items, items_args) = &filters[*n].items;
            args.extend(items_args.iter().cloned());
            // CROSS JOIN: the few matches are read first, and each one's row looked up
            format!(
                "(SELECT DISTINCT item FROM ({items})) m CROSS JOIN fields_{number} f ON f.item = m.item"
            )
        }
        Access::Any => format!("fields_{number} f"),
    };
    // By ID, SQLite would walk every item of the kind in a column's index and look for it among a filter's items. The +
    // keeps it from those indexes, all of which begin with the tombstone, so it looks the filter's items up instead
    let look_up = keys.is_empty() && filters.iter().any(|filter| filter.looked_up);
    let plus = if look_up { "+" } else { "" };
    let mut wheres = vec![format!("{plus}f.{}", super::deleted_condition(query))];
    for (n, filter) in filters.iter().enumerate() {
        if matches!(access, Access::Matches(few) if *few == n) {
            continue;
        }
        let (condition, condition_args) = &filter.predicate;
        wheres.push(condition.clone());
        args.extend(condition_args.iter().cloned());
        // As the index's terms have it, for SQLite to seek by
        if let (Access::Declared(_), Some(none)) = (access, filter.one_value) {
            wheres.push(format!(
                "(f.c{} IS NULL) = {}",
                filter.column,
                u8::from(none)
            ));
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
                .map(|n| r.get(n).map(sort_value))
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
