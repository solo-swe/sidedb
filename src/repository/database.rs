//! [`Database`], and the handles on its items, clashes, schema and events: what applications name. They run on the
//! [`StorageEngine`], which they never show (ADR-014).

use super::feed::ChangeFeed;
use super::storage_engine::StorageEngine;
use super::{
    ChangesQuery, DatabaseInfo, DatabaseStatus, EventCount, SyncOptions, Update, ValueCount,
};
use crate::change::ChangeTarget;
use crate::{
    Author, Change, Clash, ClashId, ClashQuery, CountQuery, Cursor, DatabaseRevision, Direction,
    Edge, Error, Event, EventQuery, History, HistoryQuery, Item, ItemId, ItemVersion, Kind,
    LogQuery, Page, Query, Result, RevertReport, Revision, Scalar, SchemaChange, SchemaDescription,
    SchemaVersion, SearchQuery, Settings, SyncReport, VersionId, Width,
};

/// One database of a repository. Each method syncs first when a sync is due, by the database's schedule: the
/// application needn't sync it itself (ADR-006), unless it opened it to
/// ([`SyncControl::Manual`](crate::SyncControl::Manual)). One with writes no sync pushed yet pushes them when it is
/// dropped, by the same rule.
///
/// The call that syncs, or the drop, waits for the remote. An application that can't wait reads and writes through
/// [`Manual`](crate::SyncControl::Manual) handles, and syncs with a managed one that follows
/// [`Database::changes`] on a thread of its own.
///
/// Every repository hands out the same type: only where a database is kept and how it syncs differ. Several processes
/// may open one database: a write is one transaction, and waits up to 5 seconds for another process's.
#[derive(Debug)]
pub struct Database {
    engine: StorageEngine,
}

impl Database {
    pub(super) fn on(engine: StorageEngine) -> Self {
        Self { engine }
    }

    #[cfg(test)]
    pub(crate) fn set_clock(&self, clock: std::sync::Arc<dyn crate::clock::Clock>) {
        self.engine.set_clock(clock);
    }

    /// Its name in its repository.
    #[must_use]
    pub fn name(&self) -> &str {
        self.engine.name()
    }

    /// The database as this replica holds it: its items, replica, schema version, settings and syncing.
    ///
    /// # Errors
    /// [`Error::Storage`](crate::Error::Storage) when its store can't be read.
    pub fn show(&self) -> Result<DatabaseInfo> {
        self.engine.show()
    }

    /// Changes the settings `settings` names, for this replica alone, and shows the database with them: a manual
    /// database syncs only when asked; a scheduled one by its policy, inside its methods; the author mode decides
    /// whether its writes record the author's email.
    ///
    /// # Errors
    /// [`Error::InvalidPolicy`](crate::Error::InvalidPolicy) for a schedule that doesn't hold (as
    /// [`SyncPolicy`](crate::SyncPolicy) says), nothing changed; [`Error::ReadOnly`](crate::Error::ReadOnly) and the like for a database
    /// this sidedb may not write.
    pub fn update(&self, settings: &Settings) -> Result<DatabaseInfo> {
        self.engine.update(settings)
    }

    /// Deletes the database (design §3.6): every item is set aside, kept in its history and in what sync shares, and
    /// it reads as empty. Its next sync carries the deletion to every replica. Returns how many items it set aside.
    ///
    /// # Errors
    /// [`Error::DatabaseDeleted`](crate::Error::DatabaseDeleted) for a database deleted already.
    pub fn delete(&self) -> Result<usize> {
        self.engine.delete()
    }

    /// Undoes the database's latest deletion: its items come back. Returns how many.
    ///
    /// # Errors
    /// [`Error::DatabaseNotDeleted`](crate::Error::DatabaseNotDeleted) for a database no deletion is in force for.
    pub fn restore(&self) -> Result<usize> {
        self.engine.restore()
    }

    /// Sets every item back to what it was at `to`, a database revision ([`Revision::Database`]), as one forward change
    /// each (design §4.5): `revert to <revision>`, merging with every replica's newer changes like any edit. An item
    /// created since gets the tombstone; one this copy lacks is brought back as it was. One transaction.
    ///
    /// # Errors
    /// [`Error::InvalidArgument`](crate::Error::InvalidArgument) for an item's revision;
    /// [`Error::Transport`](crate::Error::Transport) for a revision the database's history doesn't hold
    /// ([`TransportError::Revision`](crate::TransportError::Revision)).
    pub fn revert(&self, to: &Revision) -> Result<RevertReport> {
        self.engine.revert(to, None)
    }

