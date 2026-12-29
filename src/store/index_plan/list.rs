//! Lists answered from a kind's own table: in the order of its fields, or by ID with filters on them.
//!
//! A page in an index's order is read in steps, nearest first, each a seek: one condition for "after this item" in keys
//! of mixed directions would read every row before it.

use super::IndexContents;
use super::layout::{
    DeclaredIndex, FieldColumn, KeyColumn, KindTable, not_a_column, refused_order,
};
use crate::page::IndexValue;
use crate::query::{Condition, Order, Query, WantedValue};
use crate::{ItemId, Result, Scalar};

/// How many matches of a filter are few enough to read them all and sort them, rather than to look for them along the
/// order's index: that reads the whole index when a page's worth isn't there.
const FEW_MATCHES: i64 = 1_000;

/// Whether the query is answered from its kind's table: those by fields, and those by ID of a kind with filters on its
/// fields.
pub(crate) fn reads_a_kinds_table(query: &Query) -> bool {
    match &query.order {
        Order::By(_) => true,
        Order::Id => query.kind.is_some() && !query.conditions.is_empty(),
        _ => false,
    }
}

/// The values a condition matches, a list or a map being none, and whether it matches a field with nothing in it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ValueCondition {
    pub(crate) nothing: bool,
    pub(crate) values: Vec<IndexValue>,
}

impl ValueCondition {
    fn of(wanted: &WantedValue) -> Self {
        let scalars = match wanted {
            WantedValue::Equal(value) => std::slice::from_ref(value),
            WantedValue::OneOf(values) => values.as_slice(),
            WantedValue::Nothing => &[Scalar::Null],
        };
        let (nothing, values): (Vec<_>, Vec<_>) = scalars
            .iter()
            .filter_map(IndexValue::of_scalar)
            .partition(|value| *value == IndexValue::Nothing);
        Self {
            nothing: !nothing.is_empty(),
            values,
        }
    }

    fn matches_no_item(&self) -> bool {
        !self.nothing && self.values.is_empty()
    }

