//! What the store's rules are unit tested on (ADR-013). It keeps the storage's
//! [`contract`](super::storage::contract), but answers a filtered or ordered list, a search or a count only with what a
//! test scripted.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use super::Store;
use super::index_plan::fingerprint::{IndexFingerprint, IndexPart};
use super::index_plan::values::{FieldEntry, searched_texts};
use super::loro_document::{LoroSnapshot, LoroUpdate, LoroVersion, StoredDocument};
use super::storage::{
    AggregateKey, EventRow, ItemState, LOG_ROWS, LogBounds, LogEntry, LogRow, Storage,
    StorageDriver, StorageTransaction, StorageView, SyncRecord,
};
use crate::changes::{ChangeSource, Schedule, SyncFailure, SyncUnderWay};
use crate::expression::PartValue;
use crate::page::{EventPlace, IndexValue, SortPlace};
use crate::query::{ClashQuery, CountQuery, Direction, Edge, Order, Query, SearchQuery};
use crate::schema::{Combination, Schema};
use crate::{Clash, DerivedData, EventQuery, Item, ItemId, Kind, KindSchema, Result, Scalar};

/// Each given once, in turn.
#[derive(Debug, Clone, Default)]
pub(crate) struct ScriptedAnswers {
    pub(crate) lists: VecDeque<Vec<(ItemId, SortPlace)>>,
    pub(crate) value_counts: VecDeque<Vec<(IndexValue, u64)>>,
    pub(crate) searches: VecDeque<Vec<ItemId>>,
    pub(crate) event_counts: VecDeque<Vec<(String, i64, u64)>>,
}

#[derive(Debug, Default)]
pub(crate) struct FakeDriver {
    storages: Mutex<BTreeMap<PathBuf, FakeStorage>>,
    answers: Arc<Mutex<ScriptedAnswers>>,
}

impl FakeDriver {
    pub(crate) fn script(&self, script: impl FnOnce(&mut ScriptedAnswers)) {
        script(&mut self.answers.lock().unwrap());
    }

    pub(crate) fn damage(&self, location: &Path, found: &[&str]) {
        let storages = self.storages.lock().unwrap();
        let damage = found.iter().map(ToString::to_string).collect();
        storages[location].lock().data.damage = damage;
    }
}

impl StorageDriver for FakeDriver {
    fn open(&self, location: &Path) -> Result<Box<dyn Storage + Send>> {
        let mut storages = self.storages.lock().unwrap();
        let in_a_folder = location.parent().is_some_and(Path::is_dir);
        if in_a_folder && !location.exists() {
            storages.remove(location);
            std::fs::write(location, "")?;
        }
        let storage = storages.entry(location.to_owned()).or_insert_with(|| {
            FakeStorage::on(FakeData {
                answers: self.answers.clone(),
                ..FakeData::default()
            })
        });
        Ok(Box::new(storage.another_on_the_same_data()))
    }

    fn open_read_only(&self, location: &Path) -> Result<Box<dyn Storage + Send>> {
        match self.storages.lock().unwrap().get(location) {
            Some(storage) => Ok(Box::new(storage.another_on_the_same_data())),
            None => Err(std::io::Error::from(std::io::ErrorKind::NotFound).into()),
        }
    }

    fn open_scratch(&self) -> Result<Box<dyn Storage + Send>> {
        Ok(Box::new(FakeStorage::default()))
    }

    fn read_meta(&self, location: &Path, key: &str) -> Option<String> {
        let storages = self.storages.lock().unwrap();
        storages.get(location)?.meta(key).unwrap()
    }
}

#[derive(Debug, Clone)]
struct IndexedItem {
    item: Item,
    version: LoroVersion,
    derived: BTreeMap<String, Scalar>,
}

#[derive(Debug, Clone)]
struct LoggedChange {
    row: LogRow,
    time: i64,
}

