//! Where a store keeps its data (ADR-013): documents as bytes, what the index holds of them, the change log and the sync
//! schedule. The store's rules (what a write, a merge, a deletion or a revert does) are written against these traits
//! alone. [`sqlite`](super::sqlite) implements them, with all of sidedb's SQL; the rules' unit tests use a fake.
//!
//! No rule is here, nor in an implementation: a storage writes what it is told, and reads it back.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Debug;

use crate::changes::{ChangeSource, Schedule};
use crate::expression::PartValue;
use crate::page::{EventPlace, SortPlace, SortValue};
use crate::query::{ClashQuery, CountQuery, Direction, Edge, Query, SearchQuery};
use crate::schema::{Combination, Schema};
use crate::{
    Clash, DerivedData, Event, EventQuery, Item, ItemId, Kind, KindSchema, Refusal, Result, Scalar,
};

#[cfg(test)]
pub(super) mod contract;

/// The most rows the change log keeps: a row past it drops the oldest.
pub(crate) const LOG_ROWS: i64 = 10_000;

/// An item's Loro document in Loro's own binary encoding, which a storage keeps without reading it. It holds the item's
/// history as well as its fields: [`documents::load`](super::documents::load) decodes it to a `LoroDoc`, and
/// [`Item::read`] gives the fields and their values.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct StoredDocument {
    /// The whole document when it was last exported.
    pub(crate) snapshot: Vec<u8>,
    /// What each write since added, in order: imported on top of the snapshot.
    pub(crate) updates: Vec<Vec<u8>>,
}

/// What a write asks of the item it replaces, read without its document.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct ItemState {
    /// The size of its snapshot, 0 for an item that isn't kept.
    pub(crate) snapshot_bytes: i64,
    /// How many updates were written since the snapshot.
    pub(crate) pending_updates: i64,
    /// When it was last written, by its document's stamp.
    pub(crate) written_at: Option<i64>,
}

/// A row to add to the change log.
#[derive(Debug, Clone, Copy)]
pub(crate) struct LogEntry<'a> {
    pub(crate) item: ItemId,
    /// Empty for an item the store doesn't have.
    pub(crate) kind: &'a str,
    pub(crate) deleted: bool,
    /// What changed it; `Err` for an item a sync refused, with why.
    pub(crate) source: std::result::Result<ChangeSource, &'a Refusal>,
    pub(crate) time: i64,
    /// Whether it changed which unsettled clashes the item has.
    pub(crate) clashes_changed: bool,
}

/// A change log row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LogRow {
    pub(crate) seq: i64,
    pub(crate) item: ItemId,
    pub(crate) kind: Kind,
    pub(crate) deleted: bool,
    /// What changed it; `Err` with the refusal for a row of an item a sync refused.
    pub(crate) source: std::result::Result<ChangeSource, Refusal>,
    /// Whether it changed which unsettled clashes the item has.
    pub(crate) clashes_changed: bool,
}

/// What the store says of its last syncs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct SyncRecord {
    pub(crate) last_success: Option<i64>,
    /// The last failure's time and message.
    pub(crate) failure: Option<(i64, String)>,
    /// How many syncs failed in a row.
    pub(crate) failures: u32,
    pub(crate) last_commit: Option<String>,
}

/// An event as the index holds it: its row's number orders an item's events of one time, until it's derived again.
#[derive(Debug, Clone)]
pub(crate) struct EventRow {
    pub(crate) item: ItemId,
    pub(crate) event: Event,
    pub(crate) seq: i64,
}

/// One part an item gives to an aggregate (ADR-008): the target, the target's kind, and the aggregate's name.
pub(crate) type PartKey = (ItemId, Kind, String);

/// What can be read of a store's data: each call sees it at one moment, and calls on a [`Storage::snapshot`] or a
/// [`StorageTransaction`] all see the same one.
pub(crate) trait StorageView {
    /// The item's document; `None` when there's no such item.
    fn document(&self, id: ItemId) -> Result<Option<StoredDocument>>;
    /// Every item with its document's version, encoded, in ID order.
    fn versions(&self) -> Result<Vec<(ItemId, Vec<u8>)>>;
    /// The items' IDs, at most `limit`, in no order.
    fn item_ids(&self, limit: usize) -> Result<Vec<ItemId>>;
    fn item_count(&self) -> Result<usize>;
    fn holds(&self, id: ItemId) -> Result<bool>;
    fn item_state(&self, id: ItemId) -> Result<ItemState>;

