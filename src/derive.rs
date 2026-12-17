//! Derived data and events (design §2.5): the application's hook, run after every write and merge, writes into the
//! index, never into the documents.

use std::collections::BTreeMap;
use std::fmt;

use crate::query::Edge;
use crate::{Change, ConcurrentWrite, Item, ItemId, Kind, Scalar};

/// The application's rules for what is derived from its items.
///
/// [`Hook::derive`] must be a function of what it's given, and nothing else (no clock, no randomness, nothing read
/// from elsewhere): every replica, and every rebuild of the index, must derive the same.
pub trait Hook: fmt::Debug + Send + Sync {
    /// Names the rules: the index is rebuilt, and every item derived again, when a store is opened with a hook whose
    /// version differs from the one its index was built with. Change it whenever [`Hook::derive`] changes.
    fn version(&self) -> &str;

    /// An item's derived fields and events, from the item and its neighbors: the items it links to and those linking
    /// to it, one link away. Called for every item a write or a merge changed, and for their neighbors, also when the
    /// item has the tombstone: only those of a kind [`Hook::derives`] says it derives for.
    fn derive(&self, item: &Item, neighbors: &[Neighbor]) -> DerivedData;

    /// Whether [`Hook::derive`] may give anything for items of `kind`: every kind by default. Saying `false` for a
    /// kind it derives nothing for spares a write the cost of deriving those items: one linked to many others (a
    /// sprint of thousands of tasks) is otherwise derived again, with all its neighbors, whenever one of them is
    /// written. It is part of the rules: change [`Hook::version`] when it changes.
    fn derives(&self, kind: &Kind) -> bool {
        let _ = kind;
        true
    }

    /// What to write about a sync's concurrent writes (design §3.3): changes the store writes as its own, in one
    /// transaction, before it pushes. A rule that picks a value must pick the same one on every replica. None by
    /// default: the writes are in the [`SyncReport`](crate::SyncReport) for the application.
    fn resolve(&self, writes: &[ConcurrentWrite]) -> Vec<Change> {
        let _ = writes;
        Vec::new()
    }
}

/// An item one link away from the one being derived, and the link between them: its `from` is the item being derived
/// for an outgoing link, its `to` for an incoming one.
#[derive(Debug, Clone, PartialEq)]
pub struct Neighbor {
    pub edge: Edge,
    pub item: Item,
}

/// What [`Hook::derive`] gives for one item.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DerivedData {
    pub fields: BTreeMap<String, Scalar>,
    pub events: Vec<Event>,
}

impl DerivedData {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// A derived field: kept only when the kind declares it with
    /// [`KindSchema::derived`](crate::KindSchema::derived), and as the index keeps values: a bool reads back as an
    /// integer (0 or 1), and a list or a map isn't kept.
    #[must_use]
    pub fn field(mut self, name: impl Into<String>, value: impl Into<Scalar>) -> Self {
        self.fields.insert(name.into(), value.into());
        self
    }

    #[must_use]
    pub fn event(mut self, event: Event) -> Self {
        self.events.push(event);
        self
    }
}

/// A fact a timeline or a statistic is built from (atm: a task started). Its time is the application's, read from the
/// item (a status's time), never the clock's when it's derived: milliseconds since the Unix epoch by convention.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Event {
    pub time: i64,
    pub kind: String,
    pub actor: Option<String>,
    /// The text a timeline shows for it (the item's title); empty when none is set.
    pub subject: String,
    /// What it is counted and filtered by (atm: the task's sprint), indexed: [`EventQuery::group`] and
    /// [`Store::event_counts_by_group`](crate::Store::event_counts_by_group).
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

/// Which events [`Store::events`](crate::Store::events) and [`Store::event_counts`](crate::Store::event_counts) read:
/// all of them by default, narrowed by each condition given.
#[derive(Debug, Clone, Default)]
pub struct EventQuery {
    pub(crate) from: Option<i64>,
    pub(crate) until: Option<i64>,
    pub(crate) kinds: Vec<String>,
    pub(crate) item: Option<ItemId>,
    pub(crate) actor: Option<String>,
    pub(crate) group: Option<String>,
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
}