#[derive(Debug, Clone, Default)]
struct FakeData {
    documents: BTreeMap<ItemId, (LoroVersion, StoredDocument)>,
    set_aside: BTreeMap<ItemId, (LoroVersion, LoroSnapshot)>,
    meta: BTreeMap<String, String>,
    log: VecDeque<LoggedChange>,
    last_seq: i64,
    last_attempt: Option<i64>,
    attempts: u32,
    pushed_through: i64,
    sync_renewed: Option<i64>,
    sync_started_after: i64,
    sync_record: SyncRecord,
    index_signature: Option<String>,
    indexed: BTreeMap<ItemId, IndexedItem>,
    clashes: BTreeMap<ItemId, Vec<Clash>>,
    events: Vec<EventRow>,
    parts: BTreeMap<(AggregateKey, ItemId), PartValue>,
    damage: Vec<String>,
    answers: Arc<Mutex<ScriptedAnswers>>,
}

#[derive(Debug, Default)]
struct SharedData {
    data: FakeData,
    commits_by_handle: Vec<i64>,
}

/// A transaction is one too, on a copy of the data.
#[derive(Debug)]
pub(crate) struct FakeStorage {
    shared: Arc<Mutex<SharedData>>,
    handle: usize,
    commits_to: Option<Arc<Mutex<SharedData>>>,
}

impl Default for FakeStorage {
    fn default() -> Self {
        Self::on(FakeData::default())
    }
}

impl FakeStorage {
    fn on(data: FakeData) -> Self {
        let shared = SharedData {
            data,
            commits_by_handle: vec![0],
        };
        Self {
            shared: Arc::new(Mutex::new(shared)),
            handle: 0,
            commits_to: None,
        }
    }

    pub(crate) fn another_on_the_same_data(&self) -> Self {
        let mut shared = self.lock();
        shared.commits_by_handle.push(0);
        Self {
            shared: self.shared.clone(),
            handle: shared.commits_by_handle.len() - 1,
            commits_to: None,
        }
    }

    pub(super) fn open(&self, schema: Schema) -> Result<Store> {
        Store::on(Box::new(self.another_on_the_same_data()), schema)
    }

    pub(super) fn open_read_only(&self) -> Result<Store> {
        Store::read_only_on(Box::new(self.another_on_the_same_data()))
    }

    pub(super) fn script(&self, script: impl FnOnce(&mut ScriptedAnswers)) {
        script(&mut self.lock().data.answers.lock().unwrap());
    }

    fn lock(&self) -> MutexGuard<'_, SharedData> {
        self.shared.lock().unwrap()
    }

    #[allow(clippy::unnecessary_wraps, reason = "as the storage's methods give it")]
    fn read<T>(&self, read: impl FnOnce(&FakeData) -> T) -> Result<T> {
        Ok(read(&self.lock().data))
    }

    #[allow(clippy::unnecessary_wraps, reason = "as the storage's methods give it")]
    fn write<T>(&self, write: impl FnOnce(&mut FakeData) -> T) -> Result<T> {
        assert!(self.commits_to.is_some(), "only a transaction writes");
        Ok(write(&mut self.lock().data))
    }

    fn write_for_held_item<T>(
        &self,
        id: ItemId,
        write: impl FnOnce(&mut FakeData) -> T,
    ) -> Result<T> {
        assert!(self.holds(id)?, "SQLite's foreign keys refuse it for {id}");
        self.write(write)
    }

    fn answer<T>(&self, of: impl FnOnce(&mut ScriptedAnswers) -> Option<T>, what: &str) -> T {
        let answers = self.lock().data.answers.clone();
        let answer = of(&mut answers.lock().unwrap());
        answer.unwrap_or_else(|| panic!("a test scripts what {what} gives"))
    }
}

fn first<T>(rows: impl IntoIterator<Item = T>, limit: Option<u64>) -> Vec<T> {
    let limit = limit.map_or(usize::MAX, |n| usize::try_from(n).unwrap());
    rows.into_iter().take(limit).collect()
}

fn is_unfiltered_by_id(query: &Query) -> bool {
    query.conditions.is_empty()
        && query.writes.is_empty()
        && query.after.is_none()
        && matches!(query.order, Order::Id)
}