    fn or(&mut self, other: Self) {
        self.nothing |= other.nothing;
        self.values.extend(other.values);
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ColumnCondition {
    pub(crate) column: FieldColumn,
    pub(crate) condition: ValueCondition,
}

impl ColumnCondition {
    /// What an item matches one of to match one of `conditions`, each column once however many conditions are on its field:
    /// none when no item can. `columns_of` gives the columns that hold a field.
    pub(crate) fn any_of(
        conditions: &[Condition],
        columns_of: impl Fn(&str) -> Result<Vec<FieldColumn>>,
    ) -> Result<Vec<Self>> {
        let mut any_of: Vec<Self> = Vec::new();
        for Condition { field, wanted } in conditions {
            let condition = ValueCondition::of(wanted);
            if condition.matches_no_item() {
                continue;
            }
            for column in columns_of(field)? {
                match any_of.iter_mut().find(|other| other.column == column) {
                    Some(same_column) => same_column.condition.or(condition.clone()),
                    None => any_of.push(Self {
                        column,
                        condition: condition.clone(),
                    }),
                }
            }
        }
        Ok(any_of)
    }
}

/// How a row of the kind's table is told to be one the filter keeps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum FilterTest {
    ColumnHasNothing(FieldColumn),
    ColumnHasOneOf(FieldColumn, Vec<IndexValue>),
    /// Its columns match one of the filter's conditions. No index has those items together, so its item is looked for
    /// among the filter's, read alone, unless the rows are read along the order's index.
    RowMatchesACondition,
    /// Its item is one of the filter's, read alone: some are found by a list's elements.
    ItemIsAMatch,
}

impl FilterTest {
    fn of(any_of: &[ColumnCondition], index: &dyn IndexContents) -> Result<Self> {
        for ColumnCondition { column, condition } in any_of {
            // Few scalar fields hold lists, and those that don't are worth telling
            if !condition.values.is_empty()
                && (column.list || index.holds_element(*column, &condition.values)?)
            {
                return Ok(Self::ItemIsAMatch);
            }
        }
        Ok(match any_of {
            [ColumnCondition { column, condition }] if condition.values.is_empty() => {
                Self::ColumnHasNothing(*column)
            }
            [ColumnCondition { column, condition }] if !condition.nothing => {
                Self::ColumnHasOneOf(*column, condition.values.clone())
            }
            _ => Self::RowMatchesACondition,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Filter {
    /// One at least; an item the filter keeps matches one of them.
    pub(crate) any_of: Vec<ColumnCondition>,
    pub(crate) test: FilterTest,
}

impl Filter {
    /// The query's filters; `None` when one matches no item.
    pub(super) fn all(
        query: &Query,
        table: &KindTable,
        index: &dyn IndexContents,
    ) -> Result<Option<Vec<Self>>> {
        let mut filters = Vec::new();
        for conditions in &query.conditions {
            let any_of = ColumnCondition::any_of(conditions, |field| {
                Ok(table.columns.get(field).copied().into_iter().collect())
            })?;
            if any_of.is_empty() {
                return Ok(None);
            }
            let test = FilterTest::of(&any_of, index)?;
            filters.push(Self { any_of, test });
        }
        Ok(Some(filters))
    }

    /// The column all its items have one thing in, when there is one: an index can then begin with it.
    pub(crate) fn column_of_one_value(&self) -> Option<i64> {
        match &self.test {
            FilterTest::ColumnHasNothing(column) => Some(column.column),
            FilterTest::ColumnHasOneOf(column, values) if values.len() == 1 => Some(column.column),
            FilterTest::ColumnHasOneOf(..)
            | FilterTest::RowMatchesACondition
            | FilterTest::ItemIsAMatch => None,
        }
    }

    fn is_told_by_its_items(&self) -> bool {
        matches!(
            self.test,
            FilterTest::RowMatchesACondition | FilterTest::ItemIsAMatch
        )
    }

    fn is_only_on(&self, column: i64) -> bool {
        self.any_of.iter().all(|on| on.column.column == column)
    }

    pub(super) fn matches_few(&self, query: &Query, index: &dyn IndexContents) -> Result<bool> {
        let found = index.count_matches(self, query.with_deleted, FEW_MATCHES + 1)?;
        Ok(found <= FEW_MATCHES)
    }
}

/// What a list is read from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Access {
    /// An index the schema declares, by its number: the keys it begins with, each filtered to one value, then the
    /// order's.
    Declared(i64),
    /// The index of the order's one key, by its column.
    Column(i64),
    /// The items of a filter that has few, by its place among them, then sorted.
    Matches(usize),
    /// Whatever SQLite finds best, then sorted. By ID nothing is sorted: each column's index has its items by ID.
    Any,
}

impl Access {
    fn choose(
        query: &Query,
        table: &KindTable,
        (keys, filters): (&[KeyColumn], &[Filter]),
        index: &dyn IndexContents,
    ) -> Result<Self> {
        // Every index has the deleted items apart from the others: a list of both is sorted
        if keys.is_empty() || query.with_deleted {
            return Ok(Self::Any);
        }
        let keeps_one = |key: &KeyColumn| {
            filters
                .iter()
                .any(|filter| filter.column_of_one_value() == Some(key.column))
        };
        let declared: Option<(&DeclaredIndex, &[KeyColumn])> = table
            .indexes
            .iter()
            .filter_map(|index| Some((index, index.keys.strip_suffix(keys)?)))
            .filter(|(_, begins_with)| begins_with.iter().all(keeps_one))
            .max_by_key(|(_, begins_with)| begins_with.len());
        let begins_with = declared.map_or(&[][..], |(_, begins_with)| begins_with);
        for (n, filter) in filters.iter().enumerate() {
            let in_the_index = begins_with.iter().any(|key| filter.is_only_on(key.column));
            if !in_the_index && filter.matches_few(query, index)? {
                return Ok(Self::Matches(n));
            }
        }
        Ok(match (declared, keys) {
            (Some((index, _)), _) => Self::Declared(index.number),
            (None, [key]) => Self::Column(key.column),
            (None, _) => Self::Any,
        })
    }

    pub(crate) fn has_the_order(self) -> bool {
        matches!(self, Self::Declared(_) | Self::Column(_))
    }
}

/// What a row holds for a key, or its item's ID, to be in a part of a list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum KeyBound {
    Is(KeyColumn, IndexValue),
    HasValue(KeyColumn),
    /// With a value further on in the key's direction.
    IsPast(KeyColumn, IndexValue),
    HasLaterId(ItemId),
}

/// A term of an order; the item's ID always comes after the last.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OrderTerm {
    /// Every item has a value for the key.
    Value(KeyColumn),
    /// Those with nothing for the key come last.
    ValueThenNothing(KeyColumn),
}

/// A part of the list: the items equal to the position's in its first `equal` keys, and then as `then` says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Step {
    equal: usize,
    then: StepItems,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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
    const WHOLE_LIST: Self = Self {
        equal: 0,
        then: StepItems::All,
    };

    /// The steps from the position, nearest first; all of the list without one.
    fn all(after: Option<&[IndexValue]>, access: Access) -> Vec<Self> {
        let step = |equal, then| Self { equal, then };
        let Some(values) = after else {
            return match access {
                // This index has the items without a value first
                Access::Column(_) => {
                    vec![step(0, StepItems::Values), step(0, StepItems::NoValue)]
                }
                _ => vec![Self::WHOLE_LIST],
            };
        };
        let mut steps = vec![step(values.len(), StepItems::LaterIds)];
        for equal in (0..values.len()).rev() {
            if values[equal] != IndexValue::Nothing {
                steps.push(step(equal, StepItems::Values));
                steps.push(step(equal, StepItems::NoValue));
            }
        }
        steps
    }