    /// The database as it was at `revision`, a database revision: every read works on it, items, search, links,
    /// history, the schema and events, each document checked as a sync checks what it pulls (design §5); a write or a
    /// sync fails with [`Error::ReadOnly`](crate::Error::ReadOnly). It reads the history the last sync brought in.
    ///
    /// # Errors
    /// As [`Database::revert`].
    pub fn at(&self, revision: &Revision) -> Result<Self> {
        self.engine.at(revision).map(Self::on)
    }

    /// The database read and written at the schema version `version`, one it keeps, whatever its head: an older build
    /// of an application opens at its own version, and reads and writes through the lenses (ADR-004).
    ///
    /// # Errors
    /// [`Error::UnknownSchemaVersion`](crate::Error::UnknownSchemaVersion) for a version the database doesn't keep.
    pub fn at_schema(&self, version: &VersionId) -> Result<Self> {
        self.engine.at_schema(version).map(Self::on)
    }

    /// The database's syncs, newest first, as far as the last sync brought them in: a page of them with
    /// [`LogQuery::limit`], all of them without. A sync between two pages comes before both, so none is repeated or
    /// missed.
    ///
    /// # Errors
    /// [`Error::InvalidArgument`](crate::Error::InvalidArgument) for a limit of 0, or a position from another kind of
    /// list; [`Error::Transport`](crate::Error::Transport) when the history can't be read, or doesn't hold the
    /// position's sync ([`TransportError::Revision`](crate::TransportError::Revision)).
    pub fn log(&self, query: &LogQuery) -> Result<Page<DatabaseRevision>> {
        self.engine.log(query)
    }