fn as_sqlite_keeps_it(value: &Scalar) -> Option<Scalar> {
    match value {
        Scalar::Bool(b) => Some(Scalar::Int(i64::from(*b))),
        Scalar::Int(_) | Scalar::Float(_) | Scalar::String(_) => Some(value.clone()),
        Scalar::Null | Scalar::List(_) | Scalar::Map(_) => None,
    }
}

impl FakeData {
    fn first_write_time_after(&self, seq: i64) -> Option<i64> {
        self.log
            .iter()
            .find(|LoggedChange { row, .. }| row.seq > seq && row.source == Ok(ChangeSource::Write))
            .map(|logged| logged.time)
    }

    fn first_unpushed_time(&self) -> Option<i64> {
        self.log
            .iter()
            .find(|LoggedChange { row, .. }| {
                row.seq > self.pushed_through
                    && matches!(row.source, Ok(ChangeSource::Write | ChangeSource::Resolve))
            })
            .map(|logged| logged.time)
    }

    fn listed(&self, query: &Query) -> Vec<ItemId> {
        self.indexed
            .values()
            .map(|indexed| &indexed.item)
            .filter(|item| query.kind.as_ref().is_none_or(|kind| item.kind() == kind))
            .filter(|item| query.with_deleted || !item.is_deleted())
            .map(Item::id)
            .collect()
    }

    fn fingerprint(&self, id: ItemId, schema: &Schema) -> IndexFingerprint {
        let mut found = IndexFingerprint::default();
        let IndexedItem {
            item,
            version,
            derived,
        } = &self.indexed[&id];
        let stamps = format!(
            "{:?} {:?}",
            (item.created_by(), item.created_at()),
            (item.last_updated_by(), item.last_updated_at())
        );
        let record = (item.kind(), item.is_deleted(), version.as_bytes(), stamps);
        found.add(IndexPart::Record, &record);
        for (link, held) in item.links() {
            let row = (link.to_string(), &held.rel, held.target);
            found.add(IndexPart::Links, &row);
        }
        if let Some(kind) = schema.get(item.kind()) {
            for field in kind.columns() {
                let (part, value) = if kind.is_derived(field) {
                    let part = if kind.aggregates.contains_key(field) {
                        IndexPart::Aggregates
                    } else {
                        IndexPart::DerivedFields
                    };
                    (part, format!("{:?}", derived.get(field)))
                } else {
                    let entry = FieldEntry::of(item, kind, field);
                    (IndexPart::Fields, format!("{entry:?}"))
                };
                found.add(part, &(field, item.is_deleted(), value));
            }
            for searched in searched_texts(item, kind) {
                found.add(IndexPart::Search, &searched);
            }
        }
        for ((aggregate, _), value) in self.parts.iter().filter(|((_, giver), _)| *giver == id) {
            found.add(IndexPart::Aggregates, &format!("{aggregate:?} {value:?}"));
        }
        let events = self.events.iter().filter(|row| row.item == id);
        for (nth, row) in events.enumerate() {
            found.add(IndexPart::Events, &(nth, format!("{:?}", row.event)));
        }
        for clash in self.clashes.get(&id).into_iter().flatten() {
            found.add(IndexPart::Clashes, &format!("{clash:?}"));
        }
        found
    }
}

impl StorageView for FakeStorage {
    fn document(&self, id: ItemId) -> Result<Option<StoredDocument>> {
        self.read(|data| data.documents.get(&id).map(|(_, stored)| stored.clone()))
    }

    fn versions(&self) -> Result<Vec<(ItemId, LoroVersion)>> {
        self.read(|data| {
            let documents = data.documents.iter();
            documents
                .map(|(id, (version, _))| (*id, version.clone()))
                .collect()
        })
    }

    fn item_ids(&self, limit: usize) -> Result<Vec<ItemId>> {
        self.read(|data| data.documents.keys().take(limit).copied().collect())
    }

    fn item_count(&self) -> Result<usize> {
        self.read(|data| data.documents.len())
    }

