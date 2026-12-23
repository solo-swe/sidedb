//! A long list read a page at a time, from a position (ADR-009).

use std::fmt;
use std::num::NonZeroU32;
use std::str::FromStr;

use crate::sync::git::fnv1a;
use crate::{Error, ItemId, Order, Result};

/// What a list returns: as many entries as the query's limit, all of them without one, and where the rest starts.
///
/// Iterated, it gives its entries.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[non_exhaustive]
pub struct Page<T> {
    pub entries: Vec<T>,
    /// Where the list goes on after them, for the query's `after`; `None` when nothing follows.
    pub next: Option<Position>,
}

impl<T> IntoIterator for Page<T> {
    type Item = T;
    type IntoIter = std::vec::IntoIter<T>;

    fn into_iter(self) -> Self::IntoIter {
        self.entries.into_iter()
    }
}

/// A place in an ordered list: where a page ended, for the next one to start after. It's good in any copy of the
/// database, and with other filters, but only in the kind of list and the order it was made in.
///
/// It's opaque, written and read as text (`Display`, `FromStr`), and neither signed nor secret: it holds an entry's ID
/// and time, or for a search how many matches were read. The entry needn't exist anymore.
///
/// It isn't a [`Cursor`](crate::Cursor), a place in one copy's change log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Position(Place);

#[derive(Debug, Clone, PartialEq, Eq)]
enum Place {
    Item {
        order: Order,
        /// The time the order goes by; `None` in ID order, and for an item that records no time.
        time: Option<i64>,
        id: ItemId,
    },
    Event {
        newest_first: bool,
        event: EventPlace,
    },
    /// A count, not a match's rank: each write moves every rank a little, and hardly their order (ADR-009, decision 8).
    Match {
        /// [`fnv1a`] of the search's text: a count of one search's matches means nothing in another's.
        text: u64,
        read: NonZeroU32,
    },
}

/// An event's place among all of them. Its row's number isn't in it: an item derived again gets new rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct EventPlace {
    pub(crate) time: i64,
    pub(crate) item: ItemId,
    /// Which of the item's events at that time it is, from 1, in the order the kind's rules give them. All of them
    /// count, those a query leaves out too, so it's the same event under any filter.
    pub(crate) nth: NonZeroU32,
}

/// Text that isn't a [`Position`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("not a position: one is the text a page's `next` gave")]
pub struct MalformedPosition;

/// What a position in a list of events starts with, oldest first and newest first.
const EVENTS: &str = "event";
const EVENTS_NEWEST_FIRST: &str = "event:desc";

const SEARCH: &str = "search";

impl Position {
    /// An item's, in a list of items.
    pub(crate) fn new(order: Order, time: Option<i64>, id: ItemId) -> Self {
        Self(Place::Item { order, time, id })
    }

    pub(crate) fn of_event(newest_first: bool, event: EventPlace) -> Self {
        Self(Place::Event {
            newest_first,
            event,
        })
    }

    /// After the first `read` matches of the search for `text`.
    pub(crate) fn of_match(text: &str, read: NonZeroU32) -> Self {
        Self(Place::Match {
            text: fnv1a(text.as_bytes()),
            read,
        })
    }

    /// The time and the ID of the item it's after, for a list of items in `order`.
    ///
    /// # Errors
    /// [`Error::InvalidArgument`] for a position made in another order, or in another kind of list.
    pub(crate) fn in_order(&self, order: Order) -> Result<(Option<i64>, ItemId)> {
        match self.0 {
            Place::Item {
                order: own,
                time,
                id,
            } if own == order => Ok((time, id)),
            _ => Err(self.refused_in(&items_in(order))),
        }
    }

    /// The event it's after, for a list of events in that order.
    ///
    /// # Errors
    /// As [`Position::in_order`].
    pub(crate) fn in_events(&self, newest_first: bool) -> Result<EventPlace> {
        match self.0 {
            Place::Event {
                newest_first: own,
                event,
            } if own == newest_first => Ok(event),
            _ => Err(self.refused_in(events_in(newest_first))),
        }
    }