    /// One feed of what an application must not miss while the database syncs on its own schedule (ADR-006): item
    /// changes, each item's unsettled clashes, documents a sync refused, and syncing failing or working again, each at a cursor
    /// ([`Update::cursor`]) to read on from. The iterator reads as it goes: with [`ChangesQuery::follow`] it waits for
    /// each next change, and syncs whenever one is due.
    ///
    /// # Errors
    /// [`Error::Storage`](crate::Error::Storage) when the database can't be read, from the iterator too, which then ends:
    /// a failed sync is an [`Update::SyncFailed`], not an error.
    pub fn changes(
        &self,
        query: &ChangesQuery,
    ) -> Result<impl Iterator<Item = Result<Update>> + use<'_>> {
        Ok(ChangeFeed::new(&self.engine, query))
    }

    /// The cursor after the latest change the database holds, its own or synced, without reading any item: a stamp to
    /// tell whether an answer still holds, or where a feed starts from now ([`ChangesQuery::since`]). A write, a merge,
    /// a refusal, a schema change and the database's deletion or restore each move it; a sync that brings nothing and a
    /// change of its settings don't.
    ///
    /// Take it before reading what it stamps: a change in between then makes the stamp old, never wrong.
    ///
    /// ```
    /// # use sidedb::{Change, FieldType, InMemoryRepository, Kind, KindSchema, Query, Repository, SchemaChange};
    /// # let schema = SchemaChange::first().kind("task", KindSchema::new().field("title", FieldType::Scalar));
    /// # let db = InMemoryRepository::new().create_with("tasks").schema(&schema).build()?;
    /// let stamp = db.cursor()?;
    /// let answer = db.items().list(&Query::kind("task").limit(50))?;
    /// // Asked again: the answer still holds
    /// assert_eq!(db.cursor()?, stamp);
    /// db.items().create(&Kind::new("task"), &Change::new().set("title", "Ship it"))?;
    /// assert_ne!(db.cursor()?, stamp);
    /// # Ok::<(), sidedb::Error>(())
    /// ```
    ///
    /// # Errors
    /// [`Error::Storage`](crate::Error::Storage) when the database can't be read.
    pub fn cursor(&self) -> Result<Cursor> {
        self.engine.store()?.cursor()
    }

    /// The database, writing as `author` (SDB-39): each change records it, with its time.
    #[must_use]
    pub fn with_author(self, author: Author) -> Self {
        Self::on(self.engine.with_author(author))
    }

    /// Runs `work`, several operations with no sync between them, and returns what it returns; then syncs once, if a sync
    /// is due by the database's schedule, also when `work` failed. A handle opened with [`SyncControl::Manual`](crate::SyncControl::Manual) doesn't
    /// sync then either. In a batch inside another, the outer one's end is when it syncs.
    ///
    /// It isn't a transaction: each write is saved by itself, other processes see it at once, and an error undoes none
    /// ([`Items::import`] writes all its changes or none). Only this handle holds back: another one syncs as it would,
    /// and [`Database::sync`] called in `work` syncs.
    ///
    /// ```
    /// # use sidedb::{Change, FieldType, InMemoryRepository, Kind, KindSchema, Query, Repository, SchemaChange};
    /// # let schema = SchemaChange::first().kind("task", KindSchema::new().field("title", FieldType::Scalar));
    /// # let db = InMemoryRepository::new().create_with("tasks").schema(&schema).build()?;
    /// let count = db.batch(|db| {
    ///     for title in ["Design", "Build", "Test"] {
    ///         db.items().create(&Kind::new("task"), &Change::new().set("title", title))?;
    ///     }
    ///     db.items().count(&Query::kind("task"))
    /// })?;
    /// assert_eq!(count, 3);
    /// # Ok::<(), sidedb::Error>(())
    /// ```
    ///
    /// # Errors
    /// What `work` fails with; otherwise [`Error::Storage`](crate::Error::Storage) and the like when the database can't be
    /// read after it. A sync that fails is in [`Database::status`], as any that wasn't asked for.
    pub fn batch<T, E: From<Error>>(
        &self,
        work: impl FnOnce(&Self) -> std::result::Result<T, E>,
    ) -> std::result::Result<T, E> {
        self.engine.batch(|| work(self))
    }

    /// Syncs if a sync is due, as [`Database::sync_with`] does with [`SyncOptions::new`].
    ///
    /// # Errors
    /// As [`Database::sync_with`].
    pub fn sync(&self) -> Result<Option<SyncReport>> {
        self.sync_with(&SyncOptions::new())
    }

    /// Syncs if a sync is due, or with [`SyncOptions::now`] whether one is or not. A sync is due by the database's
    /// policy ([`SyncPolicy`](crate::SyncPolicy)), and at once for a write no sync pushed yet, unless it backs off after a failure. `None`
    /// when none was due, as in a repository with nothing to sync with. It works on every handle, and whatever the
    /// database's settings: a manual one is synced by being asked.
    ///
    /// Documents are checked before they are merged (design §5), and what came in is indexed and derived in the same
    /// transaction.
    ///
    /// # Errors
    /// [`Error::Transport`](crate::Error::Transport) when the remote fails; [`Error::ReadOnly`](crate::Error::ReadOnly),
    /// [`Error::NewerDocumentFormat`](crate::Error::NewerDocumentFormat) or [`Error::UnreadableSchema`](crate::Error::UnreadableSchema) for a database
    /// this sidedb may not write; with [`SyncOptions::now`], [`Error::NoRemote`](crate::Error::NoRemote) when the
    /// repository has nothing to sync it with.
    pub fn sync_with(&self, options: &SyncOptions) -> Result<Option<SyncReport>> {
        self.engine.sync_with(options)
    }

    /// How it syncs, and how syncing has gone, as its file records it; nothing is synced.
    ///
    /// # Errors
    /// [`Error::Storage`](crate::Error::Storage) when its file can't be read.
    pub fn status(&self) -> Result<DatabaseStatus> {
        self.engine.status()
    }

    /// Its items.
    #[must_use]
    pub fn items(&self) -> Items<'_> {
        Items {
            engine: &self.engine,
        }
    }

    /// Its schema (ADR-004).
    #[must_use]
    pub fn schema(&self) -> Schema<'_> {
        Schema {
            engine: &self.engine,
        }
    }

    /// The events its schema derives (ADR-005).
    #[must_use]
    pub fn events(&self) -> Events<'_> {
        Events {
            engine: &self.engine,
        }
    }

    /// Its items' unsettled clashes (ADR-010).
    #[must_use]
    pub fn clashes(&self) -> Clashes<'_> {
        Clashes {
            engine: &self.engine,
        }
    }
}

/// A database's items ([`Database::items`]).
#[derive(Debug)]
pub struct Items<'a> {
    engine: &'a StorageEngine,
}