    fn holds(&self, id: ItemId) -> Result<bool> {
        self.read(|data| data.documents.contains_key(&id))
    }

    fn item_state(&self, id: ItemId) -> Result<ItemState> {
        self.read(|data| {
            let stored = data.documents.get(&id).map(|(_, stored)| stored);
            let size = |n: usize| i64::try_from(n).unwrap();
            ItemState {
                snapshot_bytes: stored.map_or(0, |stored| size(stored.snapshot.as_bytes().len())),
                pending_updates: stored.map_or(0, |stored| size(stored.updates_since.len())),
                written_at: data
                    .indexed
                    .get(&id)
                    .and_then(|indexed| indexed.item.last_updated_at()),
            }
        })
    }

    fn set_aside(&self, id: ItemId) -> Result<Option<LoroSnapshot>> {
        self.read(|data| {
            data.set_aside
                .get(&id)
                .map(|(_, snapshot)| snapshot.clone())
        })
    }

    fn set_aside_version(&self, id: ItemId) -> Result<Option<LoroVersion>> {
        self.read(|data| data.set_aside.get(&id).map(|(version, _)| version.clone()))
    }

    fn set_aside_versions(&self) -> Result<Vec<(ItemId, LoroVersion)>> {
        self.read(|data| {
            let documents = data.set_aside.iter();
            documents
                .map(|(id, (version, _))| (*id, version.clone()))
                .collect()
        })
    }

    fn set_aside_ids(&self) -> Result<Vec<ItemId>> {
        self.read(|data| data.set_aside.keys().copied().collect())
    }

    fn meta(&self, key: &str) -> Result<Option<String>> {
        self.read(|data| data.meta.get(key).cloned())
    }

    fn damage(&self) -> Result<Vec<String>> {
        self.read(|data| data.damage.clone())
    }

    fn log_bounds(&self) -> Result<LogBounds> {
        self.read(|data| LogBounds {
            oldest: data.log.front().map(|logged| logged.row.seq),
            newest: data.log.back().map_or(0, |logged| logged.row.seq),
        })
    }

    fn log_after(&self, seq: i64) -> Result<Vec<LogRow>> {
        self.read(|data| {
            let rows = data.log.iter().map(|logged| &logged.row);
            rows.filter(|row| row.seq > seq).cloned().collect()
        })
    }

    fn first_write_between(&self, after: i64, through: i64) -> Result<Option<i64>> {
        Ok(self
            .log_after(after)?
            .into_iter()
            .find(|row| row.seq <= through && row.source == Ok(ChangeSource::Write))
            .map(|row| row.seq))
    }

    fn schedule(&self) -> Result<Schedule> {
        self.read(|data| Schedule {
            last_attempt: data.last_attempt,
            attempts: data.attempts,
            failures: data.sync_record.failures_in_a_row,
            pending_since: data.first_unpushed_time(),
            under_way: data.sync_renewed.map(|renewed| SyncUnderWay {
                renewed,
                written_since: data.first_write_time_after(data.sync_started_after),
            }),
        })
    }

    fn sync_record(&self) -> Result<SyncRecord> {
        self.read(|data| data.sync_record.clone())
    }

    fn has_index_for(&self, schema: &Schema) -> Result<bool> {
        self.read(|data| data.index_signature == Some(schema.index_signature()))
    }

    fn fingerprints(&self, schema: &Schema) -> Result<BTreeMap<ItemId, IndexFingerprint>> {
        self.read(|data| {
            let ids = data.indexed.keys();
            ids.map(|id| (*id, data.fingerprint(*id, schema))).collect()
        })
    }

    fn kind_of(&self, id: ItemId) -> Result<Option<Kind>> {
        self.read(|data| {
            data.indexed
                .get(&id)
                .map(|indexed| indexed.item.kind().clone())
        })
    }