    /// How many matches were read before it, for the search for `text`.
    ///
    /// # Errors
    /// [`Error::InvalidArgument`] for a position made in a search for another text, or in another kind of list.
    pub(crate) fn in_search(&self, text: &str) -> Result<NonZeroU32> {
        match self.0 {
            Place::Match { text: own, read } if own == fnv1a(text.as_bytes()) => Ok(read),
            Place::Match { .. } => Err(self.refused_in("another search's matches")),
            _ => Err(self.refused_in(MATCHES)),
        }
    }

    fn refused_in(&self, list: &str) -> Error {
        let own = match self.0 {
            Place::Item { order, .. } => items_in(order),
            Place::Event { newest_first, .. } => events_in(newest_first).to_owned(),
            Place::Match { .. } => MATCHES.to_owned(),
        };
        Error::InvalidArgument(format!(
            "a position in a list of {own} can't continue a list of {list}"
        ))
    }
}

const MATCHES: &str = "a search's matches";

fn items_in(order: Order) -> String {
    format!("items in the order {}", order.name())
}

fn events_in(newest_first: bool) -> &'static str {
    if newest_first {
        "events, newest first"
    } else {
        "events, oldest first"
    }
}

/// What stands for the time of an item that records none.
const NO_TIME: &str = "none";

/// `id.<ID>` or `<order>.<time>.<ID>` for an item, `event.<time>.<item's ID>.<nth>` for an event, and
/// `search.<the text's hash>.<read>` for a match.
impl fmt::Display for Position {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            Place::Item {
                order: Order::Id,
                id,
                ..
            } => write!(f, "{}.{id}", Order::Id.name()),
            Place::Item {
                order,
                time: Some(time),
                id,
            } => write!(f, "{}.{time}.{id}", order.name()),
            Place::Item {
                order,
                time: None,
                id,
            } => write!(f, "{}.{NO_TIME}.{id}", order.name()),
            Place::Event {
                newest_first,
                event: EventPlace { time, item, nth },
            } => {
                let list = if newest_first {
                    EVENTS_NEWEST_FIRST
                } else {
                    EVENTS
                };
                write!(f, "{list}.{time}.{item}.{nth}")
            }
            Place::Match { text, read } => write!(f, "{SEARCH}.{text:016x}.{read}"),
        }
    }
}

impl FromStr for Position {
    type Err = MalformedPosition;

    fn from_str(text: &str) -> std::result::Result<Self, MalformedPosition> {
        let position = read(text).ok_or(MalformedPosition)?;
        // One text for each position: no `+5`, and no other way to write an ID
        if position.to_string() == text {
            Ok(position)
        } else {
            Err(MalformedPosition)
        }
    }
}

/// The position `text` is, or is another way to write.
fn read(text: &str) -> Option<Position> {
    let (list, rest) = text.split_once('.')?;
    if list == EVENTS || list == EVENTS_NEWEST_FIRST {
        let (time, rest) = rest.split_once('.')?;
        let (item, nth) = rest.split_once('.')?;
        let event = EventPlace {
            time: time.parse().ok()?,
            item: item.parse().ok()?,
            nth: nth.parse().ok()?,
        };
        return Some(Position::of_event(list == EVENTS_NEWEST_FIRST, event));
    }
    if list == SEARCH {
        let (text, matches) = rest.split_once('.')?;
        return Some(Position(Place::Match {
            text: u64::from_str_radix(text, 16).ok()?,
            read: matches.parse().ok()?,
        }));
    }
    let order = Order::named(list)?;
    let (time, id) = match order {
        Order::Id => (None, rest),
        _ => match rest.split_once('.')? {
            (NO_TIME, id) => (None, id),
            (time, id) => (Some(time.parse().ok()?), id),
        },
    };
    Some(Position::new(order, time, id.parse().ok()?))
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