impl<'a> Items<'a> {
    /// The items the query matches, in ID order unless [`Query::order`] says another: as many as its limit, and where
    /// the rest starts ([`Page::next`], passed to [`Query::after`]). Without a limit it's all of them, each loaded, so
    /// give a long list one.
    ///
    /// ```
    /// # use sidedb::{Change, FieldType, InMemoryRepository, Kind, KindSchema, Repository, SchemaChange};
    /// use sidedb::{Order, Query};
    /// # let schema = SchemaChange::first().kind("task", KindSchema::new().field("title", FieldType::Scalar));
    /// # let db = InMemoryRepository::new().create_with("tasks").schema(&schema).build()?;
    /// # for n in 0..5 { db.items().create(&Kind::new("task"), &Change::new().set("title", n))?; }
    /// # let mut pages = 0;
    /// let query = Query::kind("task").order(Order::LastUpdateNewestFirst).limit(2);
    /// let mut page = db.items().list(&query)?;
    /// loop {
    ///     for task in &page.entries {
    ///         println!("{task}");
    ///     }
    /// #   pages += 1;
    ///     let Some(next) = page.next else { break };
    ///     page = db.items().list(&query.clone().after(next))?;
    /// }
    /// # assert_eq!(pages, 3);
    /// # Ok::<(), sidedb::Error>(())
    /// ```
    ///
    /// Only [`Page::next`] tells the end: a page can be short and have more after it, as an item set aside while it's
    /// read is left out.
    ///
    /// Each page is the list as it is when it's read. Between two pages:
    ///
    /// - an item edited before it's read can be missed in [`Order::LastUpdateNewestFirst`](crate::Order), as it moves to
    ///   the start; one edited after it's read is read again in [`Order::LastUpdate`](crate::Order), as it moves to the
    ///   end;
    /// - an item that arrives before the position is missed, in any order: a sync brings items created earlier elsewhere.
    ///
    /// For one fixed set, keep every ID ([`Items::ids`] without a limit) and [`show`](Items::show) a part of it at a time; to miss no change, follow
    /// [`Database::changes`].
    ///
    /// # Errors
    /// [`Error::InvalidArgument`](crate::Error::InvalidArgument) for a limit of 0, or a position made in another order
    /// or in a list of events; [`Error::Storage`](crate::Error::Storage) when the index can't be read; what the first item
    /// that can't be read fails with.
    pub fn list(&self, query: &Query) -> Result<Page<Item>> {
        let ids = self.ids(query)?;
        self.engine.items_of(ids)
    }

    /// The IDs of the items the query matches, as [`Items::list`] matches them (the kind, the conditions, deleted items,
    /// the order, the position and the limit), answered from the index without loading any item: a set to read a few of,
    /// or to look things up in.
    ///
    /// # Errors
    /// [`Error::InvalidArgument`](crate::Error::InvalidArgument) for a limit of 0, or a position made in another order
    /// or in a list of events; [`Error::Storage`](crate::Error::Storage) when the index can't be read.
    pub fn ids(&self, query: &Query) -> Result<Page<ItemId>> {
        self.engine.store()?.list(query)
    }

    /// How many items the query matches, as [`Items::list`] matches them, its position and limit too, counted by the
    /// index without loading any item: a filter's count. How many there are over all pages is the query's count without
    /// either.
    ///
    /// # Errors
    /// As [`Items::ids`]; a limit of 0 counts 0.
    pub fn count(&self, query: &Query) -> Result<usize> {
        self.engine.store()?.count(query)
    }

    /// How many of a query's items have each value of a field, counted by the index in one go: the items with each
    /// label, or in each status, with the query's filters.
    ///
    /// ```
    /// # use sidedb::{Change, FieldType, InMemoryRepository, Kind, KindSchema, Repository, SchemaChange};
    /// use sidedb::{CountQuery, Query, Scalar};
    /// # let kind = KindSchema::new().field("labels", FieldType::List).index("labels");
    /// # let db = InMemoryRepository::new().create_with("tasks").schema(&SchemaChange::first().kind("task", kind)).build()?;
    /// # let task = Kind::new("task");
    /// # db.items().create(&task, &Change::new().push("labels", "ui").push("labels", "bug"))?;
    /// # db.items().create(&task, &Change::new().push("labels", "ui"))?;
    /// # db.items().create(&task, &Change::new())?;
    /// let labels = db.items().count_by(&CountQuery::new(Query::kind("task"), "labels"))?;
    /// let counts: Vec<_> = labels.into_iter().map(|label| (label.value, label.count)).collect();
    /// // The last are the tasks with no label
    /// assert_eq!(counts, [(Some(Scalar::from("bug")), 1), (Some(Scalar::from("ui")), 2), (None, 1)]);
    /// # Ok::<(), sidedb::Error>(())
    /// ```
    ///
    /// - The values come in the order of [`Order::by`](crate::Order::by), then the items with nothing in the field. A
    ///   value no item has isn't there.
    /// - An item counts once for each different element of its list, so the counts can add up to more than the items. One
    ///   whose value is a map, or a list of nothing but lists and maps, counts nowhere.
    ///
    /// # Errors
    /// [`Error::InvalidArgument`](crate::Error::InvalidArgument) for a field that isn't indexed or derived; for a query
    /// without a kind, or with a limit or a position of its own; for a limit of 0, or a position in another field's values.
    /// [`Error::Storage`](crate::Error::Storage) when the index can't be read.
    pub fn count_by(&self, query: &CountQuery) -> Result<Page<ValueCount>> {
        self.engine.store()?.count_by(query)
    }