    fn links_of(&self, id: ItemId, rel: Option<&str>, direction: Direction) -> Result<Vec<Edge>> {
        self.read(|data| {
            let mut edges = Vec::new();
            for (from, indexed) in &data.indexed {
                for (link, held) in indexed.item.links() {
                    let here = match direction {
                        Direction::Outgoing => *from == id,
                        Direction::Incoming => held.target == id,
                        Direction::Both => *from == id || held.target == id,
                    };
                    if here && rel.is_none_or(|rel| rel == held.rel) {
                        edges.push(Edge {
                            link,
                            rel: held.rel.clone(),
                            from: *from,
                            to: held.target,
                        });
                    }
                }
            }
            edges
        })
    }

    fn clashes(
        &self,
        query: &ClashQuery,
        after: Option<(ItemId, &str)>,
        limit: Option<u64>,
    ) -> Result<Vec<Clash>> {
        self.read(|data| {
            let mut found: Vec<&Clash> = data
                .clashes
                .iter()
                .filter(|(id, _)| query.item.is_none_or(|item| item == **id))
                .filter(|(id, _)| {
                    data.indexed.get(id).is_some_and(|indexed| {
                        let kind = indexed.item.kind();
                        !indexed.item.is_deleted()
                            && query.kind.as_ref().is_none_or(|wanted| wanted == kind)
                    })
                })
                .flat_map(|(_, clashes)| clashes)
                .filter(|clash| after.is_none_or(|after| (clash.item, &*clash.field) > after))
                .collect();
            found.sort_by(|a, b| (a.item, &a.field).cmp(&(b.item, &b.field)));
            first(found.into_iter().cloned(), limit)
        })
    }

    fn has_clashes(&self, id: ItemId) -> Result<bool> {
        self.read(|data| data.clashes.contains_key(&id))
    }

    fn derived_fields(
        &self,
        id: ItemId,
        _: &Kind,
        schema: &KindSchema,
    ) -> Result<BTreeMap<String, Scalar>> {
        self.read(|data| {
            let derived = data.indexed.get(&id).map(|indexed| indexed.derived.clone());
            let mut derived = derived.unwrap_or_default();
            derived.retain(|field, _| schema.is_derived(field));
            derived
        })
    }

    fn list(&self, query: &Query, limit: Option<u64>) -> Result<Vec<(ItemId, SortPlace)>> {
        if is_unfiltered_by_id(query) {
            let listed = self.read(|data| data.listed(query))?;
            let places = listed.into_iter().map(|id| (id, SortPlace::Time(None)));
            return Ok(first(places, limit));
        }
        Ok(first(
            self.answer(|answers| answers.lists.pop_front(), "a list"),
            limit,
        ))
    }

    fn count(&self, query: &Query) -> Result<usize> {
        Ok(self.list(query, query.limit.map(u64::from))?.len())
    }

    fn count_by(&self, _: &CountQuery, limit: Option<u64>) -> Result<Vec<(IndexValue, u64)>> {
        Ok(first(
            self.answer(|answers| answers.value_counts.pop_front(), "a count"),
            limit,
        ))
    }

    fn search(&self, _: &SearchQuery, skipped: u32, limit: Option<u64>) -> Result<Vec<ItemId>> {
        let found = self.answer(|answers| answers.searches.pop_front(), "a search");
        Ok(first(found.into_iter().skip(skipped as usize), limit))
    }

    fn events(&self, query: &EventQuery, limit: Option<u64>) -> Result<Vec<EventRow>> {
        let whole = EventQuery {
            limit: query.limit,
            ..EventQuery::new()
        };
        assert!(
            format!("{query:?}") == format!("{whole:?}"),
            "the fake gives every event, oldest first: {query:?}"
        );
        self.read(|data| {
            let mut rows = data.events.clone();
            rows.sort_by_key(|row| (row.event.time, row.item, row.seq));
            first(rows, limit)
        })
    }

    fn event_place(&self, row: &EventRow) -> Result<EventPlace> {
        self.read(|data| {
            let (time, item) = (row.event.time, row.item);
            let before = data.events.iter().filter(|other| {
                other.item == item && other.event.time == time && other.seq <= row.seq
            });
            EventPlace {
                time,
                item,
                nth: NonZeroU32::new(u32::try_from(before.count()).unwrap()).unwrap(),
            }
        })
    }

