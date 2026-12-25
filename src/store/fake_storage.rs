//! A [`Storage`] in memory, for the unit tests of the store's rules (ADR-013). It keeps the storage's contract, checked
//! with SQLite's on the same tests ([`contract`](super::storage::contract)), but for the queries that are SQLite's to
//! answer: a list in an order or with filters, a search and the counts give what a test scripted
//! ([`FakeStorage::script`]).

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::num::NonZeroU32;
use std::sync::{Arc, Mutex, MutexGuard};

use super::storage::{
    EventRow, ItemState, LOG_ROWS, LogEntry, LogRow, PartKey, Storage, StorageTransaction,
    StorageView, StoredDocument, SyncRecord,
};
use crate::changes::{ChangeSource, Schedule};
use crate::expression::PartValue;
use crate::page::{EventPlace, SortPlace, SortValue};
use crate::query::{ClashQuery, CountQuery, Direction, Edge, Order, Query, SearchQuery};
use crate::schema::{Combination, Schema};
use crate::{Clash, DerivedData, EventQuery, Item, ItemId, Kind, KindSchema, Result, Scalar};

/// What a test has the queries give, each answer once, in turn.
#[derive(Debug, Clone, Default)]
pub(super) struct ScriptedAnswers {
    pub(super) lists: VecDeque<Vec<(ItemId, SortPlace)>>,
    pub(super) value_counts: VecDeque<Vec<(SortValue, u64)>>,
    pub(super) searches: VecDeque<Vec<ItemId>>,
    pub(super) event_counts: VecDeque<Vec<(String, i64, u64)>>,
}

/// What the index holds of an item.
#[derive(Debug, Clone)]
struct IndexedItem {
    item: Item,
    derived: BTreeMap<String, Scalar>,
}

/// All a storage keeps.
#[derive(Debug, Clone, Default)]
struct FakeData {
    documents: BTreeMap<ItemId, (Vec<u8>, StoredDocument)>,
    set_aside: BTreeMap<ItemId, (Vec<u8>, Vec<u8>)>,
    meta: BTreeMap<String, String>,
    /// The log's rows, each with its time.
    log: VecDeque<(LogRow, i64)>,
    /// The number of the log's newest row, also once it's empty.
    logged: i64,
    last_attempt: Option<i64>,
    attempts: u32,
    pushed_through: i64,
    synced: SyncRecord,
    /// The signature of the schema the index was finished for.
    index: Option<String>,
    indexed: BTreeMap<ItemId, IndexedItem>,
    clashes: BTreeMap<ItemId, Vec<Clash>>,
    events: Vec<EventRow>,
    parts: BTreeMap<(PartKey, ItemId), PartValue>,
    answers: ScriptedAnswers,
}

/// The data several storages share, and how many commits each made.
#[derive(Debug, Default)]
struct SharedData {
    data: FakeData,
    commits: Vec<i64>,
}

/// One storage on data in memory; [`FakeStorage::another`] is another on the same.
#[derive(Debug)]
pub(crate) struct FakeStorage {
    shared: Arc<Mutex<SharedData>>,
    /// Which of the storages on the data it is.
    number: usize,
    /// For a transaction, whose data is a copy: what it is copied back to when it commits.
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
            commits: vec![0],
        };
        Self {
            shared: Arc::new(Mutex::new(shared)),
            number: 0,
            commits_to: None,
        }
    }

    /// Another storage on the same data, as another process opens it.
    pub(crate) fn another(&self) -> Self {
        let mut shared = self.lock();
        shared.commits.push(0);
        Self {
            shared: self.shared.clone(),
            number: shared.commits.len() - 1,
            commits_to: None,
        }
    }

    /// Scripts what the queries give next.
    pub(super) fn script(&self, script: impl FnOnce(&mut ScriptedAnswers)) {
        script(&mut self.lock().data.answers);
    }

    fn lock(&self) -> MutexGuard<'_, SharedData> {
        self.shared.lock().unwrap()
    }

    #[allow(clippy::unnecessary_wraps, reason = "as the storage's methods give it")]
    fn read<T>(&self, read: impl FnOnce(&FakeData) -> T) -> Result<T> {
        Ok(read(&self.lock().data))
    }

    /// Changes a transaction's own copy of the data.
    #[allow(clippy::unnecessary_wraps, reason = "as the storage's methods give it")]
    fn write<T>(&self, write: impl FnOnce(&mut FakeData) -> T) -> Result<T> {
        assert!(self.commits_to.is_some(), "only a transaction writes");
        Ok(write(&mut self.lock().data))
    }

    fn answer<T>(&self, of: impl FnOnce(&mut ScriptedAnswers) -> Option<T>, what: &str) -> T {
        of(&mut self.lock().data.answers)
            .unwrap_or_else(|| panic!("a test scripts what {what} gives"))
    }
}