    /// The snapshot of a document set aside (design §3.6), the database's record among them.
    fn set_aside(&self, id: ItemId) -> Result<Option<Vec<u8>>>;
    /// Its version, encoded, without reading the document.
    fn set_aside_version(&self, id: ItemId) -> Result<Option<Vec<u8>>>;
    /// Every document set aside with its version, encoded, in ID order.
    fn set_aside_versions(&self) -> Result<Vec<(ItemId, Vec<u8>)>>;
    /// The IDs of the documents set aside, in order.
    fn set_aside_ids(&self) -> Result<Vec<ItemId>>;

    /// A value the store keeps about itself.
    fn meta(&self, key: &str) -> Result<Option<String>>;

    /// The newest sequence number in the change log, 0 when it's empty; and the oldest kept, `None` when it's empty.
    fn log_bounds(&self) -> Result<(i64, Option<i64>)>;
    /// The log's rows after `after`, oldest first; one that doesn't read back is left out.
    fn log_after(&self, after: i64) -> Result<Vec<LogRow>>;
    /// The first row in `(start, end]` that a write of some store on this data logged.
    fn first_write_between(&self, start: i64, end: i64) -> Result<Option<i64>>;
    /// The sync schedule, with the time of the first write no sync has pushed.
    fn schedule(&self) -> Result<Schedule>;
    fn sync_record(&self) -> Result<SyncRecord>;

    /// Whether the index was built for this schema's fields, by this version of sidedb's index.
    fn has_index_for(&self, schema: &Schema) -> Result<bool>;
    /// The kind of an item, as the index holds it.
    fn kind_of(&self, id: ItemId) -> Result<Option<Kind>>;
    /// The item's links of the relation `rel`, any when `None`, from either end, by the item that holds them.
    fn links_of(&self, id: ItemId, rel: Option<&str>, direction: Direction) -> Result<Vec<Edge>>;
    /// The first `limit` unsettled clashes the query matches after the one of that item and field, or all of them, by
    /// item, then field; none of a deleted item. The query's own limit and position aren't read.
    fn clashes(
        &self,
        query: &ClashQuery,
        after: Option<(ItemId, &str)>,
        limit: Option<u64>,
    ) -> Result<Vec<Clash>>;
    /// Whether the index holds a clash of the item, also a deleted one.
    fn has_clashes(&self, id: ItemId) -> Result<bool>;
    /// The derived fields of the item, of `kind`, as the index holds them.
    fn derived_fields(
        &self,
        id: ItemId,
        kind: &Kind,
        schema: &KindSchema,
    ) -> Result<BTreeMap<String, Scalar>>;

    /// The first `limit` items the query matches, or all of them, in its order and after its position, each with its
    /// place there. The query's own limit isn't read. Read from a snapshot: it may take several reads.
    ///
    /// # Errors
    /// [`Error::InvalidArgument`](crate::Error::InvalidArgument) for an order there can't be, or a position made in
    /// another one.
    fn list(&self, query: &Query, limit: Option<u64>) -> Result<Vec<(ItemId, SortPlace)>>;
    /// How many items [`StorageView::list`] gives, up to the query's own limit.
    fn count(&self, query: &Query) -> Result<usize>;
    /// The first `limit` values of the count's field, or all of them, each with how many items have it.
    fn count_by(&self, query: &CountQuery, limit: Option<u64>) -> Result<Vec<(SortValue, u64)>>;
    /// The items the search matches, best first, `skipped` left out and at most `limit` given.
    fn search(&self, query: &SearchQuery, skipped: u32, limit: Option<u64>) -> Result<Vec<ItemId>>;
    /// The first `limit` events the query matches, or all of them, after its position. Read from a snapshot.
    fn events(&self, query: &EventQuery, limit: Option<u64>) -> Result<Vec<EventRow>>;
    /// The place of an event [`StorageView::events`] gave, on the same snapshot.
    fn event_place(&self, row: &EventRow) -> Result<EventPlace>;
    /// How many events fall in each bucket of `width`, in time order.
    fn event_counts(&self, query: &EventQuery, width: i64) -> Result<Vec<(i64, u64)>>;
    /// [`StorageView::event_counts`] of each group, in group order.
    fn event_counts_by_group(
        &self,
        query: &EventQuery,
        width: i64,
    ) -> Result<Vec<(String, i64, u64)>>;
}