    fn event_counts(&self, query: &EventQuery, width: i64) -> Result<Vec<(i64, u64)>> {
        let counts = self.event_counts_by_group(query, width)?;
        Ok(counts
            .into_iter()
            .map(|(_, bucket, count)| (bucket, count))
            .collect())
    }

    fn event_counts_by_group(&self, _: &EventQuery, _: i64) -> Result<Vec<(String, i64, u64)>> {
        Ok(self.answer(
            |answers| answers.event_counts.pop_front(),
            "a count of events",
        ))
    }
}

impl Storage for FakeStorage {
    fn begin(&self) -> Result<Box<dyn StorageTransaction + '_>> {
        Ok(Box::new(Self {
            handle: self.handle,
            commits_to: Some(self.shared.clone()),
            ..Self::on(self.lock().data.clone())
        }))
    }

    fn snapshot(&self) -> Result<Box<dyn StorageView + '_>> {
        Ok(Box::new(Self::on(self.lock().data.clone())))
    }

    fn data_version(&self) -> Result<i64> {
        let commits = &self.lock().commits_by_handle;
        Ok(commits.iter().sum::<i64>() - commits[self.handle])
    }

    fn connection(&self) -> &rusqlite::Connection {
        panic!("a fake storage has no connection")
    }
}

impl StorageTransaction for FakeStorage {
    fn write_snapshot(
        &self,
        id: ItemId,
        _: &Kind,
        version: &LoroVersion,
        snapshot: &LoroSnapshot,
    ) -> Result<()> {
        self.write(|data| {
            let stored = StoredDocument {
                snapshot: snapshot.clone(),
                updates_since: Vec::new(),
            };
            data.documents.insert(id, (version.clone(), stored));
        })
    }

    fn append_update(&self, id: ItemId, version: &LoroVersion, update: &LoroUpdate) -> Result<()> {
        self.write(|data| {
            let (kept, stored) = data.documents.get_mut(&id).expect("an item it holds");
            *kept = version.clone();
            stored.updates_since.push(update.clone());
        })
    }

    fn replace_document(
        &self,
        id: ItemId,
        version: &LoroVersion,
        snapshot: &LoroSnapshot,
    ) -> Result<()> {
        assert!(self.holds(id)?, "an item it holds");
        self.write(|data| {
            let before = data.documents.get(&id).map(|(version, _)| version);
            if let Some(indexed) = data.indexed.get_mut(&id)
                && before == Some(&indexed.version)
            {
                indexed.version = version.clone();
            }
        })?;
        self.write_snapshot(id, &Kind::new("its own"), version, snapshot)
    }

    fn remove_item(&self, id: ItemId) -> Result<()> {
        self.write(|data| {
            data.documents.remove(&id);
            data.indexed.remove(&id);
            data.clashes.remove(&id);
            data.events.retain(|row| row.item != id);
            data.parts.retain(|(_, item), _| *item != id);
        })
    }

    fn write_set_aside(
        &self,
        id: ItemId,
        version: &LoroVersion,
        snapshot: &LoroSnapshot,
    ) -> Result<()> {
        self.write(|data| {
            data.set_aside
                .insert(id, (version.clone(), snapshot.clone()));
        })
    }

    fn remove_set_aside(&self, id: ItemId) -> Result<()> {
        self.write(|data| {
            data.set_aside.remove(&id);
        })
    }

    fn set_meta(&self, key: &str, value: &str) -> Result<()> {
        self.write(|data| {
            data.meta.insert(key.to_owned(), value.to_owned());
        })
    }

    fn delete_meta(&self, key: &str) -> Result<()> {
        self.write(|data| {
            data.meta.remove(key);
        })
    }

