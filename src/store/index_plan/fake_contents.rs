use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};

use super::IndexContents;
use super::layout::{FieldColumn, KindTable};
use super::list::Filter;
use crate::page::IndexValue;
use crate::{FieldType, Kind, KindSchema, Result, SortKey};

/// An index of tasks alone, their columns by name: `labels` 0, `number` 1, `rank` 2, `status` 3, `topics` 4.
#[derive(Debug, Default)]
pub(super) struct FakeContents {
    /// How many items a condition on the column matches, no item matching two: none, unless set.
    pub(super) matches: BTreeMap<i64, i64>,
    /// The columns where an item has a list, with the list's elements.
    pub(super) elements: BTreeMap<i64, Vec<IndexValue>>,
    pub(super) counted_with_deleted: RefCell<BTreeSet<bool>>,
}

pub(super) const LABELS: FieldColumn = column(0, true);
pub(super) const NUMBER: FieldColumn = column(1, false);
pub(super) const RANK: FieldColumn = column(2, false);
pub(super) const STATUS: FieldColumn = column(3, false);
pub(super) const TOPICS: FieldColumn = column(4, false);

const fn column(column: i64, list: bool) -> FieldColumn {
    FieldColumn {
        table: 0,
        column,
        list,
    }
}

/// The indexes' numbers, for [`Access::Declared`](super::list::Access::Declared), as the schema has them by name.
pub(super) const BY_RANK_AND_NUMBER: i64 = 0;
pub(super) const BY_STATUS_AND_RANK: i64 = 1;

impl FakeContents {
    pub(super) fn matching(matches: impl IntoIterator<Item = (FieldColumn, i64)>) -> Self {
        Self {
            matches: matches
                .into_iter()
                .map(|(field, count)| (field.column, count))
                .collect(),
            ..Self::default()
        }
    }

    pub(super) fn with_list(mut self, field: FieldColumn, elements: Vec<IndexValue>) -> Self {
        self.elements.insert(field.column, elements);
        self
    }
}

impl IndexContents for FakeContents {
    fn table_of(&self, kind: &Kind) -> Result<Option<KindTable>> {
        let schema = KindSchema::new()
            .field("labels", FieldType::List)
            .field("number", FieldType::Scalar)
            .field("rank", FieldType::Scalar)
            .field("status", FieldType::Scalar)
            .field("topics", FieldType::Scalar)
            .index("labels")
            .index("topics")
            .index_by([SortKey::descending("rank"), "number".into()])
            .index_by(["status", "rank"]);
        Ok((kind.as_str() == "task").then(|| KindTable::of(0, &schema)))
    }

    fn holds_lists(&self, column: FieldColumn) -> Result<bool> {
        Ok(self.elements.contains_key(&column.column))
    }

    fn holds_element(&self, column: FieldColumn, values: &[IndexValue]) -> Result<bool> {
        let elements = self.elements.get(&column.column);
        Ok(elements.is_some_and(|held| held.iter().any(|value| values.contains(value))))
    }

    fn count_matches(&self, filter: &Filter, with_deleted: bool, up_to: i64) -> Result<i64> {
        self.counted_with_deleted.borrow_mut().insert(with_deleted);
        let matches = filter
            .any_of
            .iter()
            .filter_map(|on| self.matches.get(&on.column.column));
        Ok(matches.sum::<i64>().min(up_to))
    }
}
