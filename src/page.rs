//! A long list read a page at a time, from a position (ADR-009).

use std::fmt;
use std::num::NonZeroU32;
use std::str::FromStr;

use crate::clash::{decoded, encoded};
use crate::sync::git::fnv1a;
use crate::{Error, ItemId, Order, Result, Scalar, SearchQuery, SortKey};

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
/// and time, its values for the fields a list goes by, or for a search how many matches were read. The entry needn't exist anymore, except a log's: its sync has
/// to be in the database's history.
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
    /// An item's, in a list by fields: its value for each key.
    Sorted {
        keys: Vec<SortKey>,
        values: Vec<IndexValue>,
        id: ItemId,
    },
    /// A value of a field, among those its items are counted by.
    Value {
        field: String,
        value: IndexValue,
    },
    Event {
        newest_first: bool,
        event: EventPlace,
    },
    /// A count, not a match's rank: each write moves every rank a little, and hardly their order (ADR-009, decision 8).
    Match {
        /// The search's [`search_hash`]: a count of one search's matches means nothing in another's.
        search: u64,
        read: NonZeroU32,
    },
    Revision {
        newest_first: bool,
        item: ItemId,
        revision: RevisionPlace,
    },
    /// The ID of the last sync read.
    Sync(String),
    Clash {
        item: ItemId,
        field: String,
    },
}

/// What an item has in a field, as the index holds it: what a list goes by, a filter matches and a count is by.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum IndexValue {
    Nothing,
    Integer(i64),
    /// A double's bits: read back exactly, and compared for the position's own sake, not to sort.
    Real(u64),
    Text(String),
    /// A list or a map, one like another.
    Compound,
}

impl IndexValue {
    /// `None` for a list or a map.
    pub(crate) fn of_scalar(scalar: &Scalar) -> Option<Self> {
        Some(match scalar {
            Scalar::Null => Self::Nothing,
            Scalar::Bool(b) => Self::Integer(i64::from(*b)),
            Scalar::Int(n) => Self::Integer(*n),
            Scalar::Float(n) => Self::Real(n.to_bits()),
            Scalar::String(text) => Self::Text(text.clone()),
            Scalar::List(_) | Scalar::Map(_) => return None,
        })
    }

    /// One word without a `.` or a `,`: `-`, `i5`, `r4004000000000000`, `stodo` or `c`.
    fn written(&self) -> String {
        match self {
            Self::Nothing => "-".into(),
            Self::Integer(n) => format!("i{n}"),
            Self::Real(bits) => format!("r{bits:016x}"),
            Self::Text(text) => format!("s{}", encoded(text)),
            Self::Compound => "c".into(),
        }
    }

    /// `None` for nothing, and for a list or a map, which it doesn't hold.
    pub(crate) fn into_scalar(self) -> Option<Scalar> {
        match self {
            Self::Nothing | Self::Compound => None,
            Self::Integer(n) => Some(Scalar::Int(n)),
            Self::Real(bits) => Some(Scalar::Float(f64::from_bits(bits))),
            Self::Text(text) => Some(Scalar::String(text)),
        }
    }

    fn read(text: &str) -> Option<Self> {
        let kind = text.chars().next()?;
        let rest = &text[kind.len_utf8()..];
        Some(match kind {
            '-' => Self::Nothing,
            'i' => Self::Integer(rest.parse().ok()?),
            'r' => Self::Real(u64::from_str_radix(rest, 16).ok()?),
            's' => Self::Text(decoded(rest)?),
            'c' => Self::Compound,
            _ => return None,
        })
    }
}

/// What a list of items goes by, for one of them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SortPlace {
    /// `None` in ID order, and for an item that records no time.
    Time(Option<i64>),
    /// Its value for each key of [`Order::By`].
    Fields(Vec<IndexValue>),
}

/// A revision's place in its item's history, oldest first: a peer writes one revision at a Lamport time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct RevisionPlace {
    pub(crate) lamport: u32,
    pub(crate) peer: u64,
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

/// What a position in a list by fields starts with.
const BY_FIELDS: &str = "by";

const VALUE: &str = "value";