    fn bounds(self, keys: &[KeyColumn], after: Option<(&[IndexValue], ItemId)>) -> Vec<KeyBound> {
        let values = after.map_or(&[][..], |(values, _)| values);
        let mut bounds: Vec<KeyBound> = keys
            .iter()
            .zip(values)
            .take(self.equal)
            .map(|(key, value)| KeyBound::Is(*key, value.clone()))
            .collect();
        bounds.extend(match self.then {
            StepItems::All => None,
            StepItems::LaterIds => after.map(|(_, id)| KeyBound::HasLaterId(id)),
            StepItems::Values => Some(match values.get(self.equal) {
                Some(value) => KeyBound::IsPast(keys[self.equal], value.clone()),
                None => KeyBound::HasValue(keys[self.equal]),
            }),
            StepItems::NoValue => Some(KeyBound::Is(keys[self.equal], IndexValue::Nothing)),
        });
        bounds
    }

    /// By the keys its items differ in.
    fn order(self, keys: &[KeyColumn]) -> Vec<OrderTerm> {
        let (first, rest) = match self.then {
            StepItems::All => (None, keys),
            StepItems::LaterIds => (None, &[][..]),
            StepItems::Values => (Some(keys[self.equal]), &keys[self.equal + 1..]),
            StepItems::NoValue => (None, &keys[self.equal + 1..]),
        };
        first
            .map(OrderTerm::Value)
            .into_iter()
            .chain(rest.iter().copied().map(OrderTerm::ValueThenNothing))
            .collect()
    }
}

/// What one statement reads of a list: the items within all of the bounds of any set, every item without a set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ListPart {
    pub(crate) within: Vec<Vec<KeyBound>>,
    pub(crate) order: Vec<OrderTerm>,
}

impl ListPart {
    /// One for each step along an index that has the order; else one, sorted in any case.
    fn all(
        keys: &[KeyColumn],
        after: Option<(&[IndexValue], ItemId)>,
        access: Access,
    ) -> Vec<Self> {
        let steps = Step::all(after.map(|(values, _)| values), access);
        let within = |steps: &[Step]| -> Vec<Vec<KeyBound>> {
            steps
                .iter()
                .map(|step| step.bounds(keys, after))
                .filter(|bounds| !bounds.is_empty())
                .collect()
        };
        if access.has_the_order() {
            steps
                .iter()
                .map(|step| Self {
                    within: within(&[*step]),
                    order: step.order(keys),
                })
                .collect()
        } else {
            vec![Self {
                within: within(&steps),
                order: Step::WHOLE_LIST.order(keys),
            }]
        }
    }
}

/// The items of a kind's table a query keeps, and where they are read from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ItemSource {
    pub(crate) table: i64,
    pub(crate) access: Access,
    pub(crate) filters: Vec<Filter>,
    /// By ID, SQLite would walk every item of the kind in a column's index and look for it among a filter's items: they
    /// are to be read first, and each one's row looked up.
    pub(crate) looks_items_up: bool,
}

impl ItemSource {
    pub(super) fn by_id(table: i64, filters: Vec<Filter>) -> Self {
        Self {
            table,
            access: Access::Any,
            looks_items_up: filters.iter().any(Filter::is_told_by_its_items),
            filters,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ListPlan {
    pub(crate) source: ItemSource,
    pub(crate) keys: Vec<KeyColumn>,
    /// Read one after another until the list's limit.
    pub(crate) parts: Vec<ListPart>,
}

impl ListPlan {
    /// `None` when no item can match.
    ///
    /// # Errors
    /// [`Error::InvalidArgument`](crate::Error::InvalidArgument) for a position made in another order, and an order
    /// there can't be ([`Order::by`]).
    pub(crate) fn of(query: &Query, index: &dyn IndexContents) -> Result<Option<Self>> {
        let after = query
            .after
            .as_ref()
            .map(|position| position.in_fields(&query.order))
            .transpose()?;
        let Some(kind) = &query.kind else {
            return Err(refused_order(
                "by fields without a kind: they are one kind's",
            ));
        };
        let by = match &query.order {
            Order::By(keys) if keys.is_empty() => return Err(refused_order("by no field")),
            Order::By(keys) => keys.as_slice(),
            _ => &[],
        };
        if let Some(twice) =
            (1..by.len()).find(|n| by[..*n].iter().any(|key| key.field == by[*n].field))
        {
            return Err(refused_order(&format!("by {} twice", by[twice].field)));
        }
        let Some(table) = index.table_of(kind)? else {
            return by
                .first()
                .map_or(Ok(None), |key| Err(not_a_column(kind, &key.field)));
        };
        let keys = table.keys(kind, by)?;
        let Some(filters) = Filter::all(query, &table, index)? else {
            return Ok(None);
        };
        let access = Access::choose(query, &table, (&keys, &filters), index)?;
        let source = if keys.is_empty() {
            ItemSource::by_id(table.number, filters)
        } else {
            ItemSource {
                table: table.number,
                access,
                filters,
                looks_items_up: false,
            }
        };
        Ok(Some(Self {
            source,
            parts: ListPart::all(&keys, after, access),
            keys,
        }))
    }
}

#[cfg(test)]
mod tests;
