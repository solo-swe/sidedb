//! A long list read a page at a time, from a position (ADR-009).

use std::fmt;
use std::str::FromStr;

use crate::{Error, ItemId, Order, Result};

/// Part of a list, and where the rest of it starts.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[non_exhaustive]
pub struct Page<T> {
    pub entries: Vec<T>,
    /// Where the next page starts; `None` when nothing follows.
    pub next: Option<Position>,
}

/// A place in an ordered list: where a page ended, for the next one to start after. It's good in any copy of the
/// database, and with other filters, but only in the order it was made in.
///
/// It's opaque, written and read as text (`Display`, `FromStr`), and neither signed nor secret: it holds an entry's ID
/// and time. The entry needn't exist anymore.
///
/// It isn't a [`Cursor`](crate::Cursor), a place in one copy's change log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Position {
    order: Order,
    /// The time the order goes by; `None` in ID order, and for an item that records no time.
    time: Option<i64>,
    id: ItemId,
}

/// Text that isn't a [`Position`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("not a position: one is the text a page's `next` gave")]
pub struct MalformedPosition;

impl Position {
    pub(crate) fn new(order: Order, time: Option<i64>, id: ItemId) -> Self {
        Self { order, time, id }
    }

    /// The time and the ID of the entry it's after.
    pub(crate) fn place(&self) -> (Option<i64>, ItemId) {
        (self.time, self.id)
    }

    /// Its [place](Self::place), for a list in `order`.
    ///
    /// # Errors
    /// [`Error::InvalidArgument`] for a position made in another order.
    pub(crate) fn in_order(&self, order: Order) -> Result<(Option<i64>, ItemId)> {
        if self.order == order {
            return Ok(self.place());
        }
        Err(Error::InvalidArgument(format!(
            "a position in the order {} can't continue a list in the order {}",
            self.order.name(),
            order.name()
        )))
    }
}

/// What stands for the time of an item that records none.
const NO_TIME: &str = "none";

/// `id.<ID>`, or `<order>.<time>.<ID>`.
impl fmt::Display for Position {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.", self.order.name())?;
        match self.time {
            _ if self.order == Order::Id => {}
            Some(time) => write!(f, "{time}.")?,
            None => write!(f, "{NO_TIME}.")?,
        }
        write!(f, "{}", self.id)
    }
}

impl FromStr for Position {
    type Err = MalformedPosition;

    fn from_str(text: &str) -> std::result::Result<Self, MalformedPosition> {
        let (order, rest) = text.split_once('.').ok_or(MalformedPosition)?;
        let order = Order::named(order).ok_or(MalformedPosition)?;
        let (time, id) = if order == Order::Id {
            (None, rest)
        } else {
            let (time, id) = rest.split_once('.').ok_or(MalformedPosition)?;
            let time = (time != NO_TIME)
                .then(|| time.parse().map_err(|_| MalformedPosition))
                .transpose()?;
            (time, id)
        };
        let position = Self::new(order, time, id.parse().map_err(|_| MalformedPosition)?);
        // One text for each position: no `+5`, and no other way to write an ID
        if position.to_string() == text {
            Ok(position)
        } else {
            Err(MalformedPosition)
        }
    }
}

/// As its text.
impl serde::Serialize for Position {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

#[cfg(test)]
mod tests;
