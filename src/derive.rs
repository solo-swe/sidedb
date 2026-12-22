//! Derived data and events (design §2.5): what the schema's expressions give for an item, after every write and merge,
//! written into the index, never into the documents.

use std::collections::BTreeMap;

use crate::query::Edge;
use crate::{Item, ItemId, Position, Scalar};

/// An item one link away from the one being derived, and the link between them: its `from` is the item being derived
/// for an outgoing link, its `to` for an incoming one.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Neighbor {
    pub(crate) edge: Edge,
    pub(crate) item: Item,
}

/// What the expressions give for one item: its derived fields, as the index keeps values (a bool reads back as an
/// integer, a list or a map isn't kept), and its events.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct DerivedData {
    pub(crate) fields: BTreeMap<String, Scalar>,
    pub(crate) events: Vec<Event>,
}

/// A fact a timeline or a statistic is built from (atm: a task started). Its time is the application's, read from the
/// item (a status's time), never the clock's when it's derived: milliseconds since the Unix epoch by convention.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Event {
    pub time: i64,
    pub kind: String,
    pub actor: Option<String>,
    /// The text a timeline shows for it (the item's title); empty when none is set.
    pub subject: String,
    /// What it is counted and filtered by (a task's sprint), indexed: [`EventQuery::group`] and
    /// [`EventQuery::by_group`].
    pub group: Option<String>,
}

impl Event {
    #[must_use]
    pub fn new(time: i64, kind: impl Into<String>) -> Self {
        Self {
            time,
            kind: kind.into(),
            actor: None,
            subject: String::new(),
            group: None,
        }
    }

    #[must_use]
    pub fn actor(mut self, actor: impl Into<String>) -> Self {
        self.actor = Some(actor.into());
        self
    }

    #[must_use]
    pub fn subject(mut self, subject: impl Into<String>) -> Self {
        self.subject = subject.into();
        self
    }

    #[must_use]
    pub fn group(mut self, group: impl Into<String>) -> Self {
        self.group = Some(group.into());
        self
    }
}

/// Which events [`Events::list`](crate::Events::list) and [`Events::count`](crate::Events::count) read: all of them by
/// default, oldest first, narrowed by each condition given.
#[derive(Debug, Clone, Default)]
pub struct EventQuery {
    pub(crate) from: Option<i64>,
    pub(crate) until: Option<i64>,
    pub(crate) kinds: Vec<String>,
    pub(crate) item: Option<ItemId>,
    pub(crate) actor: Option<String>,
    pub(crate) group: Option<String>,
    /// Counted by group: [`EventQuery::by_group`].
    pub(crate) by_group: bool,
    pub(crate) newest_first: bool,
    pub(crate) limit: Option<u32>,
    pub(crate) after: Option<Position>,
}

impl EventQuery {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Events at `from` or later.
    #[must_use]
    pub fn from(mut self, from: i64) -> Self {
        self.from = Some(from);
        self
    }

    /// Events before `until`.
    #[must_use]
    pub fn until(mut self, until: i64) -> Self {
        self.until = Some(until);
        self
    }

    /// Events of this kind; given more than once, of any of them.
    #[must_use]
    pub fn kind(mut self, kind: impl Into<String>) -> Self {
        self.kinds.push(kind.into());
        self
    }

    #[must_use]
    pub fn item(mut self, item: ItemId) -> Self {
        self.item = Some(item);
        self
    }

    #[must_use]
    pub fn actor(mut self, actor: impl Into<String>) -> Self {
        self.actor = Some(actor.into());
        self
    }

    /// Events of this group, read from the index's own index on it.
    #[must_use]
    pub fn group(mut self, group: impl Into<String>) -> Self {
        self.group = Some(group.into());
        self
    }

    /// Counted for each group apart ([`Events::count`](crate::Events::count)): events without a group aren't
    /// counted then.
    #[must_use]
    pub fn by_group(mut self) -> Self {
        self.by_group = true;
        self
    }

    /// Listed newest first: the whole order reversed, events of one time too. A count is by time whichever is asked for.
    #[must_use]
    pub fn newest_first(mut self) -> Self {
        self.newest_first = true;
        self
    }

    /// At most `limit` events; the [`Page`](crate::Page) they come in says where the rest starts. A list refuses 0, and
    /// a count any limit.
    #[must_use]
    pub fn limit(mut self, limit: u32) -> Self {
        self.limit = Some(limit);
        self
    }

    /// Only the events after `position`, where a page of the same order ended ([`Page::next`](crate::Page::next)). The
    /// conditions may differ from that page's. A count refuses it.
    #[must_use]
    pub fn after(mut self, position: Position) -> Self {
        self.after = Some(position);
        self
    }
}

/// The width of the buckets [`Events::count`](crate::Events::count) counts in: a whole number of milliseconds,
/// never zero. Each bucket starts at a multiple of it since the Unix epoch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Width(std::num::NonZeroU64);

impl Width {
    /// A width of `millis` milliseconds.
    #[must_use]
    pub const fn from_millis(millis: std::num::NonZeroU64) -> Self {
        Self(millis)
    }

    #[must_use]
    pub const fn as_millis(self) -> std::num::NonZeroU64 {
        self.0
    }
}

/// A duration's whole milliseconds; a part of a millisecond is dropped.
impl TryFrom<std::time::Duration> for Width {
    type Error = crate::Error;

    fn try_from(duration: std::time::Duration) -> crate::Result<Self> {
        u64::try_from(duration.as_millis())
            .ok()
            .and_then(std::num::NonZeroU64::new)
            .map(Self)
            .ok_or_else(|| {
                crate::Error::InvalidArgument(format!(
                    "a bucket's width is a whole number of milliseconds from 1 up, not {duration:?}"
                ))
            })
    }
}