    fn log(&self, entry: &LogEntry<'_>) -> Result<()> {
        self.write(|data| {
            data.last_seq += 1;
            let row = LogRow {
                seq: data.last_seq,
                item: entry.item,
                kind: Kind::new(entry.kind),
                deleted: entry.deleted,
                source: entry.source.map_err(Clone::clone),
                clashes_changed: entry.clashes_changed,
            };
            data.log.push_back(LoggedChange {
                row,
                time: entry.time,
            });
            if data.log.len() > usize::try_from(LOG_ROWS).unwrap() {
                data.log.pop_front();
            }
        })
    }

    fn record_attempt(&self, now: i64) -> Result<u32> {
        let started_after = self.log_bounds()?.newest;
        self.write(|data| {
            data.last_attempt = Some(now);
            data.attempts += 1;
            data.sync_renewed = Some(now);
            data.sync_started_after = started_after;
        })?;
        self.read(|data| data.attempts)
    }

    fn renew_sync(&self, attempt: u32, now: i64) -> Result<()> {
        self.write(|data| {
            if data.attempts == attempt && data.sync_renewed.is_some() {
                data.sync_renewed = Some(now);
            }
        })
    }

    fn end_sync(&self, attempt: u32) -> Result<()> {
        self.write(|data| {
            if data.attempts == attempt {
                data.sync_renewed = None;
            }
        })
    }

    fn record_success(
        &self,
        now: i64,
        pushed_through: Option<i64>,
        last_commit: Option<&str>,
    ) -> Result<()> {
        self.write(|data| {
            data.sync_record.last_success = Some(now);
            data.sync_record.failures_in_a_row = 0;
            data.pushed_through = data.pushed_through.max(pushed_through.unwrap_or(0));
            if let Some(commit) = last_commit {
                data.sync_record.last_commit = Some(commit.to_owned());
            }
        })
    }

    fn record_failure(&self, failure: &SyncFailure) -> Result<()> {
        self.write(|data| {
            data.sync_record.failures_in_a_row += 1;
            data.sync_record.last_failure = Some(failure.clone());
        })
    }

    fn reset_index(&self, _: &Schema) -> Result<()> {
        self.write(|data| {
            data.index_signature = None;
            data.indexed.clear();
            data.clashes.clear();
            data.events.clear();
            data.parts.clear();
        })
    }

    fn finish_index(&self, schema: &Schema) -> Result<()> {
        self.write(|data| data.index_signature = Some(schema.index_signature()))
    }

    fn write_index(
        &self,
        item: &Item,
        _: Option<&KindSchema>,
        version: &LoroVersion,
    ) -> Result<Vec<ItemId>> {
        self.write_for_held_item(item.id(), |data| {
            let indexed = IndexedItem {
                item: item.clone(),
                version: version.clone(),
                derived: BTreeMap::new(),
            };
            let before = data.indexed.insert(item.id(), indexed);
            let held = before.iter().flat_map(|before| before.item.links());
            held.map(|(_, link)| link.target)
                .filter(|target| !item.links().any(|(_, link)| link.target == *target))
                .collect()
        })
    }

    fn write_clashes(&self, id: ItemId, clashes: &[Clash]) -> Result<()> {
        self.write_for_held_item(id, |data| {
            data.clashes.remove(&id);
            if !clashes.is_empty() {
                data.clashes.insert(id, clashes.to_vec());
            }
        })
    }

    fn write_derived(
        &self,
        id: ItemId,
        schema: Option<(&Kind, &KindSchema)>,
        derived: &DerivedData,
    ) -> Result<()> {
        self.write_for_held_item(id, |data| {
            data.events.retain(|row| row.item != id);
            let newest = data.events.iter().map(|row| row.seq).max().unwrap_or(0);
            for (seq, event) in (newest + 1..).zip(&derived.events) {
                data.events.push(EventRow {
                    item: id,
                    event: event.clone(),
                    seq,
                });
            }
            let indexed = data.indexed.get_mut(&id);
            if let (Some(indexed), Some((_, schema))) = (indexed, schema) {
                let totals = &schema.aggregates;
                indexed
                    .derived
                    .retain(|field, _| totals.contains_key(field));
                for (field, value) in &derived.fields {
                    if schema.is_derived(field)
                        && !totals.contains_key(field)
                        && let Some(value) = as_sqlite_keeps_it(value)
                    {
                        indexed.derived.insert(field.clone(), value);
                    }
                }
            }
        })
    }

