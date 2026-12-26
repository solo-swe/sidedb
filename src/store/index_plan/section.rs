//! Lists answered from the index of every item: by ID, or by the time of a write (ADR-009, decision 6).

use crate::query::{Order, Query};
use crate::{ItemId, Result};

/// The items one statement reads, those after a position alone. A list by time is two, the items with a time and then
/// those without: no index has one order of both, so it would sort every item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Section {
    ById { after: Option<ItemId> },
    WithTime { after: Option<(i64, ItemId)> },
    WithoutTime { after: Option<ItemId> },
}

/// In the order they're read, from the one the query's position is in.
///
/// # Errors
/// [`Error::InvalidArgument`](crate::Error::InvalidArgument) for a position made in another order.
pub(crate) fn listed_sections(query: &Query) -> Result<Vec<Section>> {
    let after = query
        .after
        .as_ref()
        .map(|position| position.in_order(&query.order))
        .transpose()?;
    Ok(match (&query.order, after) {
        (Order::Id, after) => vec![Section::ById {
            after: after.map(|(_, id)| id),
        }],
        (_, Some((None, id))) => vec![Section::WithoutTime { after: Some(id) }],
        (_, after) => vec![
            Section::WithTime {
                after: after.and_then(|(time, id)| Some((time?, id))),
            },
            Section::WithoutTime { after: None },
        ],
    })
}

/// A count of every item is of them in any order: one section.
///
/// # Errors
/// As [`listed_sections`].
pub(crate) fn counted_sections(query: &Query) -> Result<Vec<Section>> {
    if query.limit.is_none() && query.after.is_none() {
        return Ok(vec![Section::ById { after: None }]);
    }
    listed_sections(query)
}

#[cfg(test)]
mod tests;
