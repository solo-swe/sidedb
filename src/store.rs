//! The store: items read and written through their documents, every write checked against the schema and written in
//! one transaction with the index. Its rules are here and in the modules beside it, written against [`storage`]; the
//! SQL is in [`sqlite`] (ADR-013).

mod changes;
#[cfg(test)]
mod database_tests;
mod databases;
mod deletion;
mod derive;
mod documents;
#[cfg(test)]
mod fake_storage;
mod index_plan;
mod loro_document;
#[cfg(test)]
mod memory_transport_tests;
mod record;
mod revert;
mod settings;
mod sqlite;
mod storage;
mod sync;
#[cfg(test)]
mod tests;
mod versions;

pub(crate) use databases::summaries_in;
pub use databases::{DatabaseSummary, SyncSchedule};
#[cfg(test)]
pub(crate) use fake_storage::FakeDriver;
pub use revert::RevertReport;
pub(crate) use settings::DatabaseSettings;
pub(crate) use sqlite::{SqliteDriver, database_in};
pub(crate) use storage::{Storage, StorageDriver, StoragePlace};

use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU32;
use std::sync::Arc;

use loro::{LoroDoc, UpdateOptions, VersionVector};

use self::storage::{StorageTransaction, StorageView};
use crate::author::{CREATED, Stamp, UPDATED};
use crate::change::{ChangeTarget, FieldOp};
use crate::changes::ChangeSource;
use crate::clash;
use crate::clock::{Clock, SystemClock};
use crate::item::{
    self, COUNTER_PREFIX, FIELDS, ITEM, LINKS, LIST_PREFIX, Link, SCHEMA, TEXT_PREFIX, VERSION,
};
use crate::item_version::merge_back;
use crate::page::page_of;
use crate::query::{ClashQuery, CountQuery, Direction, Edge, HistoryQuery, Query, SearchQuery};
use crate::schema::{FieldSpec, Schema, held};
use crate::sync::PastState;
use crate::{
    Author, Change, Clash, ClashId, Error, FieldType, Item, ItemId, ItemVersion, Kind, KindSchema,
    Page, Position, Result, Scalar, SchemaChange, Value, ValueCount, VersionId,
};

/// A replica's items, kept where sidedb chooses ([`Store::open_in_repository`]).
///
/// Several processes may open the same store: a write is one transaction, and waits up to 5 seconds for another
/// process's. Each store writes as a fresh random Loro peer, drawn when it opens and never stored: two writers
/// sharing a peer would corrupt a document (design §3.4).
#[derive(Debug)]
pub struct Store {
    schema: Schema,
    peer: u64,
    replica: crate::ReplicaId,
    storage: Box<dyn Storage + Send>,
    /// Items [`Store::trim`] asked to trim at the next sync.
    trim_requests: BTreeSet<ItemId>,
    /// Why the store is read and never written, when it is.
    read_only: Option<ReadOnlyCause>,
    /// The time of its commits, and of its syncs' records.
    clock: Arc<dyn Clock>,
    /// The transport and policy it syncs through, once [`Store::sync_through`] attached them.
    remote: Option<changes::SyncTarget>,
    /// Its schema's versions the database lacked when it opened (ADR-004): added to the database's record with its
    /// first write or sync, after the sync's pull, so a replica that only reads writes nothing, and one that pulls them
    /// first has nothing to add.
    unpublished: Vec<(VersionId, crate::schema::VersionEntry)>,
    /// Who its writes are by (SDB-39): [`Store::with_author`], or the clone's git user for
    /// [`Store::open_in_repository`].
    author: Option<Author>,
    /// The database's record as last read (SDB-59).
    record: record::RecordCache,
    /// The record whose head the store last followed: the head is settled again only once the record changed.
    followed: Option<Arc<record::DatabaseRecord>>,
    /// Whether its syncs settle clashes by the schema's rules: a copy of the past doesn't, it's read as it was.
    settles_by_rules: bool,
}

/// Who writes a commit, and when: the store's peer, the time in seconds Loro keeps, and in milliseconds for the change
/// log and the stamp; and the author the store writes as, when it has one (SDB-39).
#[derive(Debug, Clone, Copy)]
struct Committer<'a> {
    peer: u64,
    seconds: i64,
    millis: i64,
    author: Option<&'a Author>,
}

impl<'a> Committer<'a> {
    /// `peer`, writing as `author`, at the time `clock` reads.
    fn now(peer: u64, author: Option<&'a Author>, clock: &dyn Clock) -> Self {
        let millis = clock.now_millis();
        Self {
            peer,
            seconds: millis / 1000,
            millis,
            author,
        }
    }

    /// What its commits record of who wrote them and when.
    fn stamp(&self) -> Stamp {
        Stamp {
            author: self.author.cloned(),
            at: self.millis,
        }
    }

    /// Readies `doc`'s next commit as this committer's: its time, and its message, the stamp's line then `message`.
    /// The caller set the peer before writing: setting it now would commit what is pending.
    fn prepare(&self, doc: &LoroDoc, message: Option<&str>) {
        doc.set_next_commit_message(&self.stamp().message(message));
        // Its time, for the history (to the second, as Loro keeps it), from the store's clock
        doc.set_record_timestamp(true);
        doc.set_next_commit_timestamp(self.seconds);
    }
}

#[derive(Debug)]
enum ReadOnlyCause {
    /// A later Loro version wrote the store (design §4.3).
    NewerLoro(String),
    /// The database keeps this many schema versions this sidedb can't read (ADR-004).
    UnreadableSchema(usize),
    /// [`Store::open_read_only`].
    Opened,
}

impl Store {
    fn record_name(&self, name: &str) -> Result<()> {
        if self.read_only.is_none() && self.storage.meta(databases::NAME)?.as_deref() != Some(name)
        {
            let tx = self.storage.begin()?;
            tx.set_meta(databases::NAME, name)?;
            tx.commit()?;
        }
        Ok(())
    }