/// The first `limit` of `rows`, or all of them.
fn first<T>(rows: impl IntoIterator<Item = T>, limit: Option<u64>) -> Vec<T> {
    let limit = limit.map_or(usize::MAX, |n| usize::try_from(n).unwrap());
    rows.into_iter().take(limit).collect()
}

/// Whether the items by ID answer the query: one of them all, or of a kind.
fn is_plain(query: &Query) -> bool {
    query.conditions.is_empty()
        && query.writes.is_empty()
        && query.after.is_none()
        && matches!(query.order, Order::Id)
}

/// The scalar as an index column holds it: a boolean as 1 or 0; none for a null, a list or a map.
fn column_value(value: &Scalar) -> Option<Scalar> {
    match value {
        Scalar::Bool(b) => Some(Scalar::Int(i64::from(*b))),
        Scalar::Int(_) | Scalar::Float(_) | Scalar::String(_) => Some(value.clone()),
        Scalar::Null | Scalar::List(_) | Scalar::Map(_) => None,
    }
}

impl FakeData {
    /// The number of the row of the first write after `after` that a sync pushes, and its time.
    fn own_write_after(&self, after: i64) -> Option<i64> {
        self.log
            .iter()
            .find(|(row, _)| {
                row.seq > after
                    && matches!(row.source, Ok(ChangeSource::Write | ChangeSource::Resolve))
            })
            .map(|(_, time)| *time)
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
}

impl StorageView for FakeStorage {
    fn document(&self, id: ItemId) -> Result<Option<StoredDocument>> {
        self.read(|data| data.documents.get(&id).map(|(_, stored)| stored.clone()))
    }

    fn versions(&self) -> Result<Vec<(ItemId, Vec<u8>)>> {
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
                snapshot_bytes: stored.map_or(0, |stored| size(stored.snapshot.len())),
                pending_updates: stored.map_or(0, |stored| size(stored.updates.len())),
                written_at: data
                    .indexed
                    .get(&id)
                    .and_then(|indexed| indexed.item.last_updated_at()),
            }
        })
    }

    fn set_aside(&self, id: ItemId) -> Result<Option<Vec<u8>>> {
        self.read(|data| data.set_aside.get(&id).map(|(_, bytes)| bytes.clone()))
    }

    fn set_aside_version(&self, id: ItemId) -> Result<Option<Vec<u8>>> {
        self.read(|data| data.set_aside.get(&id).map(|(version, _)| version.clone()))
    }

    fn set_aside_versions(&self) -> Result<Vec<(ItemId, Vec<u8>)>> {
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

    fn log_bounds(&self) -> Result<(i64, Option<i64>)> {
        self.read(|data| {
            let newest = data.log.back().map_or(0, |(row, _)| row.seq);
            (newest, data.log.front().map(|(row, _)| row.seq))
        })
    }

    fn log_after(&self, after: i64) -> Result<Vec<LogRow>> {
        self.read(|data| {
            let rows = data.log.iter().map(|(row, _)| row);
            rows.filter(|row| row.seq > after).cloned().collect()
        })
    }

    fn first_write_between(&self, start: i64, end: i64) -> Result<Option<i64>> {
        self.read(|data| {
            let mut rows = data.log.iter().map(|(row, _)| row);
            rows.find(|row| {
                row.seq > start && row.seq <= end && row.source == Ok(ChangeSource::Write)
            })
            .map(|row| row.seq)
        })
    }

    fn schedule(&self) -> Result<Schedule> {
        self.read(|data| Schedule {
            last_attempt: data.last_attempt,
            attempts: data.attempts,
            failures: data.synced.failures,
            pending_since: data.own_write_after(data.pushed_through),
        })
    }

    fn sync_record(&self) -> Result<SyncRecord> {
        self.read(|data| data.synced.clone())
    }

    fn has_index_for(&self, schema: &Schema) -> Result<bool> {
        self.read(|data| data.index == Some(schema.index_signature()))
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
        if is_plain(query) {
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

    fn count_by(&self, _: &CountQuery, limit: Option<u64>) -> Result<Vec<(SortValue, u64)>> {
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
        assert!(
            format!("{query:?}") == format!("{:?}", EventQuery::new()),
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
            number: self.number,
            commits_to: Some(self.shared.clone()),
            ..Self::on(self.lock().data.clone())
        }))
    }

    fn snapshot(&self) -> Result<Box<dyn StorageView + '_>> {
        Ok(Box::new(Self::on(self.lock().data.clone())))
    }

    fn data_version(&self) -> Result<i64> {
        let shared = self.lock();
        Ok(shared.commits.iter().sum::<i64>() - shared.commits[self.number])
    }

    fn connection(&self) -> &rusqlite::Connection {
        panic!("a fake storage has no connection")
    }
}

