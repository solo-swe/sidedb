//! Derived data and events (design §2.5): the application's hook, run after every write and merge, writes into the
//! index, never into the documents.

use std::collections::BTreeMap;
use std::fmt;

use crate::query::Edge;
use crate::{Change, ConcurrentWrite, Item, ItemId, Scalar};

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
    /// item has the tombstone.
    fn derive(&self, item: &Item, neighbors: &[Neighbor]) -> DerivedData;

    /// What to write about a sync's concurrent writes (design §3.3): changes the store writes as its own, in one
    /// transaction, before it pushes. A rule that picks a value must pick the same one on every replica. None by
    /// default: the writes are in the [`SyncReport`](crate::SyncReport) for the application.
    fn resolve(&self, writes: &[ConcurrentWrite]) -> Vec<Change> {
        let _ = writes;
        Vec::new()
    }

    /// Brings `item` from version `to - 1` of its kind to version `to` (design §2.6): the change that does it, or
    /// `None` when the item already has that shape. None by default: an item only gets its version recorded.
    ///
    /// sidedb calls it a step at a time, when a store opens and when a merge brings an item, for every item below its
    /// kind's [`version`](crate::KindSchema::version), deleted ones too. It calls it again on an item an older
    /// application edited after the migration, so a step reads the item as it is, which may mix both shapes: it moves
    /// what is still in the old shape and returns `None` once nothing is. Like [`Hook::derive`], a function of the item
    /// alone.
    ///
    /// While any replica may still run the older version, a step copies the old field into the new one and leaves the
    /// old field set: an older replica's edit to it, made before that replica saw the migration, is concurrent with an
    /// unset, and when the unset wins the merge, the edit is gone before a step can move it. Unset old fields in a
    /// later version, once nobody runs the older one.
    ///
    /// A step writes only its item (`Change::update(item.id())`): scalar fields, links and the tombstone. Two replicas
    /// may migrate the same item before they sync, and those writes merge into one, where text, list entries and counter
    /// changes would be written twice. Anything else fails the open with
    /// [`Error::MigrationWrite`](crate::Error::MigrationWrite); a change the schema refuses, with
    /// [`Error::MigrationStep`](crate::Error::MigrationStep). In a sync, either refuses only that item
    /// ([`Refusal::Migration`](crate::Refusal::Migration)), and the other items sync on.
    fn migrate(&self, item: &Item, to: u32) -> Option<Change> {
        let _ = (item, to);
        None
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
    pub what: String,
}

impl Event {
    #[must_use]
    pub fn new(time: i64, kind: impl Into<String>) -> Self {
        Self {
            time,
            kind: kind.into(),
            actor: None,
            what: String::new(),
        }
    }

    #[must_use]
    pub fn actor(mut self, actor: impl Into<String>) -> Self {
        self.actor = Some(actor.into());
        self
    }

    #[must_use]
    pub fn what(mut self, what: impl Into<String>) -> Self {
        self.what = what.into();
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
}
