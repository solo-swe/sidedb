//! Where a store keeps its data (ADR-013). The store's rules are written against these traits, and none is in an
//! implementation.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Debug;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::index_plan::fingerprint::IndexFingerprint;
use super::loro_document::{LoroSnapshot, LoroUpdate, LoroVersion, StoredDocument};
use crate::changes::{ChangeSource, Schedule, SyncFailure};
use crate::expression::PartValue;
use crate::page::{EventPlace, IndexValue, SortPlace};
use crate::query::{ClashQuery, CountQuery, Direction, Edge, Query, SearchQuery};
use crate::schema::{Combination, Schema};
use crate::{
    Clash, DerivedData, Event, EventQuery, Item, ItemId, Kind, KindSchema, Refusal, Result, Scalar,
};

#[cfg(test)]
pub(super) mod contract;

pub(crate) const LOG_ROWS: i64 = 10_000;

/// All zero for an item that isn't kept.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct ItemState {
    pub(crate) snapshot_bytes: i64,
    pub(crate) pending_updates: i64,
    pub(crate) written_at: Option<i64>,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct LogEntry<'a> {
    pub(crate) item: ItemId,
    /// Empty for an item the store doesn't have.
    pub(crate) kind: &'a str,
    pub(crate) deleted: bool,
    pub(crate) source: std::result::Result<ChangeSource, &'a Refusal>,
    pub(crate) time: i64,
    pub(crate) clashes_changed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LogRow {
    pub(crate) seq: i64,
    pub(crate) item: ItemId,
    pub(crate) kind: Kind,
    pub(crate) deleted: bool,
    pub(crate) source: std::result::Result<ChangeSource, Refusal>,
    pub(crate) clashes_changed: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct LogBounds {
    pub(crate) oldest: Option<i64>,
    /// 0 for an empty log.
    pub(crate) newest: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct SyncRecord {
    pub(crate) last_success: Option<i64>,
    pub(crate) last_failure: Option<SyncFailure>,
    pub(crate) failures_in_a_row: u32,
    pub(crate) last_commit: Option<String>,
}

#[derive(Debug, Clone)]
pub(crate) struct EventRow {
    pub(crate) item: ItemId,
    pub(crate) event: Event,
    pub(crate) seq: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct AggregateKey {
    pub(crate) target: ItemId,
    pub(crate) kind: Kind,
    pub(crate) name: String,
}

pub(crate) trait StorageView {
    fn document(&self, id: ItemId) -> Result<Option<StoredDocument>>;
    fn versions(&self) -> Result<Vec<(ItemId, LoroVersion)>>;
    fn item_ids(&self, limit: usize) -> Result<Vec<ItemId>>;
    fn item_count(&self) -> Result<usize>;
    fn holds(&self, id: ItemId) -> Result<bool>;
    fn item_state(&self, id: ItemId) -> Result<ItemState>;

    fn set_aside(&self, id: ItemId) -> Result<Option<LoroSnapshot>>;
    fn set_aside_version(&self, id: ItemId) -> Result<Option<LoroVersion>>;
    fn set_aside_versions(&self) -> Result<Vec<(ItemId, LoroVersion)>>;
    fn set_aside_ids(&self) -> Result<Vec<ItemId>>;

    fn meta(&self, key: &str) -> Result<Option<String>>;
    /// What the storage finds wrong with what it is kept in, a line each: none for a sound one.
    fn damage(&self) -> Result<Vec<String>>;

    fn log_bounds(&self) -> Result<LogBounds>;
    fn log_after(&self, seq: i64) -> Result<Vec<LogRow>>;
    fn first_write_between(&self, after: i64, through: i64) -> Result<Option<i64>>;
    fn schedule(&self) -> Result<Schedule>;
    fn sync_record(&self) -> Result<SyncRecord>;

    fn has_index_for(&self, schema: &Schema) -> Result<bool>;
    /// Every item's in the index, built for `schema`: the same in any two indexes of the same documents. It reads the
    /// whole index.
    fn fingerprints(&self, schema: &Schema) -> Result<BTreeMap<ItemId, IndexFingerprint>>;
    fn kind_of(&self, id: ItemId) -> Result<Option<Kind>>;
    fn links_of(&self, id: ItemId, rel: Option<&str>, direction: Direction) -> Result<Vec<Edge>>;
    fn clashes(
        &self,
        query: &ClashQuery,
        after: Option<(ItemId, &str)>,
        limit: Option<u64>,
    ) -> Result<Vec<Clash>>;
    /// Unlike [`StorageView::clashes`], also a deleted item's.
    fn has_clashes(&self, id: ItemId) -> Result<bool>;
    fn derived_fields(
        &self,
        id: ItemId,
        kind: &Kind,
        schema: &KindSchema,
    ) -> Result<BTreeMap<String, Scalar>>;

    /// `limit` instead of the query's own. It may take several reads: call it on a snapshot.
    fn list(&self, query: &Query, limit: Option<u64>) -> Result<Vec<(ItemId, SortPlace)>>;
    fn count(&self, query: &Query) -> Result<usize>;
    fn count_by(&self, query: &CountQuery, limit: Option<u64>) -> Result<Vec<(IndexValue, u64)>>;
    fn search(&self, query: &SearchQuery, skipped: u32, limit: Option<u64>) -> Result<Vec<ItemId>>;
    /// `limit` instead of the query's own. It may take several reads: call it on a snapshot.
    fn events(&self, query: &EventQuery, limit: Option<u64>) -> Result<Vec<EventRow>>;
    fn event_place(&self, row: &EventRow) -> Result<EventPlace>;
    fn event_counts(&self, query: &EventQuery, bucket_width: i64) -> Result<Vec<(i64, u64)>>;
    fn event_counts_by_group(
        &self,
        query: &EventQuery,
        bucket_width: i64,
    ) -> Result<Vec<(String, i64, u64)>>;
}

pub(crate) trait Storage: StorageView + Debug {
    /// Waits up to 5 seconds for another store's transaction to end.
    fn begin(&self) -> Result<Box<dyn StorageTransaction + '_>>;
    fn snapshot(&self) -> Result<Box<dyn StorageView + '_>>;
    /// Changes when another store commits, never for this one's own commits (design §3.5).
    fn data_version(&self) -> Result<i64>;

    #[cfg(test)]
    fn connection(&self) -> &rusqlite::Connection;
}

pub(crate) trait StorageDriver: Debug + Send + Sync {
    fn open(&self, location: &Path) -> Result<Box<dyn Storage + Send>>;
    fn open_read_only(&self, location: &Path) -> Result<Box<dyn Storage + Send>>;
    /// An empty one in memory, gone when it's dropped.
    fn open_scratch(&self) -> Result<Box<dyn Storage + Send>>;
    /// The value of a `meta` key, also of a storage [`StorageDriver::open_read_only`] refuses, as far as it reads.
    fn read_meta(&self, location: &Path, key: &str) -> Option<String>;
}

#[derive(Debug, Clone)]
pub(crate) struct StoragePlace {
    driver: Arc<dyn StorageDriver>,
    location: PathBuf,
}

impl StoragePlace {
    pub(crate) fn new(driver: Arc<dyn StorageDriver>, location: impl Into<PathBuf>) -> Self {
        Self {
            driver,
            location: location.into(),
        }
    }

    pub(crate) fn with_location(&self, location: impl Into<PathBuf>) -> Self {
        Self::new(self.driver.clone(), location)
    }

    pub(crate) fn storage(&self) -> Result<Box<dyn Storage + Send>> {
        self.driver.open(&self.location)
    }

    pub(crate) fn storage_to_read(&self) -> Result<Box<dyn Storage + Send>> {
        self.driver.open_read_only(&self.location)
    }

    pub(crate) fn scratch_storage(&self) -> Result<Box<dyn Storage + Send>> {
        self.driver.open_scratch()
    }

    pub(crate) fn meta(&self, key: &str) -> Option<String> {
        self.driver.read_meta(&self.location, key)
    }
}

/// Dropped before [`StorageTransaction::commit`], it writes nothing.
pub(crate) trait StorageTransaction: StorageView {
    fn write_snapshot(
        &self,
        id: ItemId,
        kind: &Kind,
        version: &LoroVersion,
        snapshot: &LoroSnapshot,
    ) -> Result<()>;
    fn append_update(&self, id: ItemId, version: &LoroVersion, update: &LoroUpdate) -> Result<()>;
    /// For a document that holds the same item, a trimmed one (design §4.2): what the index holds of it stays.
    fn replace_document(
        &self,
        id: ItemId,
        version: &LoroVersion,
        snapshot: &LoroSnapshot,
    ) -> Result<()>;
    fn remove_item(&self, id: ItemId) -> Result<()>;

    fn write_set_aside(
        &self,
        id: ItemId,
        version: &LoroVersion,
        snapshot: &LoroSnapshot,
    ) -> Result<()>;
    fn remove_set_aside(&self, id: ItemId) -> Result<()>;

    fn set_meta(&self, key: &str, value: &str) -> Result<()>;
    fn delete_meta(&self, key: &str) -> Result<()>;

    /// Drops the oldest row past [`LOG_ROWS`].
    fn log(&self, entry: &LogEntry<'_>) -> Result<()>;
    /// Marks the attempt's sync as the one under way. Returns the attempt's number.
    fn record_attempt(&self, now: i64) -> Result<u32>;
    /// Does nothing once another attempt's sync is the one under way, or none is.
    fn renew_sync(&self, attempt: u32, now: i64) -> Result<()>;
    /// Does nothing once another attempt's sync is the one under way.
    fn end_sync(&self, attempt: u32) -> Result<()>;
    fn record_success(
        &self,
        now: i64,
        pushed_through: Option<i64>,
        last_commit: Option<&str>,
    ) -> Result<()>;
    fn record_failure(&self, failure: &SyncFailure) -> Result<()>;

    fn reset_index(&self, schema: &Schema) -> Result<()>;
    fn finish_index(&self, schema: &Schema) -> Result<()>;
    /// Drops the item's derived fields, and leaves its clashes. Returns the items it no longer links to.
    fn write_index(
        &self,
        item: &Item,
        schema: Option<&KindSchema>,
        version: &LoroVersion,
    ) -> Result<Vec<ItemId>>;
    fn write_clashes(&self, id: ItemId, clashes: &[Clash]) -> Result<()>;
    /// Leaves the aggregates' totals.
    fn write_derived(
        &self,
        id: ItemId,
        schema: Option<(&Kind, &KindSchema)>,
        derived: &DerivedData,
    ) -> Result<()>;
    /// Returns the aggregates whose parts changed.
    fn replace_parts(
        &self,
        id: ItemId,
        parts: &BTreeMap<AggregateKey, PartValue>,
    ) -> Result<BTreeSet<AggregateKey>>;
    /// A sum is an integer while every part is one and it fits, a double otherwise.
    fn write_total(&self, aggregate: &AggregateKey, combination: Combination) -> Result<()>;

    fn commit(self: Box<Self>) -> Result<()>;
}