/// What a position in a list of events starts with, oldest first and newest first.
const EVENTS: &str = "event";
const EVENTS_NEWEST_FIRST: &str = "event:desc";

const SEARCH: &str = "search";

/// What a position in an item's history starts with, oldest first and newest first.
const HISTORY: &str = "history";
const HISTORY_NEWEST_FIRST: &str = "history:desc";

const LOG: &str = "log";

const CLASH: &str = "clash";

/// The first `limit` rows `read` gives, asked for one more, and whether there was one.
///
/// # Errors
/// [`Error::InvalidArgument`] for a limit of 0; what `read` fails with.
pub(crate) fn page_of<R>(
    limit: Option<u32>,
    read: impl FnOnce(Option<u64>) -> Result<Vec<R>>,
) -> Result<(Vec<R>, bool)> {
    if limit == Some(0) {
        return Err(Error::InvalidArgument(
            "a list's limit is at least 1: with 0 it could never move on".into(),
        ));
    }
    let limit = limit.map(u64::from);
    let mut rows = read(limit.map(|limit| limit + 1))?;
    let more = limit.is_some_and(|limit| rows.len() as u64 > limit);
    if more {
        rows.pop();
    }
    Ok((rows, more))
}

impl Position {
    /// An item's, in a list of items in an order that goes by no field.
    pub(crate) fn new(order: Order, time: Option<i64>, id: ItemId) -> Self {
        Self(Place::Item { order, time, id })
    }

    /// An item's, in a list in `order`, at the place the list has it.
    pub(crate) fn of_item(order: &Order, place: &SortPlace, id: ItemId) -> Self {
        match (order, place) {
            (Order::By(keys), SortPlace::Fields(values)) => Self(Place::Sorted {
                keys: keys.clone(),
                values: values.clone(),
                id,
            }),
            (_, SortPlace::Time(time)) => Self::new(order.clone(), *time, id),
            (_, SortPlace::Fields(_)) => Self::new(order.clone(), None, id),
        }
    }

    pub(crate) fn of_value(field: &str, value: IndexValue) -> Self {
        Self(Place::Value {
            field: field.to_owned(),
            value,
        })
    }

    pub(crate) fn of_event(newest_first: bool, event: EventPlace) -> Self {
        Self(Place::Event {
            newest_first,
            event,
        })
    }

    /// After the first `read` matches of the search.
    pub(crate) fn of_match(query: &SearchQuery, read: NonZeroU32) -> Self {
        Self(Place::Match {
            search: search_hash(query),
            read,
        })
    }

    pub(crate) fn of_revision(newest_first: bool, item: ItemId, revision: RevisionPlace) -> Self {
        Self(Place::Revision {
            newest_first,
            item,
            revision,
        })
    }

    /// After the sync `id`, the whole ID as a log gives it.
    pub(crate) fn of_sync(id: &str) -> Self {
        Self(Place::Sync(id.to_owned()))
    }

    pub(crate) fn of_clash(item: ItemId, field: &str) -> Self {
        Self(Place::Clash {
            item,
            field: field.to_owned(),
        })
    }

    /// The time and the ID of the item it's after, for a list of items in `order`.
    ///
    /// # Errors
    /// [`Error::InvalidArgument`] for a position made in another order, or in another kind of list.
    pub(crate) fn in_order(&self, order: &Order) -> Result<(Option<i64>, ItemId)> {
        match &self.0 {
            Place::Item {
                order: own,
                time,
                id,
            } if own == order => Ok((*time, *id)),
            _ => Err(self.refused_in(&items_in(order))),
        }
    }

    /// The value for each key, none by ID, and the ID of the item it's after, for a list in `order`: by fields or by ID.
    ///
    /// # Errors
    /// As [`Position::in_order`].
    pub(crate) fn in_fields(&self, order: &Order) -> Result<(&[IndexValue], ItemId)> {
        match (&self.0, order) {
            (Place::Sorted { keys, values, id }, Order::By(wanted)) if keys == wanted => {
                Ok((values, *id))
            }
            _ => self.in_order(order).map(|(_, id)| (&[][..], id)),
        }
    }