    /// The items whose searched fields match the query's text, of its kind when it has one, best match first, deleted
    /// items left out: as many as its limit, 1,000 unless it sets one, and where the rest starts, as [`Items::list`]
    /// gives items.
    ///
    /// A page starts after as many matches as were read before it. A match that's deleted, or an item that comes to
    /// match better than those read, moves the others by one place, so one can be missed or repeated between two pages.
    /// Every page ranks all the matches, so each costs what the first does.
    ///
    /// # Errors
    /// [`Error::InvalidArgument`](crate::Error::InvalidArgument) for a text that can't be parsed, a limit of 0, or a
    /// position of another search or of another kind of list ([`SearchQuery::after`]); what the first item that can't be
    /// read fails with.
    pub fn search(&self, query: &SearchQuery) -> Result<Page<Item>> {
        let ids = self.engine.store()?.matches(query)?;
        self.engine.items_of(ids)
    }

    /// The items `ids`, in that order.
    ///
    /// # Errors
    /// Each entry: [`Error::ItemNotFound`](crate::Error::ItemNotFound) for an item the database doesn't have.
    pub fn show(&self, ids: &[ItemId]) -> Result<impl Iterator<Item = Result<Item>> + use<'a>> {
        self.engine.sync_due_now()?;
        let engine = self.engine;
        #[allow(
            clippy::unnecessary_to_owned,
            reason = "the iterator may not borrow the slice"
        )]
        let ids = ids.to_vec().into_iter();
        Ok(ids.map(move |id| engine.item(id)))
    }

    /// The item's links of relation `rel` (any relation for `None`): those it holds, those pointing to it, or both.
    ///
    /// # Errors
    /// [`Error::Storage`](crate::Error::Storage) when the index can't be read.
    pub fn links(&self, id: ItemId, rel: Option<&str>, direction: Direction) -> Result<Vec<Edge>> {
        self.engine.store()?.links_of(id, rel, direction)
    }

    /// The item's history: its revisions, as far back as its document keeps them, oldest first unless
    /// [`HistoryQuery::newest_first`]; a page of them with [`HistoryQuery::limit`], all of them without.
    ///
    /// Each page is the history as it is when it's read: a revision a sync brings can sort before the position, and is
    /// then missed. The item's whole document is loaded for each page, so a limit keeps the result short, and saves
    /// little time.
    ///
    /// # Errors
    /// [`Error::ItemNotFound`](crate::Error::ItemNotFound) for an item the database doesn't have;
    /// [`Error::InvalidArgument`](crate::Error::InvalidArgument) for a limit of 0, or a position from another item's
    /// history, the other order or another kind of list.
    pub fn history(&self, id: ItemId, query: &HistoryQuery) -> Result<History> {
        self.engine
            .store()?
            .history(id, query)?
            .ok_or(Error::ItemNotFound(id))
    }

    /// Creates an item of `kind` with `change`'s operations, as its first revision; its ID.
    ///
    /// # Errors
    /// What the schema refuses: [`Error::UnknownKind`](crate::Error::UnknownKind),
    /// [`Error::UnknownField`](crate::Error::UnknownField), [`Error::FieldTypeMismatch`](crate::Error::FieldTypeMismatch),
    /// [`Error::UnknownRelation`](crate::Error::UnknownRelation), [`Error::LinkTargetKind`](crate::Error::LinkTargetKind);
    /// [`Error::UnreadableSchema`](crate::Error::UnreadableSchema) or [`Error::NewerDocumentFormat`](crate::Error::NewerDocumentFormat) for a database
    /// this sidedb may not write. Nothing is written then.
    pub fn create(&self, kind: &Kind, change: &Change) -> Result<ItemId> {
        self.engine
            .store()?
            .put(change.targeting(ChangeTarget::Create(kind.clone())))
    }

    /// Writes `change` to the item `id`, as one revision, made from the version `read_at` of it
    /// ([`Item::version`](crate::Item::version)): what the caller read, and decided from (ADR-016). Returns the version it
    /// wrote, for the caller's next update.
    ///
    /// The item may have changed since. The change is then merged with what is there, as two replicas' are: a write of
    /// another field, an edit elsewhere in a text and an entry of a list are all kept. Only when the two disagree, one
    /// field given two values, is the update refused, for the caller to read the item again and decide. A field the
    /// change sets to what it read as is no write of it: the other's value stays.
    ///
    /// ```
    /// # use sidedb::{FieldType, InMemoryRepository, Kind, KindSchema, Repository, SchemaChange};
    /// use sidedb::{Change, Error};
    /// # let kind = KindSchema::new().field("owner", FieldType::Scalar).field("status", FieldType::Scalar);
    /// # let db = InMemoryRepository::new().create_with("tasks").schema(&SchemaChange::first().kind("task", kind)).build()?;
    /// # let id = db.items().create(&Kind::new("task"), &Change::new())?;
    /// let items = db.items();
    /// let task = items.show(&[id])?.next().unwrap()?;
    /// // Meanwhile, someone else takes the task
    /// items.update(id, task.version(), &Change::new().set("owner", "grace"))?;
    ///
    /// // Another field: both are kept
    /// items.update(id, task.version(), &Change::new().set("status", "doing"))?;
    /// // The same one, with another value: nothing is written
    /// let refused = items.update(id, task.version(), &Change::new().set("owner", "ada"));
    /// let Err(Error::Conflict { clashes, .. }) = refused else { panic!("{refused:?}") };
    /// assert_eq!(clashes[0].field, "owner");
    /// # Ok::<(), sidedb::Error>(())
    /// ```
    ///
    /// - A clash a rule of the schema settles ([`KindSchema::resolve`](crate::KindSchema::resolve)) refuses nothing: the
    ///   rule decides, as in a sync.
    /// - It is refused only against what this copy of the database holds: writes made apart on two devices clash when a
    ///   sync brings them together ([`Database::clashes`]).
    /// - After an update that was merged, the version it returns still doesn't know what it was merged with, as the caller
    ///   doesn't: an update from it can be refused for that too. Reading the item again gives the version that does.
    ///
    /// # Errors
    /// [`Error::Conflict`](crate::Error::Conflict) when the change disagrees with one made since `read_at`;
    /// [`Error::UnknownVersion`](crate::Error::UnknownVersion) for a version this copy of the item doesn't hold;
    /// [`Error::ItemNotFound`](crate::Error::ItemNotFound) for an item the database doesn't have; what the schema
    /// refuses, as [`Items::create`], and [`Error::TextOutOfRange`](crate::Error::TextOutOfRange),
    /// [`Error::UnknownLink`](crate::Error::UnknownLink), both against the item as it was at `read_at`. Nothing is
    /// written then.
    pub fn update(
        &self,
        id: ItemId,
        read_at: &ItemVersion,
        change: &Change,
    ) -> Result<ItemVersion> {
        self.engine.store()?.update(id, read_at, change)
    }

    /// [`Items::update`] from the item as it is now.
    #[cfg(test)]
    pub(crate) fn update_latest(&self, id: ItemId, change: &Change) -> Result<ItemVersion> {
        let read_at = self.engine.item(id)?.version().clone();
        self.update(id, &read_at, change)
    }

    /// Gives the items `ids` the tombstone, one revision each with `message`, all in one transaction.
    ///
    /// # Errors
    /// As [`Items::update`], for the first item refused: nothing is written then.
    pub fn delete(&self, ids: &[ItemId], message: Option<&str>) -> Result<()> {
        self.engine
            .write_each(ids, |id| with_message(Change::update(id).delete(), message))
    }

    /// Takes the tombstone off the items `ids`, as [`Items::delete`] gives it.
    ///
    /// # Errors
    /// As [`Items::delete`].
    pub fn restore(&self, ids: &[ItemId], message: Option<&str>) -> Result<()> {
        self.engine.write_each(ids, |id| {
            with_message(Change::update(id).restore(), message)
        })
    }

    /// Writes the changes `changes` reads, one JSON object a line ([`Change::from_json`]; blank lines left out), in one
    /// transaction: all of them or none. Returns each change's item, in order. An update names the version of the item it
    /// was made from (`"read_at"`), and is merged or refused as [`Items::update`] does; two updates of one item from one
    /// version are two made apart, so put what belongs together in one.
    ///
    /// # Errors
    /// [`Error::MalformedChange`](crate::Error::MalformedChange) naming the line that isn't a change, nothing
    /// written; [`Error::Io`](crate::Error::Io) when `changes` can't be read; as [`Items::create`] and
    /// [`Items::update`] for a change the schema refuses.
    pub fn import(&self, changes: &mut dyn std::io::Read) -> Result<Vec<ItemId>> {
        use std::io::BufRead;
        let mut parsed = Vec::new();
        for (n, line) in std::io::BufReader::new(changes).lines().enumerate() {
            let line = line?;
            if line.trim().is_empty() {
                continue;
            }
            parsed.push(Change::from_json_at(&line, Some(n + 1))?);
        }
        self.engine.store()?.put_all(parsed)
    }

    /// Sets the items `ids` back to what they were at `to`, as [`Database::revert`] does for every item: a database
    /// revision, or one of an item's revisions ([`Revision::Item`]) for that one item alone, which undoes every later
    /// revision, a concurrent one another replica made included.
    ///
    /// # Errors
    /// [`Error::InvalidArgument`](crate::Error::InvalidArgument) for an item's revision with other than one item;
    /// [`Error::ItemNotFound`](crate::Error::ItemNotFound) or [`Error::UnknownRevision`](crate::Error::UnknownRevision) for
    /// an item's revision its item doesn't hold; as [`Database::revert`] otherwise.
    pub fn revert(&self, ids: &[ItemId], to: &Revision) -> Result<RevertReport> {
        match to {
            Revision::Item(revision) => {
                let [id] = ids else {
                    return Err(Error::InvalidArgument(format!(
                        "{revision} is one item's revision: revert that item alone"
                    )));
                };
                self.engine.store()?.revert_item(*id, *revision)
            }
            Revision::Database(_) => self.engine.revert(to, Some(ids)),
        }
    }

    /// Asks the next sync to trim the item's history, as far as every replica the remote has recorded holds, never
    /// further (design §4.2).
    ///
    /// # Errors
    /// [`Error::ItemNotFound`](crate::Error::ItemNotFound) for an item the database doesn't have.
    pub fn trim(&self, id: ItemId) -> Result<()> {
        let mut store = self.engine.store()?;
        store.get(id)?.ok_or(Error::ItemNotFound(id))?;
        store.trim(id);
        Ok(())
    }
}