/// A store's data. Several stores, in several processes, may be on the same data.
pub(crate) trait Storage: StorageView + Debug {
    /// Begins a transaction, once no other store writes: it waits up to 5 seconds for one.
    fn begin(&self) -> Result<Box<dyn StorageTransaction + '_>>;
    /// The data as it is now, whatever other stores write from here on.
    fn snapshot(&self) -> Result<Box<dyn StorageView + '_>>;
    /// A number that changes when another store commits to the data, never for this one's own commits: how a waiting
    /// store learns of another's write (design §3.5).
    fn data_version(&self) -> Result<i64>;

    /// The connection of a database test's store, for what no rule reads.
    #[cfg(test)]
    fn connection(&self) -> &rusqlite::Connection;
}

/// What is written together or not at all. Dropped before [`StorageTransaction::commit`], it writes nothing.
pub(crate) trait StorageTransaction: StorageView {
    /// Keeps the item's document as `snapshot`, its updates folded in, at `version`.
    fn write_snapshot(
        &self,
        id: ItemId,
        kind: &Kind,
        version: &[u8],
        snapshot: &[u8],
    ) -> Result<()>;
    /// Adds an update to the item's document, now at `version`.
    fn append_update(&self, id: ItemId, version: &[u8], update: &[u8]) -> Result<()>;
    /// Replaces the item's document with one that holds the same item at another version, a trimmed one (design §4.2):
    /// what the index holds of it stays.
    fn replace_document(&self, id: ItemId, version: &[u8], snapshot: &[u8]) -> Result<()>;
    /// Removes the item, its document and all the index holds of it.
    fn remove_item(&self, id: ItemId) -> Result<()>;

    /// Keeps a document set aside, replacing what was.
    fn write_set_aside(&self, id: ItemId, version: &[u8], snapshot: &[u8]) -> Result<()>;
    fn remove_set_aside(&self, id: ItemId) -> Result<()>;

    fn set_meta(&self, key: &str, value: &str) -> Result<()>;
    fn delete_meta(&self, key: &str) -> Result<()>;

    /// Adds a row to the change log, which keeps its newest [`LOG_ROWS`].
    fn log(&self, entry: &LogEntry<'_>) -> Result<()>;
    /// Records that a sync starts now.
    fn record_attempt(&self, now: i64) -> Result<()>;
    /// Records a sync that succeeded: the store's own writes through `pushed_through` are pushed.
    fn record_success(
        &self,
        now: i64,
        pushed_through: Option<i64>,
        last_commit: Option<&str>,
    ) -> Result<()>;
    /// Records a sync the transport failed.
    fn record_failure(&self, now: i64, message: &str) -> Result<()>;

    /// Empties the index, and readies it for `schema`'s fields; [`StorageTransaction::finish_index`] once every item is
    /// written to it.
    fn reset_index(&self, schema: &Schema) -> Result<()>;
    /// Records that the index is `schema`'s.
    fn finish_index(&self, schema: &Schema) -> Result<()>;
    /// Replaces what the index holds of the item, read from its document at `version`, but its clashes. `schema` is its
    /// kind's, `None` for a kind the application doesn't know, whose items are indexed by kind and links only. Its
    /// derived fields go too, until they're derived again. Returns the items it linked to before and links to no more.
    fn write_index(
        &self,
        item: &Item,
        schema: Option<&KindSchema>,
        version: &[u8],
    ) -> Result<Vec<ItemId>>;
    /// Replaces the item's clashes.
    fn write_clashes(&self, id: ItemId, clashes: &[Clash]) -> Result<()>;
    /// Replaces the item's derived fields, only those its kind declares, and its events.
    fn write_derived(
        &self,
        id: ItemId,
        schema: Option<(&Kind, &KindSchema)>,
        derived: &DerivedData,
    ) -> Result<()>;
    /// Replaces the parts the item gives to aggregates. Returns the aggregates it gave a part to or gives one to now.
    fn replace_parts(
        &self,
        id: ItemId,
        parts: &BTreeMap<PartKey, PartValue>,
    ) -> Result<BTreeSet<PartKey>>;
    /// Writes the total of the parts of the aggregate `name` of `target`, an item of `kind`, as its derived field: a
    /// count is an integer; a sum an integer when every part is one and the sum fits, a double otherwise; 0 with no parts.
    fn write_total(
        &self,
        target: ItemId,
        kind: &Kind,
        name: &str,
        combination: Combination,
    ) -> Result<()>;

    fn commit(self: Box<Self>) -> Result<()>;
}
