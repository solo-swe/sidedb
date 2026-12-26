//! How many of a query's items have each value of a field (ADR-011, decision 7): counted by the field's column, by the
//! elements of its lists, or by both.

use super::IndexContents;
use super::layout::FieldColumn;
use super::list::{Filter, ItemSource};
use crate::page::IndexValue;
use crate::query::{CountQuery, Query};
use crate::{Error, Result};

/// What a list's elements are read from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ElementSource {
    /// Every element of the column, as every item of the kind counts.
    TheColumn,
    /// The query's few items, each one's elements looked up.
    FewItems,
    /// The column's elements, each one's item looked for among the query's.
    TheColumnFiltered,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CountedValues {
    Column,
    Elements(ElementSource),
    Both(ElementSource),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CountPlan {
    pub(crate) source: ItemSource,
    pub(crate) column: FieldColumn,
    pub(crate) values: CountedValues,
    /// Whether every item of the kind counts: SQLite then reads the column's index, value by value.
    pub(crate) every_item: bool,
    pub(crate) after: Option<IndexValue>,
}

impl CountPlan {
    /// `None` when there is nothing to count.
    ///
    /// # Errors
    /// [`Error::InvalidArgument`] for a query without a kind, or with a limit or a position of its own; for a field with
    /// no column; for a position in the values of another field.
    pub(crate) fn of(query: &CountQuery, index: &dyn IndexContents) -> Result<Option<Self>> {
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
        let table = index.table_of(kind)?;
        let Some((table, column)) = table.and_then(|table| {
            let column = *table.columns.get(field)?;
            Some((table, column))
        }) else {
            return Err(Error::InvalidArgument(format!(
                "there is no count by {field}: it isn't an indexed or derived field of {kind}"
            )));
        };
        // Nothing comes after the items with no value
        if after == Some(&IndexValue::Nothing) {
            return Ok(None);
        }
        let Some(filters) = Filter::all(items, &table, index)? else {
            return Ok(None);
        };
        let every_item = filters.is_empty() && items.writes.is_empty();
        let elements = || ElementSource::choose(items, (every_item, &filters), index);
        let values = if column.list {
            CountedValues::Elements(elements()?)
        } else if index.holds_lists(column)? {
            CountedValues::Both(elements()?)
        } else {
            CountedValues::Column
        };
        Ok(Some(Self {
            source: ItemSource::by_id(table.number, filters),
            column,
            values,
            every_item,
            after: after.cloned(),
        }))
    }
}

impl ElementSource {
    fn choose(
        items: &Query,
        (every_item, filters): (bool, &[Filter]),
        index: &dyn IndexContents,
    ) -> Result<Self> {
        if every_item {
            return Ok(Self::TheColumn);
        }
        for filter in filters {
            if filter.matches_few(items, index)? {
                return Ok(Self::FewItems);
            }
        }
        Ok(Self::TheColumnFiltered)
    }
}

#[cfg(test)]
mod tests;