fn with_message(change: Change, message: Option<&str>) -> Change {
    match message {
        Some(message) => change.message(message),
        None => change,
    }
}

/// The unsettled clashes of a database's items (ADR-010): scalar fields written on two or more replicas apart from each
/// other, whose value now was chosen by chance. Every replica lists the same ones. Any later write of the field settles
/// its clash, made here or with [`Items::update`], when it changes the value.
#[derive(Debug)]
pub struct Clashes<'a> {
    engine: &'a StorageEngine,
}

impl Clashes<'_> {
    /// The unsettled clashes the query matches, by item, then field: as many as its limit, and where the rest starts, as
    /// [`Items::list`] gives items. A deleted item's aren't listed; they come back when it's restored. Nor are those of
    /// an item with more than 2,000 changes written apart from others: finding them would take too long.
    ///
    /// # Errors
    /// [`Error::InvalidArgument`](crate::Error::InvalidArgument) for a limit of 0, or a position from another kind of
    /// list; [`Error::Storage`](crate::Error::Storage) when the index can't be read.
    pub fn list(&self, query: &ClashQuery) -> Result<Page<Clash>> {
        self.engine.store()?.clashes(query)
    }

    /// Settles the clash: writes `value`, one of its sides' or another, as the field's, or unsets it with `None`. It's a
    /// revision of the item like any other, written also when the field has that value already.
    ///
    /// ```
    /// # use sidedb::{Change, FieldType, InMemoryRepository, Kind, KindSchema, Repository, SchemaChange, SyncOptions};
    /// use sidedb::ClashQuery;
    /// # let schema = SchemaChange::first().kind("task", KindSchema::new().field("title", FieldType::Scalar));
    /// # let repo = InMemoryRepository::new();
    /// # let db = repo.create_with("tasks").schema(&schema).build()?;
    /// # let id = db.items().create(&Kind::new("task"), &Change::new().set("title", "Sign in"))?;
    /// # db.sync_with(&SyncOptions::new().now())?;
    /// # let theirs = repo.replica().database("tasks")?;
    /// # theirs.sync_with(&SyncOptions::new().now())?;
    /// # let read_at = db.items().show(&[id])?.next().unwrap()?.version().clone();
    /// # theirs.items().update(id, &read_at, &Change::new().set("title", "Log in"))?;
    /// # theirs.sync_with(&SyncOptions::new().now())?;
    /// # db.items().update(id, &read_at, &Change::new().set("title", "Sign-in page"))?;
    /// # db.sync_with(&SyncOptions::new().now())?;
    /// # let mut settled = 0;
    /// for clash in db.clashes().list(&ClashQuery::new())? {
    ///     // A person picks one of the sides: here, the first
    ///     db.clashes().settle(&clash.id, clash.sides[0].value.clone())?;
    /// #   settled += 1;
    /// }
    /// # assert_eq!(settled, 1);
    /// assert!(db.clashes().list(&ClashQuery::new())?.entries.is_empty());
    /// # Ok::<(), sidedb::Error>(())
    /// ```
    ///
    /// # Errors
    /// [`Error::ClashChanged`](crate::Error::ClashChanged) when the clash isn't there as `clash` names it: another side
    /// arrived, or it's settled, so list them again; [`Error::ItemNotFound`](crate::Error::ItemNotFound) for an item the
    /// database doesn't have; as [`Items::update`] otherwise, also
    /// [`Error::UnknownField`](crate::Error::UnknownField) for a field the database's schema version doesn't have.
    /// Nothing is written then.
    pub fn settle(&self, clash: &ClashId, value: Option<Scalar>) -> Result<()> {
        self.engine.store()?.settle(clash, value)
    }
}