impl StorageTransaction for FakeStorage {
    fn write_snapshot(&self, id: ItemId, _: &Kind, version: &[u8], snapshot: &[u8]) -> Result<()> {
        self.write(|data| {
            let stored = StoredDocument {
                snapshot: snapshot.to_vec(),
                updates: Vec::new(),
            };
            data.documents.insert(id, (version.to_vec(), stored));
        })
    }

    fn append_update(&self, id: ItemId, version: &[u8], update: &[u8]) -> Result<()> {
        self.write(|data| {
            let (kept, stored) = data.documents.get_mut(&id).expect("an item it holds");
            *kept = version.to_vec();
            stored.updates.push(update.to_vec());
        })
    }

    fn replace_document(&self, id: ItemId, version: &[u8], snapshot: &[u8]) -> Result<()> {
        assert!(self.holds(id)?, "an item it holds");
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

    fn write_set_aside(&self, id: ItemId, version: &[u8], snapshot: &[u8]) -> Result<()> {
        self.write(|data| {
            data.set_aside
                .insert(id, (version.to_vec(), snapshot.to_vec()));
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
            data.logged += 1;
            let row = LogRow {
                seq: data.logged,
                item: entry.item,
                kind: Kind::new(entry.kind),
                deleted: entry.deleted,
                source: entry.source.map_err(Clone::clone),
                clashes_changed: entry.clashes_changed,
            };
            data.log.push_back((row, entry.time));
            let oldest = data.logged - LOG_ROWS;
            while data.log.front().is_some_and(|(row, _)| row.seq <= oldest) {
                data.log.pop_front();
            }
        })
    }

    fn record_attempt(&self, now: i64) -> Result<()> {
        self.write(|data| {
            data.last_attempt = Some(now);
            data.attempts += 1;
        })
    }

    fn record_success(
        &self,
        now: i64,
        pushed_through: Option<i64>,
        last_commit: Option<&str>,
    ) -> Result<()> {
        self.write(|data| {
            data.synced.last_success = Some(now);
            data.synced.failures = 0;
            data.pushed_through = data.pushed_through.max(pushed_through.unwrap_or(0));
            if let Some(commit) = last_commit {
                data.synced.last_commit = Some(commit.to_owned());
            }
        })
    }

    fn record_failure(&self, now: i64, message: &str) -> Result<()> {
        self.write(|data| {
            data.synced.failures += 1;
            data.synced.failure = Some((now, message.to_owned()));
        })
    }

    fn reset_index(&self, _: &Schema) -> Result<()> {
        self.write(|data| {
            data.index = None;
            data.indexed.clear();
            data.clashes.clear();
            data.events.clear();
            data.parts.clear();
        })
    }

    fn finish_index(&self, schema: &Schema) -> Result<()> {
        self.write(|data| data.index = Some(schema.index_signature()))
    }

    fn write_index(&self, item: &Item, _: Option<&KindSchema>, _: &[u8]) -> Result<Vec<ItemId>> {
        self.write(|data| {
            let indexed = IndexedItem {
                item: item.clone(),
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
        self.write(|data| {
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
        self.write(|data| {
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
                // The totals stay: they are written apart
                let totals = &schema.aggregates;
                indexed
                    .derived
                    .retain(|field, _| totals.contains_key(field));
                for (field, value) in &derived.fields {
                    if schema.is_derived(field)
                        && !totals.contains_key(field)
                        && let Some(value) = column_value(value)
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
        parts: &BTreeMap<PartKey, PartValue>,
    ) -> Result<BTreeSet<PartKey>> {
        self.write(|data| {
            let mut changed: BTreeSet<PartKey> = parts.keys().cloned().collect();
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
    fn write_total(
        &self,
        target: ItemId,
        kind: &Kind,
        name: &str,
        combination: Combination,
    ) -> Result<()> {
        self.write(|data| {
            let key = (target, kind.clone(), name.to_owned());
            let parts: Vec<PartValue> = data
                .parts
                .iter()
                .filter(|((part, _), _)| *part == key)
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
            if let Some(indexed) = data.indexed.get_mut(&target) {
                indexed.derived.insert(name.to_owned(), total);
            }
        })
    }

    fn commit(self: Box<Self>) -> Result<()> {
        let origin = self.commits_to.as_ref().expect("a transaction");
        let mut origin = origin.lock().unwrap();
        origin.data = self.lock().data.clone();
        origin.commits[self.number] += 1;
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
            let other = one.another();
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
                .push_back(vec![(SortValue::Integer(1), 2)]);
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
            [(SortValue::Integer(1), 2)]
        );
        let every = EventQuery::new();
        assert_eq!(
            storage.event_counts_by_group(&every, 1).unwrap(),
            [("S1".to_owned(), 0, 3)]
        );
        assert_eq!(storage.event_counts(&every, 1).unwrap(), [(5, 4)]);
    }
}