    /// Brings the store in line with its database's record (design §3.6): a store at the database's head takes in a
    /// head another replica or process added; then it sets aside what a deletion in force names, and brings back what a
    /// restore gave back, logged as `source`'s. Most calls find nothing to do, without the write lock.
    fn reconcile(&mut self, source: ChangeSource) -> Result<()> {
        self.follow_head()?;
        // Also one the head it took in made read-only
        if self.read_only.is_some() {
            return Ok(());
        }
        let record = self.record.get(&*self.storage)?;
        if !deletion::due(&*self.storage, &record)? {
            return Ok(());
        }
        let committer = self.committer();
        let tx = self.storage.begin()?;
        deletion::drop_restored(&*tx, committer, source)?;
        let back = deletion::apply(&*tx, &self.schema, committer, source)?;
        deletion::bring_back(&*tx, &self.schema, &back, source, committer.millis)?;
        tx.commit()?;
        Ok(())
    }

    /// A store opened at the database's head ([`Schema::stored`]) reads, writes and indexes at the head the record holds
    /// now: one a sync pulled, or another process set, since it opened. Its index is rebuilt when what it keeps
    /// changed. A head this sidedb can't read makes the store read-only, as opening it would.
    fn follow_head(&mut self) -> Result<()> {
        if !self.schema.is_stored() || self.read_only.is_some() {
            return Ok(());
        }
        // Read without the write lock first: the head seldom moves, and the record it is in is decoded again only when
        // it changed
        let record = self.record.get(&*self.storage)?;
        if self
            .followed
            .as_ref()
            .is_some_and(|followed| Arc::ptr_eq(followed, &record))
        {
            return Ok(());
        }
        let settled = versions::settle_on(&record.chain, Schema::stored())?;
        if settled.unreadable > 0 {
            self.read_only = Some(ReadOnlyCause::UnreadableSchema(settled.unreadable));
            return Ok(());
        }
        if settled.schema.version() == self.schema.version() {
            self.followed = Some(record);
            return Ok(());
        }
        let schema = settled.schema;
        let tx = self.storage.begin()?;
        let indexed = documents::ensure_index(&*tx, &schema)?;
        let rebuilt = derive::ChangedItems {
            alone: indexed.into_iter().collect(),
            ..derive::ChangedItems::default()
        };
        derive::refresh(&*tx, &schema, &rebuilt)?;
        tx.commit()?;
        self.schema = schema;
        self.followed = Some(record);
        Ok(())
    }

    /// Records the name its application opens it by: how the `sidedb` command finds it (design §3.6).
    pub(crate) fn open_at(place: &StoragePlace, name: &str, schema: Schema) -> Result<Self> {
        let store = Self::on(place.storage()?, schema)?;
        store.record_name(name)?;
        Ok(store)
    }

    #[cfg(test)]
    pub(crate) fn on_fake_storage(schema: Schema) -> Result<Self> {
        Self::on(Box::new(fake_storage::FakeStorage::default()), schema)
    }

    /// A store on the data `storage` keeps, readied for `schema`.
    pub(crate) fn on(storage: Box<dyn Storage + Send>, schema: Schema) -> Result<Self> {
        // Loro draws a new document's peer at random: the store takes that one
        let peer = LoroDoc::new().peer_id();
        let clock: Arc<dyn Clock> = Arc::new(SystemClock);
        let tx = storage.begin()?;
        let replica = documents::replica(&*tx)?;
        let newer_loro = documents::newer_loro(&*tx)?;
        let settled = versions::settle(&*tx, schema)?;
        let read_only = match (newer_loro, settled.unreadable) {
            (Some(found), _) => Some(ReadOnlyCause::NewerLoro(found)),
            (None, 0) => None,
            (None, unreadable) => Some(ReadOnlyCause::UnreadableSchema(unreadable)),
        };
        let schema = settled.schema;
        let indexed = documents::ensure_index(&*tx, &schema)?;
        let rebuilt = derive::ChangedItems {
            alone: indexed.into_iter().collect(),
            ..derive::ChangedItems::default()
        };
        derive::refresh(&*tx, &schema, &rebuilt)?;
        tx.commit()?;
        let mut store = Self {
            schema,
            peer,
            replica,
            storage,
            trim_requests: BTreeSet::new(),
            read_only,
            clock,
            remote: None,
            unpublished: settled.missing,
            author: None,
            record: record::RecordCache::default(),
            followed: None,
            settles_by_rules: true,
        };
        if store.read_only.is_none() {
            store.reconcile(ChangeSource::Write)?;
        }
        Ok(store)
    }

    /// Adds the schema's versions the database still lacks to its record, in `tx`, logged as `source`'s. The caller
    /// clears `unpublished` once `tx` commits: the record then holds every one.
    fn publish_versions(&self, tx: &dyn StorageTransaction, source: ChangeSource) -> Result<()> {
        if self.unpublished.is_empty() {
            return Ok(());
        }
        let chain = versions::stored(tx)?;
        let missing: Vec<_> = self
            .unpublished
            .iter()
            .filter(|(id, _)| !chain.entries.contains_key(id))
            .cloned()
            .collect();
        versions::publish(tx, self.committer(), source, &missing)
    }

    /// The store, reading the time from `clock` instead of the system's.
    #[cfg(test)]
    pub(crate) fn with_clock(mut self, clock: Arc<dyn Clock>) -> Self {
        self.clock = clock;
        self
    }

    /// Reads the time from `clock` from now on.
    #[cfg(test)]
    pub(crate) fn set_clock(&mut self, clock: Arc<dyn Clock>) {
        self.clock = clock;
    }

    /// The time by its clock, in milliseconds since the Unix epoch.
    pub(crate) fn now_millis(&self) -> i64 {
        self.clock.now_millis()
    }