/// A database's schema (ADR-004): every version it keeps, which sync to every replica.
#[derive(Debug)]
pub struct Schema<'a> {
    engine: &'a StorageEngine,
}

impl Schema<'_> {
    /// Every version the database keeps, each after its parent, with what it changed.
    ///
    /// # Errors
    /// [`Error::Storage`](crate::Error::Storage) when the database's record can't be read.
    pub fn list(&self) -> Result<impl Iterator<Item = Result<SchemaVersion>> + use<>> {
        Ok(self.engine.store()?.schema_versions()?.into_iter().map(Ok))
    }

    /// The kinds in full at `version`, or at the version the database reads and writes at: no kinds for a database
    /// with no schema yet.
    ///
    /// # Errors
    /// [`Error::UnknownSchemaVersion`](crate::Error::UnknownSchemaVersion) for a version the database doesn't keep.
    pub fn show(&self, version: Option<&VersionId>) -> Result<SchemaDescription> {
        self.engine.store()?.schema_description(version)
    }

    /// Adds the version `change` makes, and returns it; a version the database keeps already adds nothing, so an
    /// application ensures its schema at each start: its first schema, then each lens with its parent
    /// ([`SchemaChange::parent`], the version the one before returned). A lens without one applies to the head as it
    /// is then. The database reads and writes at the head from then on; its next sync carries it to every replica.
    ///
    /// # Errors
    /// [`Error::LensRefused`](crate::Error::LensRefused), [`Error::ExpressionRefused`](crate::Error::ExpressionRefused),
    /// [`Error::SchemaMismatch`](crate::Error::SchemaMismatch), [`Error::UnknownSchemaVersion`](crate::Error::UnknownSchemaVersion),
    /// [`Error::SeveralSchemaHeads`](crate::Error::SeveralSchemaHeads) or
    /// [`Error::SchemaChangeRefused`](crate::Error::SchemaChangeRefused) for a change that doesn't apply.
    pub fn update(&self, change: &SchemaChange) -> Result<VersionId> {
        self.engine.store()?.set_schema(change)
    }
}