    /// The value it's after, for a count by `field`.
    ///
    /// # Errors
    /// [`Error::InvalidArgument`] for a position in the values of another field, or in a list.
    pub(crate) fn in_values(&self, field: &str) -> Result<&IndexValue> {
        match &self.0 {
            Place::Value { field: own, value } if own == field => Ok(value),
            _ => Err(self.refused_in(&values_of(field))),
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

    /// How many matches were read before it, for this search.
    ///
    /// # Errors
    /// [`Error::InvalidArgument`] for a position made in a search for another text or kind, or in another kind of list.
    pub(crate) fn in_search(&self, query: &SearchQuery) -> Result<NonZeroU32> {
        match self.0 {
            Place::Match { search, read } if search == search_hash(query) => Ok(read),
            Place::Match { .. } => Err(self.refused_in("another search's matches")),
            _ => Err(self.refused_in(MATCHES)),
        }
    }

    /// The revision it's after, for the history of `item` in that order.
    ///
    /// # Errors
    /// [`Error::InvalidArgument`] for a position made in another item's history, in the other order, or in another
    /// kind of list.
    pub(crate) fn in_history(&self, item: ItemId, newest_first: bool) -> Result<RevisionPlace> {
        match self.0 {
            Place::Revision {
                newest_first: own_order,
                item: own,
                revision,
            } if own_order == newest_first && own == item => Ok(revision),
            Place::Revision {
                newest_first: own_order,
                ..
            } if own_order == newest_first => Err(self.refused_in("another item's revisions")),
            _ => Err(self.refused_in(revisions_in(newest_first))),
        }
    }

    /// The ID of the sync it's after, for a database's log.
    ///
    /// # Errors
    /// [`Error::InvalidArgument`] for a position made in another kind of list.
    pub(crate) fn in_log(&self) -> Result<&str> {
        match &self.0 {
            Place::Sync(id) => Ok(id),
            _ => Err(self.refused_in(SYNCS)),
        }
    }

    /// The item and the field of the clash it's after, for a list of clashes.
    ///
    /// # Errors
    /// As [`Position::in_log`].
    pub(crate) fn in_clashes(&self) -> Result<(ItemId, &str)> {
        match &self.0 {
            Place::Clash { item, field } => Ok((*item, field)),
            _ => Err(self.refused_in(CLASHES)),
        }
    }

    fn refused_in(&self, list: &str) -> Error {
        let own = match &self.0 {
            Place::Item { order, .. } => items_in(order),
            Place::Sorted { keys, .. } => items_in(&Order::By(keys.clone())),
            Place::Value { field, .. } => values_of(field),
            Place::Event { newest_first, .. } => events_in(*newest_first).to_owned(),
            Place::Match { .. } => MATCHES.to_owned(),
            Place::Revision { newest_first, .. } => revisions_in(*newest_first).to_owned(),
            Place::Sync(_) => SYNCS.to_owned(),
            Place::Clash { .. } => CLASHES.to_owned(),
        };
        Error::InvalidArgument(format!(
            "a position in a list of {own} can't continue a list of {list}"
        ))
    }
}

/// [`fnv1a`] of what decides which items a search finds: its text, after its kind and a NUL when it has one. The limit
/// isn't in it: the next page may have another.
fn search_hash(query: &SearchQuery) -> u64 {
    match &query.kind {
        None => fnv1a(query.text.as_bytes()),
        Some(kind) => fnv1a(format!("{kind}\0{}", query.text).as_bytes()),
    }
}

const MATCHES: &str = "a search's matches";
const SYNCS: &str = "a database's syncs";
const CLASHES: &str = "clashes";

fn revisions_in(newest_first: bool) -> &'static str {
    if newest_first {
        "an item's revisions, newest first"
    } else {
        "an item's revisions, oldest first"
    }
}

fn values_of(field: &str) -> String {
    format!("the values of {field}")
}

fn items_in(order: &Order) -> String {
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

/// `id.<ID>` or `<order>.<time>.<ID>` for an item, `by.<key>,<key>.<value>,<value>.<ID>` for one in a list by fields
/// (each field encoded, with `:desc` after a descending one; each value as `IndexValue::written` has it), `value.<field, encoded>.<value>` for a value, `event.<time>.<item's ID>.<nth>` for an event,
/// `search.<the search's hash>.<read>` for a match, `history.<Lamport time>.<peer>.<item's ID>` for a revision,
/// `log.<ID>` for a sync and `clash.<item's ID>.<field, encoded>` for a clash.
impl fmt::Display for Position {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.0 {
            Place::Item {
                order: Order::Id,
                id,
                ..
            } => write!(f, "{}.{id}", Order::Id.name()),
            Place::Value { field, value } => {
                write!(f, "{VALUE}.{}.{}", encoded(field), value.written())
            }
            Place::Sorted { keys, values, id } => {
                let keys: Vec<String> = keys
                    .iter()
                    .map(|key| {
                        let direction = if key.descending { ":desc" } else { "" };
                        encoded(&key.field) + direction
                    })
                    .collect();
                let values: Vec<String> = values.iter().map(IndexValue::written).collect();
                write!(
                    f,
                    "{BY_FIELDS}.{}.{}.{id}",
                    keys.join(","),
                    values.join(",")
                )
            }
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
                let list = if *newest_first {
                    EVENTS_NEWEST_FIRST
                } else {
                    EVENTS
                };
                write!(f, "{list}.{time}.{item}.{nth}")
            }
            Place::Match { search, read } => write!(f, "{SEARCH}.{search:016x}.{read}"),
            Place::Revision {
                newest_first,
                item,
                revision: RevisionPlace { lamport, peer },
            } => {
                let list = if *newest_first {
                    HISTORY_NEWEST_FIRST
                } else {
                    HISTORY
                };
                write!(f, "{list}.{lamport}.{peer}.{item}")
            }
            Place::Sync(id) => write!(f, "{LOG}.{id}"),
            Place::Clash { item, field } => write!(f, "{CLASH}.{item}.{}", encoded(field)),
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
        let (search, matches) = rest.split_once('.')?;
        return Some(Position(Place::Match {
            search: u64::from_str_radix(search, 16).ok()?,
            read: matches.parse().ok()?,
        }));
    }
    if list == HISTORY || list == HISTORY_NEWEST_FIRST {
        let (lamport, rest) = rest.split_once('.')?;
        let (peer, item) = rest.split_once('.')?;
        let revision = RevisionPlace {
            lamport: lamport.parse().ok()?,
            peer: peer.parse().ok()?,
        };
        let newest_first = list == HISTORY_NEWEST_FIRST;
        return Some(Position::of_revision(
            newest_first,
            item.parse().ok()?,
            revision,
        ));
    }
    if list == LOG {
        // It becomes an argument of git's: a whole object ID as git prints one, and nothing else (design §5)
        let whole = matches!(rest.len(), 40 | 64)
            && rest.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
        return whole.then(|| Position::of_sync(rest));
    }
    if list == CLASH {
        let (item, field) = rest.split_once('.')?;
        return Some(Position::of_clash(item.parse().ok()?, &decoded(field)?));
    }
    if list == VALUE {
        let (field, value) = rest.split_once('.')?;
        let value = IndexValue::read(value)?;
        return Some(Position::of_value(&decoded(field)?, value));
    }
    if list == BY_FIELDS {
        let (keys, rest) = rest.split_once('.')?;
        let (values, id) = rest.split_once('.')?;
        let keys = keys
            .split(',')
            .map(|key| {
                let field = key.strip_suffix(":desc");
                Some(SortKey {
                    field: decoded(field.unwrap_or(key))?,
                    descending: field.is_some(),
                })
            })
            .collect::<Option<Vec<_>>>()?;
        let values = values
            .split(',')
            .map(IndexValue::read)
            .collect::<Option<Vec<_>>>()?;
        let place = Place::Sorted {
            id: id.parse().ok()?,
            keys,
            values,
        };
        return matches!(&place, Place::Sorted { keys, values, .. } if keys.len() == values.len())
            .then_some(Position(place));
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