    fn replace_parts(
        &self,
        id: ItemId,
        parts: &BTreeMap<AggregateKey, PartValue>,
    ) -> Result<BTreeSet<AggregateKey>> {
        self.write_for_held_item(id, |data| {
            let mut changed: BTreeSet<AggregateKey> = parts.keys().cloned().collect();
            data.parts.retain(|(key, item), _| {
                if *item == id {
                    changed.insert(key.clone());
                }
                *item != id
            });
            for (key, value) in parts {
                data.parts.insert((key.clone(), id), *value);
            }
            changed
        })
    }

    #[allow(
        clippy::cast_precision_loss,
        reason = "a sum past an integer is a double"
    )]
    fn write_total(&self, aggregate: &AggregateKey, combination: Combination) -> Result<()> {
        self.write(|data| {
            let parts: Vec<PartValue> = data
                .parts
                .iter()
                .filter(|((key, _), _)| key == aggregate)
                .map(|(_, value)| *value)
                .collect();
            let whole = parts.iter().try_fold(0_i64, |sum, part| match part {
                PartValue::Int(n) => sum.checked_add(*n),
                PartValue::Float(_) => None,
            });
            let total = match (combination, whole) {
                (Combination::Count, _) => Scalar::Int(i64::try_from(parts.len()).unwrap()),
                (Combination::Sum, Some(sum)) => Scalar::Int(sum),
                (Combination::Sum, None) => Scalar::Float(
                    parts
                        .iter()
                        .map(|part| match part {
                            PartValue::Int(n) => *n as f64,
                            PartValue::Float(n) => *n,
                        })
                        .sum(),
                ),
            };
            if let Some(indexed) = data.indexed.get_mut(&aggregate.target) {
                indexed.derived.insert(aggregate.name.clone(), total);
            }
        })
    }

    fn commit(self: Box<Self>) -> Result<()> {
        let origin = self.commits_to.as_ref().expect("a transaction");
        let mut origin = origin.lock().unwrap();
        origin.data = self.lock().data.clone();
        origin.commits_by_handle[self.handle] += 1;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::storage::contract::CONTRACT;

    #[test]
    fn it_keeps_the_storage_contract() {
        for (name, keeps) in CONTRACT {
            println!("{name}");
            let one = FakeStorage::default();
            let other = one.another_on_the_same_data();
            keeps(&one, &other);
        }
    }

    #[test]
    fn it_gives_each_scripted_answer_once() {
        let storage = FakeStorage::default();
        let ids = [ItemId::generate(), ItemId::generate(), ItemId::generate()];
        let place = |n| SortPlace::Time(Some(n));
        let listed = vec![(ids[1], place(1)), (ids[0], place(2))];
        storage.script(|answers| {
            answers.lists.push_back(listed.clone());
            answers.searches.push_back(ids.to_vec());
            answers
                .value_counts
                .push_back(vec![(IndexValue::Integer(1), 2)]);
            answers.event_counts.push_back(vec![("S1".into(), 0, 3)]);
            answers.event_counts.push_back(vec![(String::new(), 5, 4)]);
        });
        let by_time = Query::all().order(Order::Creation);
        assert_eq!(storage.list(&by_time, Some(1)).unwrap(), listed[..1]);
        let search = SearchQuery::new("text");
        assert_eq!(storage.search(&search, 1, Some(1)).unwrap(), ids[1..2]);
        let by_status = CountQuery::new(Query::kind("task"), "status");
        assert_eq!(
            storage.count_by(&by_status, None).unwrap(),
            [(IndexValue::Integer(1), 2)]
        );
        let every = EventQuery::new();
        assert_eq!(
            storage.event_counts_by_group(&every, 1).unwrap(),
            [("S1".to_owned(), 0, 3)]
        );
        assert_eq!(storage.event_counts(&every, 1).unwrap(), [(5, 4)]);
    }
}