    fn committer(&self) -> Committer<'_> {
        Committer::now(self.peer, self.author.as_ref(), &*self.clock)
    }

    /// The store, writing as `author` (SDB-39): each change it writes records it, with its time, as who wrote it
    /// ([`Item::created_by`], [`Item::last_updated_by`], [`crate::ItemRevision::author`]). Without one, changes record their
    /// time alone.
    #[cfg(any(test, fuzzing))]
    #[must_use]
    pub fn with_author(mut self, author: Author) -> Self {
        self.author = Some(author);
        self
    }

    /// Who its writes are by, when it writes as someone.
    pub(crate) fn author(&self) -> Option<&Author> {
        self.author.as_ref()
    }

    /// Who wrote its writes from now on.
    pub(crate) fn set_author(&mut self, author: Author) {
        self.author = Some(author);
    }

    #[cfg(any(test, fuzzing))]
    fn read_only_on(storage: Box<dyn Storage + Send>) -> Result<Self> {
        // A store opened read-only never syncs: an ID drawn here is only ever reported
        let replica =
            documents::kept_replica(&*storage)?.unwrap_or_else(crate::ReplicaId::generate);
        let schema = versions::settle(&*storage, Schema::stored())?.schema;
        Ok(Self {
            schema,
            peer: LoroDoc::new().peer_id(),
            replica,
            storage,
            trim_requests: BTreeSet::new(),
            read_only: Some(ReadOnlyCause::Opened),
            clock: Arc::new(SystemClock),
            remote: None,
            unpublished: Vec::new(),
            author: None,
            record: record::RecordCache::default(),
            followed: None,
            settles_by_rules: true,
        })
    }

    /// The store, its syncs leaving every clash as they find it, whatever the schema's rules say.
    pub(crate) fn without_rules(mut self) -> Self {
        self.settles_by_rules = false;
        self
    }

    /// The store, refusing every write and sync from now on with [`Error::ReadOnly`].
    pub(crate) fn into_read_only(mut self) -> Self {
        self.read_only.get_or_insert(ReadOnlyCause::Opened);
        self
    }

    /// Whether it refuses writes, for whatever cause.
    pub(crate) fn is_read_only(&self) -> bool {
        self.read_only.is_some()
    }

    /// How many of the database's schema versions this sidedb can't read (ADR-004): any makes it refuse writes.
    ///
    /// # Errors
    /// [`Error::Storage`] when the database's record can't be read.
    pub(crate) fn unreadable_schema_versions(&self) -> Result<usize> {
        Ok(versions::stored(&*self.storage)?.unreadable)
    }

    /// Every item it holds, each with its document, in ID order, as the database's past state at `commit`: what
    /// [`Store::revert_to`] sets another store back to.
    pub(crate) fn past_state(
        &self,
        commit: &str,
        refused: Vec<crate::RefusedItem>,
    ) -> Result<PastState> {
        // The items it lists, each with its document; the database's record is kept apart, never listed (design §3.6)
        let items = self
            .storage
            .versions()?
            .into_iter()
            .filter_map(|(id, _)| {
                documents::load(&*self.storage, id)
                    .transpose()
                    .map(|doc| (id, doc))
            })
            .map(|(id, doc)| {
                let doc = doc?;
                let item = self.schema.read(id, &doc)?;
                Ok((id, doc, item))
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(PastState::from_documents(commit, items, refused))
    }

    /// Refuses a write to a store opened read-only, or one a later Loro wrote: its documents may be in an encoding
    /// this one can't write back.
    pub(crate) fn writable(&self) -> Result<()> {
        match &self.read_only {
            Some(ReadOnlyCause::NewerLoro(found)) => Err(Error::NewerDocumentFormat {
                found: found.clone(),
                supported: crate::encoding::LORO_VERSION.to_owned(),
            }),
            Some(ReadOnlyCause::UnreadableSchema(unreadable)) => {
                Err(Error::UnreadableSchema(*unreadable))
            }
            Some(ReadOnlyCause::Opened) => Err(Error::ReadOnly),
            None => Ok(()),
        }
    }

    /// The schema version the store reads and writes at (ADR-004); `None` for a [`Schema::stored`] database that has
    /// no schema yet.
    #[must_use]
    pub fn schema_version(&self) -> Option<&VersionId> {
        self.schema.version()
    }

    /// Adds a version to the database's schema (ADR-004): a write to its record like any other, which its next sync
    /// carries to every replica. Stores open at it from then on with [`Schema::stored`], and this one does when it
    /// was opened so; one opened at an application's schema stays at its own. A version the database keeps already
    /// adds nothing.
    ///
    /// # Errors
    /// - [`Error::LensRefused`] for a lens that doesn't apply to its parent, or holds an expression that is refused;
    /// - [`Error::ExpressionRefused`] for a first schema's expression that is refused (ADR-005): where a person sets
    ///   one is where it's checked;
    /// - [`Error::SchemaMismatch`] when it doesn't lead to the kinds the change gives;
    /// - [`Error::UnknownSchemaVersion`], [`Error::SeveralSchemaHeads`] or [`Error::SchemaChangeRefused`] for a parent
    ///   that isn't there, or that a change without one can't choose;
    /// - [`Error::ReadOnly`], [`Error::NewerDocumentFormat`] or [`Error::UnreadableSchema`] for a store this one may not write.
    pub fn set_schema(&mut self, change: &SchemaChange) -> Result<VersionId> {
        self.writable()?;
        let tx = self.storage.begin()?;
        // Its own versions first: the change may start from one of them
        self.publish_versions(&*tx, ChangeSource::Write)?;
        let id = versions::set(&*tx, self.committer(), change)?;
        tx.commit()?;
        self.unpublished.clear();
        // A store at the database's head reads and writes at the one it just set
        self.follow_head()?;
        Ok(id)
    }

    /// This replica's ID, kept in its file: transports record replicas by it (design §4.2).
    #[must_use]
    pub fn replica(&self) -> crate::ReplicaId {
        self.replica
    }

    /// Asks the next sync to trim the item's history whatever its size: as far as every replica the transport has
    /// recorded holds, never further (design §4.2). Its state, and every change after the trim, are kept.
    pub fn trim(&mut self, id: ItemId) {
        self.trim_requests.insert(id);
    }

    /// The item `id`, or `None` when this replica has no such item.
    ///
    /// # Errors
    /// - [`Error::MalformedDocument`] when its document doesn't hold an item;
    /// - [`Error::Storage`] when the store can't be read.
    pub fn get(&self, id: ItemId) -> Result<Option<Item>> {
        documents::load(&*self.storage, id)?
            .map(|doc| self.schema.read(id, &doc))
            .transpose()
    }

    /// What `query` asks for of the item's history: its revisions, as far back as its document keeps them, each with
    /// who wrote it and the fields it changed ([`crate::ItemRevision::changed`]), named at the store's schema version.
    /// `None` when this replica has no such item. What `sidedb item history` prints.
    ///
    /// # Errors
    /// [`Error::InvalidArgument`] for a limit of 0, or a position from another item's history or the other order;
    /// [`Error::MalformedDocument`] when its document doesn't hold an item; [`Error::Storage`] when
    /// the store can't be read.
    pub fn history(&self, id: ItemId, query: &HistoryQuery) -> Result<Option<crate::History>> {
        let Some(doc) = documents::load(&*self.storage, id)? else {
            return Ok(None);
        };
        let kind = Item::read(id, &doc)?.kind().clone();
        let mut history = crate::History::of(&doc, id, query)?;
        for revision in &mut history.revisions.entries {
            revision.changed = crate::history::changed_in(&doc, revision.id, |key| {
                self.schema.field_of_key(&kind, key)
            });
        }
        Ok(Some(history))
    }

    /// Writes `change` as one revision of its item, creating the item for [`Change::create`], and returns its ID.
    ///
    /// Nothing is written when any of its operations is refused.
    ///
    /// # Errors
    /// - [`Error::UnknownKind`] for a kind the schema doesn't have, also an existing item's;
    /// - [`Error::ItemNotFound`] for an update to an item this replica doesn't have;
    /// - [`Error::UnknownField`] or [`Error::FieldTypeMismatch`] for a field the kind doesn't have, or written as
    ///   another type;
    /// - [`Error::TextOutOfRange`] for a text edit past the text's end;
    /// - [`Error::UnknownRelation`] or [`Error::LinkTargetKind`] for a link the kind doesn't allow; a target this
    ///   replica doesn't have yet is allowed, since a sync may bring it;
    /// - [`Error::UnknownLink`] for removing a link the item doesn't have;
    /// - [`Error::NewerDocumentFormat`] or [`Error::UnreadableSchema`] for a store a later Loro wrote, or whose schema has
    ///   versions this sidedb can't read: it's read, never written.
    pub fn put(&mut self, change: Change) -> Result<ItemId> {
        let mut ids = self.put_all([change])?;
        Ok(ids.remove(0))
    }

    /// Writes every change in one transaction: all of them or, when any is refused, none.
    ///
    /// # Errors
    /// As [`Store::put`], for the first change refused.
    pub fn put_all(&mut self, changes: impl IntoIterator<Item = Change>) -> Result<Vec<ItemId>> {
        let states = self.write_all(changes)?;
        Ok(states.into_iter().map(|state| state.id).collect())
    }

    /// Writes `change` to the item `id` as it was at `read_at` (ADR-016), merged with what was written since, and
    /// returns the version it wrote.
    ///
    /// # Errors
    /// [`Error::Conflict`] when it disagrees with what was written since; [`Error::UnknownVersion`] for a version the
    /// item doesn't hold; as [`Store::put`] otherwise. Nothing is written then.
    pub(crate) fn update(
        &mut self,
        id: ItemId,
        read_at: &ItemVersion,
        change: &Change,
    ) -> Result<ItemVersion> {
        let mut states = self.write_all([change.targeting(ChangeTarget::Update {
            id,
            read_at: Some(read_at.clone()),
        })])?;
        Ok(states.remove(0).version)
    }

    fn write_all(&mut self, changes: impl IntoIterator<Item = Change>) -> Result<Vec<ItemState>> {
        self.writable()?;
        // Immediate: the items are read and written under the write lock, so another process's write to one can't
        // land in between and be folded away
        let tx = self.storage.begin()?;
        self.publish_versions(&*tx, ChangeSource::Write)?;
        let states = put_in_all(
            &*tx,
            &self.schema,
            (self.committer(), ChangeSource::Write),
            changes,
        )?;
        tx.commit()?;
        self.unpublished.clear();
        Ok(states)
    }

    /// Sets items back to what they were in `past` (design §4.5): each item in `ids`, or every item when `None`, gets
    /// one revision, `revert to <revision>`, that makes it what it was, merging with other replicas' changes like any edit.
    /// An item created since `past` gets the tombstone; one this store lacks is imported as it was. A past item is
    /// compared at the store's schema version, whatever version wrote it (ADR-004). All of it is one transaction.
    ///
    /// # Errors
    /// - [`Error::ReadOnly`], [`Error::NewerDocumentFormat`] or [`Error::UnreadableSchema`] for a store this one may not write;
    /// - [`Error::Storage`] when the store can't be read or written.
    pub(crate) fn revert_to(
        &mut self,
        past: &PastState,
        ids: Option<&[ItemId]>,
    ) -> Result<RevertReport> {
        self.writable()?;
        let tx = self.storage.begin()?;
        self.publish_versions(&*tx, ChangeSource::Write)?;
        let targets = revert::targets(&*tx, past, ids)?;
        let message = format!("revert to {}", past.commit());
        let report = revert::revert(&*tx, &self.schema, self.committer(), targets, &message)?;
        tx.commit()?;
        self.unpublished.clear();
        Ok(report)
    }

    /// Sets the item back to what it was at `revision`, one of its [history](Store::history)'s, as
    /// [`Store::revert_to`] does for a past state: one revision, `revert to <peer>:<counter>`. It undoes every later
    /// revision, a concurrent one another replica made included. It needs no transport.
    ///
    /// # Errors
    /// - [`Error::ItemNotFound`] for an item this replica doesn't have;
    /// - [`Error::UnknownRevision`] for a revision its document doesn't hold, never there or dropped by a trim;
    /// - as [`Store::revert_to`] otherwise.
    pub fn revert_item(
        &mut self,
        id: ItemId,
        revision: crate::ItemRevisionId,
    ) -> Result<RevertReport> {
        self.writable()?;
        let tx = self.storage.begin()?;
        let doc = documents::load(&*tx, id)?.ok_or(Error::ItemNotFound(id))?;
        let past = revert::past_of(doc, id, revision)?;
        self.publish_versions(&*tx, ChangeSource::Write)?;
        let message = format!("revert to {revision}");
        let report = revert::revert(
            &*tx,
            &self.schema,
            self.committer(),
            vec![(id, Some(&past))],
            &message,
        )?;
        tx.commit()?;
        self.unpublished.clear();
        Ok(report)
    }

    /// The item's derived fields (design §2.5): those its kind declares with [`KindSchema::derived`], as their
    /// expressions last gave them; a field an expression gave no value for is left out. Empty for an item this replica
    /// doesn't have.
    ///
    /// # Errors
    /// [`Error::Storage`] when the store can't be read.
    pub fn derived(&self, id: ItemId) -> Result<BTreeMap<String, crate::Scalar>> {
        if !self.schema.derives() {
            return Ok(BTreeMap::new());
        }
        // In one transaction: another process may rebuild the index, its columns with it, between two statements
        let now = self.storage.snapshot()?;
        let Some(kind) = now.kind_of(id)? else {
            return Ok(BTreeMap::new());
        };
        match self.schema.get(&kind) {
            Some(schema) => now.derived_fields(id, &kind, schema),
            None => Ok(BTreeMap::new()),
        }
    }

    /// [`Store::list_events`]'s entries.
    #[cfg(test)]
    pub(crate) fn events(&self, query: &crate::EventQuery) -> Result<Vec<(ItemId, crate::Event)>> {
        Ok(self.list_events(query)?.entries)
    }

    /// The events the query matches, by time, then item, then the order the kind's rules give them in, or all of that
    /// reversed: up to its limit, and where the next ones start (ADR-009).
    ///
    /// # Errors
    /// [`Error::InvalidArgument`] for a limit of 0, or a position made in another order or kind of list;
    /// [`Error::Storage`] when the store can't be read.
    pub(crate) fn list_events(
        &self,
        query: &crate::EventQuery,
    ) -> Result<Page<(ItemId, crate::Event)>> {
        let now = self.storage.snapshot()?;
        let (rows, more) = page_of(query.limit, |limit| now.events(query, limit))?;
        let next = rows
            .last()
            .filter(|_| more)
            .map(|row| now.event_place(row))
            .transpose()?
            .map(|place| Position::of_event(query.newest_first, place));
        Ok(Page {
            entries: rows.into_iter().map(|row| (row.item, row.event)).collect(),
            next,
        })
    }

    /// How many events the query matches in each bucket of `width` (atm: a day, for a burndown): each bucket starts
    /// at a multiple of `width`, and only those with events are given, by time.
    ///
    /// # Errors
    /// [`Error::Storage`] when the store can't be read.
    pub fn event_counts(
        &self,
        query: &crate::EventQuery,
        width: std::num::NonZeroU64,
    ) -> Result<Vec<(i64, u64)>> {
        let width = i64::try_from(width.get()).unwrap_or(i64::MAX);
        self.storage.event_counts(query, width)
    }

    /// [`Store::event_counts`] for every group at once (atm: each sprint's burndown): `(group, bucket, count)`, by
    /// group, then time. Events without a group aren't counted.
    ///
    /// # Errors
    /// [`Error::Storage`] when the store can't be read.
    pub fn event_counts_by_group(
        &self,
        query: &crate::EventQuery,
        width: std::num::NonZeroU64,
    ) -> Result<Vec<(String, i64, u64)>> {
        let width = i64::try_from(width.get()).unwrap_or(i64::MAX);
        self.storage.event_counts_by_group(query, width)
    }

    /// [`Store::list`]'s entries.
    #[cfg(test)]
    pub(crate) fn query(&self, query: &Query) -> Result<Vec<ItemId>> {
        Ok(self.list(query)?.entries)
    }

    /// The items the query matches, in its order, up to its limit, and where the next ones start (ADR-009). That comes
    /// from the index's rows, which look one item past the limit: an item changed since can't move it.
    ///
    /// # Errors
    /// [`Error::InvalidArgument`] for a limit of 0, or a position made in another order or kind of list;
    /// [`Error::Storage`] when the store can't be read.
    pub fn list(&self, query: &Query) -> Result<Page<ItemId>> {
        let now = self.storage.snapshot()?;
        let (items, more) = page_of(query.limit, |limit| now.list(query, limit))?;
        let next = items
            .last()
            .filter(|_| more)
            .map(|(id, place)| Position::of_item(&query.order, place, *id));
        Ok(Page {
            entries: items.into_iter().map(|(id, _)| id).collect(),
            next,
        })
    }

    /// The unsettled clashes the query matches, by item, then field, up to its limit, and where the next ones start.
    ///
    /// # Errors
    /// [`Error::InvalidArgument`] for a limit of 0, or a position made in another kind of list; [`Error::Storage`] when
    /// the store can't be read.
    pub fn clashes(&self, query: &ClashQuery) -> Result<Page<Clash>> {
        let after = query.after.as_ref().map(Position::in_clashes).transpose()?;
        let now = self.storage.snapshot()?;
        let (entries, more) = page_of(query.limit, |limit| now.clashes(query, after, limit))?;
        let next = entries
            .last()
            .filter(|_| more)
            .map(|clash| Position::of_clash(clash.item, &clash.field));
        Ok(Page { entries, next })
    }

    /// Settles the clash with `value`, `None` to unset the field (ADR-010).
    ///
    /// # Errors
    /// [`Error::ClashChanged`] when the store lists no such clash (anymore); [`Error::ItemNotFound`] when it lacks the
    /// item; as [`Store::put`] otherwise. Nothing is written then.
    pub(crate) fn settle(&mut self, clash: &ClashId, value: Option<Scalar>) -> Result<()> {
        self.writable()?;
        // Looked for and written under the write lock: another process can't change it in between
        let tx = self.storage.begin()?;
        if !tx.holds(clash.item)? {
            return Err(Error::ItemNotFound(clash.item));
        }
        let listed = documents::clashes_of(&*tx, clash.item)?;
        if !listed.iter().any(|known| known.id == *clash) {
            return Err(Error::ClashChanged(clash.clone()));
        }
        self.publish_versions(&*tx, ChangeSource::Write)?;
        let settlement = Change::update(clash.item).settle(clash.field.as_str(), value);
        put_in_all(
            &*tx,
            &self.schema,
            (self.committer(), ChangeSource::Write),
            [settlement],
        )?;
        tx.commit()?;
        self.unpublished.clear();
        Ok(())
    }

    /// How many items the query matches: [`Store::list`]'s, counted by the index.
    pub(crate) fn count(&self, query: &Query) -> Result<usize> {
        self.storage.snapshot()?.count(query)
    }

    /// How many of the query's items have each value of its field, up to its limit, and where the next ones start.
    pub(crate) fn count_by(&self, query: &CountQuery) -> Result<Page<ValueCount>> {
        let now = self.storage.snapshot()?;
        let (counts, more) = page_of(query.limit, |limit| now.count_by(query, limit))?;
        let next = counts
            .last()
            .filter(|_| more)
            .map(|(value, _)| Position::of_value(&query.field, value.clone()));
        let entries = counts
            .into_iter()
            .map(|(value, count)| ValueCount {
                value: value.into_scalar(),
                count,
            })
            .collect();
        Ok(Page { entries, next })
    }

    /// The item's links of relation `rel` (any relation for `None`): those it holds, or those pointing to it.
    ///
    /// # Errors
    /// [`Error::Storage`] when the store can't be read.
    pub fn links_of(
        &self,
        id: ItemId,
        rel: Option<&str>,
        direction: Direction,
    ) -> Result<Vec<Edge>> {
        self.storage.links_of(id, rel, direction)
    }

    /// The items the search matches, best first, up to its limit, and where the next ones start (ADR-009).
    ///
    /// # Errors
    /// [`Error::InvalidArgument`] for a text FTS5 can't parse, a limit of 0, or a position of another search or kind of
    /// list; [`Error::Storage`] when the store can't be read.
    pub(crate) fn matches(&self, query: &SearchQuery) -> Result<Page<ItemId>> {
        let read = match &query.after {
            Some(position) => position.in_search(query)?.get(),
            None => 0,
        };
        let (entries, more) = page_of(Some(query.limit), |limit| {
            self.storage.search(query, read, limit)
        })?;
        // With more to come, as many were given as the limit
        let next = NonZeroU32::new(read.saturating_add(query.limit))
            .filter(|_| more)
            .map(|read| Position::of_match(query, read));
        Ok(Page { entries, next })
    }

    /// The item's whole document, as a sync would send it.
    #[cfg(test)]
    pub(crate) fn snapshot(&self, id: ItemId) -> Vec<u8> {
        documents::load(&*self.storage, id)
            .unwrap()
            .unwrap()
            .export(loro::ExportMode::snapshot())
            .unwrap()
    }

    /// Merges a document another replica sent into this one's copy of the item, or takes it as a new item.
    #[cfg(test)]
    pub(crate) fn merge(
        &mut self,
        id: ItemId,
        bytes: &[u8],
    ) -> Result<std::result::Result<Vec<Clash>, crate::Refusal>> {
        let tx = self.storage.begin()?;
        let by_rules = self.settles_by_rules;
        let merged =
            sync::merge_document(&*tx, &self.schema, id, bytes, self.committer(), by_rules)?;
        if merged.is_ok() {
            tx.commit()?;
        }
        Ok(merged)
    }
}

/// Writes every change, then derives again what they changed, in the caller's transaction.
fn put_in_all(
    tx: &dyn StorageTransaction,
    schema: &Schema,
    by: (Committer, ChangeSource),
    changes: impl IntoIterator<Item = Change>,
) -> Result<Vec<ItemState>> {
    let mut touched = derive::ChangedItems::default();
    let mut states = Vec::new();
    for change in changes {
        states.push(put_in(tx, schema, by, change, &mut touched)?);
    }
    derive::refresh(tx, schema, &touched)?;
    Ok(states)
}

/// Writes one change; adds to `changed` the item, and the items it linked to before.
fn put_in(
    tx: &dyn StorageTransaction,
    schema: &Schema,
    (committer, source): (Committer, ChangeSource),
    change: Change,
    changed: &mut derive::ChangedItems,
) -> Result<ItemState> {
    let WritableDocument {
        id,
        doc,
        kind,
        made_from,
        latest,
        late_peer,
    } = WritableDocument::open(tx, schema, &change.target)?;
    let kind_schema = schema
        .get(&kind)
        .ok_or_else(|| Error::UnknownKind(kind.clone()))?;
    check(tx, id, &kind, kind_schema, &doc, &change.ops)?;
    let creates = latest.is_none();

    if late_peer.is_none() {
        doc.set_peer_id(committer.peer)?;
    }
    if creates {
        let meta = doc.get_map(ITEM);
        meta.insert("id", id.to_string())?;
        meta.insert("kind", schema.physical_kind(&kind).as_str())?;
    }
    write_operations(&doc, id, kind_schema, made_from.as_ref(), change.ops)?;
    if let Some(version) = schema.version() {
        doc.get_map(SCHEMA).insert(VERSION, version.as_str())?;
    }
    // Who wrote it and when: the item's latest change, and its first when it creates it
    let stamp = committer.stamp().value();
    let meta = doc.get_map(ITEM);
    if creates {
        meta.insert(CREATED, stamp.clone())?;
    }
    meta.insert(UPDATED, stamp)?;
    committer.prepare(&doc, change.message.as_deref());
    doc.commit();
    // Before a late write is merged: what its writer knows, and the merge's other changes aren't among it
    let version = ItemVersion::of(&doc);
    let merge = late_peer
        .map(|peer| LateMerge::of(schema, kind_schema, id, &doc, peer))
        .transpose()?;
    let item = schema.read(id, &doc)?;
    let (loaded, before) = latest.map(|known| (known.version, known.item)).unzip();
    let former_targets = documents::write(
        tx,
        &documents::ItemRow {
            item: &item,
            doc: &doc,
            loaded: loaded.as_ref(),
            schema: Some(kind_schema),
            source,
            time: committer.millis,
            clashes: merge.as_ref().map(|merge| &*merge.unsettled),
        },
    )?;
    changed.wrote(id, before);
    changed.alone.extend(former_targets);
    for resolution in merge.into_iter().flat_map(|merge| merge.resolutions) {
        let by_rule = (committer, ChangeSource::Resolve);
        put_in(tx, schema, by_rule, resolution, changed)?;
    }
    Ok(ItemState { id, version })
}

/// Writes the operations to `doc`, under the keys `kind` gives their fields; `made_from` is the item they were made
/// from.
fn write_operations(
    doc: &LoroDoc,
    id: ItemId,
    kind: &KindSchema,
    made_from: Option<&Item>,
    ops: Vec<FieldOp>,
) -> Result<()> {
    // A converted field the change writes is first set, under the key this version writes, to its latest value: an
    // older replica may have written only an older key since (ADR-004)
    let mut converted: Vec<&FieldSpec> = Vec::new();
    for (field, _) in ops.iter().filter_map(FieldOp::field) {
        if let Some(spec) = kind.spec(field)
            && !spec.lineage.is_empty()
            && !converted.contains(&spec)
        {
            converted.push(spec);
        }
    }
    if let Some(raw) = made_from {
        for spec in &converted {
            let latest = spec.read(raw.raw_fields());
            let held = held(raw.raw_fields(), &spec.key, spec.ty);
            if latest != held {
                write_key(doc, &spec.key, spec.ty, held.as_ref(), latest.as_ref())?;
            }
        }
    }
    // The keys of the fields it settles a clash of
    let mut settled = BTreeSet::new();
    for op in ops {
        if let FieldOp::Settle(field, _) = &op
            && let Some(spec) = kind.spec(field)
        {
            settled.insert(spec.key.clone());
        }
        let op = match op.field().and_then(|(field, _)| kind.spec(field)) {
            Some(spec) => op.on_key(&spec.key.clone()),
            None => op,
        };
        apply(doc, op)?;
    }
    // ...then its older keys get its new value, mapped back, so replicas on older versions read it
    if !converted.is_empty() {
        let raw = Item::read(id, doc)?;
        for spec in converted {
            let value = held(raw.raw_fields(), &spec.key, spec.ty);
            for (step, older) in spec.older_values(value) {
                let held = held(raw.raw_fields(), &step.key, step.ty);
                if step.ty == FieldType::Scalar && settled.contains(&spec.key) {
                    // The older key clashes too, for replicas that read it: written whatever it holds
                    write_key(doc, &step.key, step.ty, held.as_ref(), None)?;
                    if older.is_some() {
                        write_key(doc, &step.key, step.ty, None, older.as_ref())?;
                    }
                } else if held != older {
                    write_key(doc, &step.key, step.ty, held.as_ref(), older.as_ref())?;
                }
            }
        }
    }
    Ok(())
}

/// An item as a write left it.
struct ItemState {
    id: ItemId,
    version: ItemVersion,
}

/// An item's latest state, before a write.
struct LatestState {
    version: VersionVector,
    item: Item,
}

/// The document a change is written to.
struct WritableDocument {
    id: ItemId,
    doc: LoroDoc,
    kind: Kind,
    /// The item the change was made from, its fields by physical key; `None` for a new one.
    made_from: Option<Item>,
    /// `None` for a new item.
    latest: Option<LatestState>,
    /// The peer that writes a change made from an earlier version than the latest, `doc` taken back to it (ADR-016).
    late_peer: Option<u64>,
}

impl WritableDocument {
    fn open(tx: &dyn StorageTransaction, schema: &Schema, target: &ChangeTarget) -> Result<Self> {
        let (id, read_at) = match target {
            ChangeTarget::Create(kind) => {
                return Ok(Self {
                    id: ItemId::generate(),
                    doc: LoroDoc::new(),
                    kind: kind.clone(),
                    made_from: None,
                    latest: None,
                    late_peer: None,
                });
            }
            ChangeTarget::Update { id, read_at } => (*id, read_at),
        };
        let doc = documents::load(tx, id)?.ok_or(Error::ItemNotFound(id))?;
        let mut made_from = Item::read(id, &doc)?;
        let latest = LatestState {
            version: doc.oplog_vv(),
            item: schema.translate(made_from.clone()),
        };
        let late_peer = match read_at {
            Some(version) => version.check_out(id, &doc)?,
            None => None,
        };
        if late_peer.is_some() {
            made_from = Item::read(id, &doc)?;
        }
        Ok(Self {
            id,
            doc,
            kind: latest.item.kind().clone(),
            made_from: Some(made_from),
            latest: Some(latest),
            late_peer,
        })
    }
}

/// What merging a late write leaves to settle (ADR-016).
struct LateMerge {
    resolutions: Vec<Change>,
    unsettled: Vec<Clash>,
}

impl LateMerge {
    /// Merges what `peer` wrote to `doc`, the item `id`'s, with what was written since the version it wrote from.
    ///
    /// # Errors
    /// [`Error::Conflict`] with the clashes the write is a side of, but those a rule settles.
    fn of(
        schema: &Schema,
        kind: &KindSchema,
        id: ItemId,
        doc: &LoroDoc,
        peer: u64,
    ) -> Result<Self> {
        merge_back(doc)?;
        let item = schema.read(id, doc)?;
        let found = clash::find(doc, &item, Some(kind))?;
        let (resolutions, unsettled) = sync::settle(schema, &item, found);
        let (clashes, unsettled): (Vec<_>, Vec<_>) = unsettled
            .into_iter()
            .partition(|clash| clash.sides.iter().any(|side| side.revision.peer == peer));
        if clashes.is_empty() {
            Ok(Self {
                resolutions,
                unsettled,
            })
        } else {
            Err(Error::Conflict { item: id, clashes })
        }
    }
}

fn check(
    view: &dyn StorageView,
    id: ItemId,
    kind: &Kind,
    schema: &KindSchema,
    doc: &LoroDoc,
    ops: &[FieldOp],
) -> Result<()> {
    let mut text_lens: BTreeMap<&str, usize> = BTreeMap::new();
    let mut links_added = Vec::new();
    for op in ops {
        if let Some((field, written)) = op.field() {
            let actual = schema
                .field_type(field)
                .ok_or_else(|| Error::UnknownField {
                    kind: kind.clone(),
                    field: field.to_owned(),
                })?;
            if actual != written {
                return Err(Error::FieldTypeMismatch {
                    field: field.to_owned(),
                    actual,
                    written,
                });
            }
        }
        match op {
            FieldOp::SetText(field, text) => {
                text_lens.insert(field, text.chars().count());
            }
            FieldOp::InsertText(field, position, text) => {
                let len = text_lens
                    .entry(field)
                    .or_insert_with(|| text_len(doc, schema, field));
                if *position > *len {
                    return Err(out_of_range(field, *position, *len));
                }
                *len += text.chars().count();
            }
            FieldOp::DeleteText(field, position, count) => {
                let len = text_lens
                    .entry(field)
                    .or_insert_with(|| text_len(doc, schema, field));
                let end = position.saturating_add(*count);
                if end > *len {
                    return Err(out_of_range(field, end, *len));
                }
                *len -= count;
            }
            FieldOp::Link {
                id: link,
                rel,
                target,
                ..
            } => {
                let targets = schema
                    .link_targets(rel)
                    .ok_or_else(|| Error::UnknownRelation {
                        kind: kind.clone(),
                        rel: rel.clone(),
                    })?;
                if !targets.is_empty()
                    && let Some(target_kind) = view.kind_of(*target)?
                    && !targets.contains(&target_kind)
                {
                    return Err(Error::LinkTargetKind {
                        rel: rel.clone(),
                        target: *target,
                        target_kind,
                    });
                }
                links_added.push(*link);
            }
            FieldOp::Unlink(link) => {
                let present = doc.get_map(LINKS).get(&link.to_string()).is_some()
                    || links_added.contains(link);
                if !present {
                    return Err(Error::UnknownLink {
                        item: id,
                        link: *link,
                    });
                }
            }
            FieldOp::Set(..)
            | FieldOp::Unset(_)
            | FieldOp::Settle(..)
            | FieldOp::Push(..)
            | FieldOp::ListInsert(..)
            | FieldOp::ListDelete(..)
            | FieldOp::Increment(..)
            | FieldOp::Delete
            | FieldOp::Restore => {}
        }
    }
    Ok(())
}

fn apply(doc: &LoroDoc, op: FieldOp) -> Result<()> {
    match op {
        FieldOp::Set(field, value) => doc.get_map(FIELDS).insert(&field, value.into_loro())?,
        FieldOp::Unset(field) => doc.get_map(FIELDS).delete(&field)?,
        FieldOp::Settle(field, value) => {
            let fields = doc.get_map(FIELDS);
            // Unset first: Loro writes nothing when a map is given the value it has
            fields.delete(&field)?;
            if let Some(value) = value {
                fields.insert(&field, value.into_loro())?;
            }
        }
        FieldOp::SetText(field, text) => doc
            .get_text(text_container(&field))
            .update(&text, UpdateOptions::default())
            .expect("an update without a timeout can't time out"),
        FieldOp::InsertText(field, position, text) => doc
            .get_text(text_container(&field))
            .insert(position, &text)?,
        FieldOp::DeleteText(field, position, len) => {
            doc.get_text(text_container(&field)).delete(position, len)?;
        }
        FieldOp::Push(field, value) => doc
            .get_list(format!("{LIST_PREFIX}{field}"))
            .push(value.into_loro())?,
        FieldOp::ListInsert(field, index, value) => doc
            .get_list(format!("{LIST_PREFIX}{field}"))
            .insert(index, value.into_loro())?,
        FieldOp::ListDelete(field, index) => doc
            .get_list(format!("{LIST_PREFIX}{field}"))
            .delete(index, 1)?,
        FieldOp::Increment(field, by) => doc
            .get_counter(format!("{COUNTER_PREFIX}{field}"))
            .increment(by)?,
        FieldOp::Link {
            id,
            rel,
            target,
            attrs,
        } => doc.get_map(LINKS).insert(
            &id.to_string(),
            item::link_value(&Link { rel, target, attrs }),
        )?,
        FieldOp::Unlink(id) => doc.get_map(LINKS).delete(&id.to_string())?,
        FieldOp::Delete => doc.get_map(ITEM).insert("deleted", true)?,
        FieldOp::Restore => doc.get_map(ITEM).insert("deleted", false)?,
    }
    Ok(())
}

fn text_container(key: &str) -> String {
    format!("{TEXT_PREFIX}{key}")
}

/// How long the text field `field` (a name the kind checked) is in `doc`, under its physical key.
fn text_len(doc: &LoroDoc, schema: &KindSchema, field: &str) -> usize {
    let key = schema.spec(field).map_or(field, |spec| spec.key.as_str());
    doc.get_text(text_container(key)).len_unicode()
}

/// Sets what the document holds under a scalar or a list key from `held` to `value`: a list is rewritten whole. Only
/// a converted field's keys are written so, and a text or a counter is never converted.
fn write_key(
    doc: &LoroDoc,
    key: &str,
    ty: FieldType,
    held: Option<&Value>,
    value: Option<&Value>,
) -> Result<()> {
    match (ty, value) {
        (FieldType::Scalar, Some(Value::Scalar(scalar))) => {
            doc.get_map(FIELDS)
                .insert(key, scalar.clone().into_loro())?;
        }
        (FieldType::Scalar, _) => doc.get_map(FIELDS).delete(key)?,
        (FieldType::List, value) => {
            let list = doc.get_list(format!("{LIST_PREFIX}{key}"));
            if let Some(Value::List(entries)) = held {
                list.delete(0, entries.len())?;
            }
            if let Some(Value::List(entries)) = value {
                for entry in entries {
                    list.push(entry.clone().into_loro())?;
                }
            }
        }
        (FieldType::Text | FieldType::Counter, _) => {}
    }
    Ok(())
}

fn out_of_range(field: &str, position: usize, len: usize) -> Error {
    Error::TextOutOfRange {
        field: field.to_owned(),
        position,
        len,
    }
}

/// The document of an item `id` as `change` creates it, written as a store writes it but unchecked, with no store: for
/// tests of what reads an item.
#[cfg(test)]
pub(crate) fn document_of(id: ItemId, change: Change) -> LoroDoc {
    let ChangeTarget::Create(kind) = change.target else {
        panic!("a change that creates its item");
    };
    let doc = LoroDoc::new();
    let meta = doc.get_map(ITEM);
    meta.insert("id", id.to_string()).unwrap();
    meta.insert("kind", kind.as_str()).unwrap();
    for op in change.ops {
        apply(&doc, op).unwrap();
    }
    doc.commit();
    doc
}