/// The events a database's schema derives (ADR-005).
#[derive(Debug)]
pub struct Events<'a> {
    engine: &'a StorageEngine,
}

impl Events<'_> {
    /// The events the query matches, by time, then item, oldest first unless it asks for the
    /// [newest](EventQuery::newest_first): as many as its limit, and where the rest starts, as [`Items::list`] gives
    /// items.
    ///
    /// Each page is the list as it is when it's read: an event that comes to be before the position is missed. When an
    /// item's events at the position's own time change between two pages, one of them can be repeated or missed.
    ///
    /// # Errors
    /// [`Error::InvalidArgument`](crate::Error::InvalidArgument) for a limit of 0, or a position made in the other
    /// order or in a list of items ([`EventQuery::after`]); [`Error::Storage`](crate::Error::Storage) when the index can't
    /// be read.
    pub fn list(&self, query: &EventQuery) -> Result<Page<(ItemId, Event)>> {
        self.engine.store()?.list_events(query)
    }

    /// How many events the query matches in each bucket of `width`, each starting at a multiple of it; only buckets
    /// with events, by group (with [`EventQuery::by_group`]) then time.
    ///
    /// # Errors
    /// [`Error::InvalidArgument`](crate::Error::InvalidArgument) for a query with a limit or a position, as a part of a
    /// list has no whole buckets; [`Error::Storage`](crate::Error::Storage) when the index can't be read.
    pub fn count(&self, query: &EventQuery, width: Width) -> Result<Vec<EventCount>> {
        if query.limit.is_some() || query.after.is_some() {
            return Err(Error::InvalidArgument(
                "a count is of every event the query matches: it takes no limit and no position"
                    .into(),
            ));
        }
        let width = width.as_millis();
        let store = self.engine.store()?;
        Ok(if query.by_group {
            store
                .event_counts_by_group(query, width)?
                .into_iter()
                .map(|(group, bucket, count)| EventCount {
                    bucket,
                    group,
                    count,
                })
                .collect()
        } else {
            store
                .event_counts(query, width)?
                .into_iter()
                .map(|(bucket, count)| EventCount {
                    bucket,
                    group: String::new(),
                    count,
                })
                .collect()
        })
    }
}

#[cfg(test)]
mod database_tests;
#[cfg(test)]
mod fixture_tests;
#[cfg(test)]
mod tests;
