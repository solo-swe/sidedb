//! What the index holds of an item, and what each query reads of it, in which steps (ADR-011): decisions on values, with
//! no SQL. The SQLite adapter writes them as statements (ADR-013).

pub(crate) mod count;
pub(crate) mod events;
pub(crate) mod fingerprint;
pub(crate) mod layout;
pub(crate) mod list;
pub(crate) mod section;
pub(crate) mod values;

use self::layout::{FieldColumn, KindTable};
use self::list::Filter;
use crate::page::IndexValue;
use crate::{Kind, Result};

/// The index as it is now: SQLite has no statistics on a store, so a plan asks it what decides between two ways to read.
pub(crate) trait IndexContents {
    fn table_of(&self, kind: &Kind) -> Result<Option<KindTable>>;
    /// Whether an item has a list in the column.
    fn holds_lists(&self, column: FieldColumn) -> Result<bool>;
    /// Whether an item has a list with one of `values` in the column.
    fn holds_element(&self, column: FieldColumn, values: &[IndexValue]) -> Result<bool>;
    fn count_matches(&self, filter: &Filter, with_deleted: bool, up_to: i64) -> Result<i64>;
}

#[cfg(test)]
mod fake_contents;
