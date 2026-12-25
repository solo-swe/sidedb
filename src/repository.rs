//! The API as ADR-006 shapes it: a [`Repository`] of databases, each a [`Database`] whose items, clashes, schema and
//! events are handles of their own ([`Items`], [`Clashes`], [`Schema`], [`Events`]). The `sidedb` command is the same tree: a group is a
//! handle, a subcommand its method.
//!
//! Two repositories hand out the same [`LoroSqliteDatabase`]: [`GitRepository`], a git clone, for applications and
//! integration tests; and [`InMemoryRepository`], nothing on disk, for unit tests. What differs is where a database is
//! kept and how it syncs, never the database.

mod builder;
mod database;
mod feed;
mod git;
mod memory;

use std::path::PathBuf;

pub use builder::{DatabaseBuilder, NewDatabaseBuilder, SyncControl};
pub use database::LoroSqliteDatabase;
pub use feed::{ChangesQuery, Update};
pub use git::GitRepository;
pub use memory::InMemoryRepository;

use crate::{
    Author, AuthorMode, Change, Clash, ClashId, ClashQuery, CountQuery, Cursor, DatabaseRevision,
    DatabaseSummary, Direction, Edge, Event, EventQuery, History, HistoryQuery, Item, ItemId, Kind,
    LogQuery, Page, Query, ReplicaId, Result, RevertReport, Revision, Scalar, SchemaChange,
    SchemaDescription, SchemaVersion, SearchQuery, Settings, SyncMode, SyncPolicy, SyncReport,
    SyncSchedule, SyncStatus, VersionId, Width,
};

/// A place databases are kept, each by its name, and synced from.
pub trait Repository {
    type Database: Database;

    /// Its databases, by name: deleted ones only with `include_deleted` (design §3.6).
    ///
    /// # Errors
    /// What the repository can't read: [`Error::Transport`](crate::Error::Transport) when git can't run,
    /// [`Error::Io`](crate::Error::Io) when its databases can't be listed.
    fn databases(
        &self,
        include_deleted: bool,
    ) -> Result<impl Iterator<Item = Result<DatabaseSummary>>>;

    /// The database `name`: one it keeps, or one its remote shares that it hasn't synced yet, which its first sync takes
    /// in.
    ///
    /// # Errors
    /// [`Error::DatabaseNotFound`](crate::Error::DatabaseNotFound) for a name neither it nor its remote has;
    /// otherwise what opening the database refuses ([`Error::NewerStoreFormat`](crate::Error::NewerStoreFormat),
    /// [`Error::Sqlite`](crate::Error::Sqlite)).
    fn database(&self, name: &str) -> Result<Self::Database> {
        self.database_with(name).build()
    }

    /// The default database ([`Repository::set_default`]).
    ///
    /// # Errors
    /// [`Error::NoDefaultDatabase`](crate::Error::NoDefaultDatabase) with none set; as [`Repository::database`]
    /// otherwise.
    fn default_database(&self) -> Result<Self::Database> {
        self.default_database_with().build()
    }

    /// The database `name`, opened with options:
    ///
    /// ```
    /// use sidedb::{Database, InMemoryRepository, Repository, SyncControl};
    ///
    /// let repo = InMemoryRepository::new();
    /// repo.create("tasks")?;
    /// // This handle syncs when the application says so, whatever the database's settings
    /// let db = repo.database_with("tasks").sync(SyncControl::Manual).build()?;
    /// db.sync()?;
    /// # Ok::<(), sidedb::Error>(())
    /// ```
    fn database_with(&self, name: &str) -> DatabaseBuilder<'_, Self> {
        DatabaseBuilder::new(self, Some(name))
    }

    /// The default database, opened with options, as [`Repository::database_with`].
    fn default_database_with(&self) -> DatabaseBuilder<'_, Self> {
        DatabaseBuilder::new(self, None)
    }

    // What the builders call: the one way to open a database, and the one way to make one, a repository implements
    #[doc(hidden)]
    fn open_database(&self, name: &str, sync: SyncControl) -> Result<Self::Database>;

    #[doc(hidden)]
    fn create_database(
        &self,
        name: &str,
        schema: Option<&SchemaChange>,
        sync: SyncControl,
    ) -> Result<Self::Database>;

    /// Makes `name` the database [`Repository::default_database`] opens. The default is this repository's own: never
    /// synced.
    ///
    /// # Errors
    /// [`Error::DatabaseNotFound`](crate::Error::DatabaseNotFound) for a database it doesn't keep.
    fn set_default(&self, name: &str) -> Result<()>;

    /// The default database's name, when one is set.
    ///
    /// # Errors
    /// What the repository can't read.
    fn show_default(&self) -> Result<Option<String>>;

    /// Takes the default away: [`Repository::default_database`] then finds none.
    ///
    /// # Errors
    /// What the repository can't write.
    fn clear_default(&self) -> Result<()>;

    /// A new database `name`, without a schema.
    ///
    /// # Errors
    /// [`Error::InvalidArgument`](crate::Error::InvalidArgument) for a name no git ref can hold (the ref a database
    /// syncs through is named after it); [`Error::DatabaseExists`](crate::Error::DatabaseExists) for a name it keeps
    /// already.
    fn create(&self, name: &str) -> Result<Self::Database> {
        self.create_with(name).build()
    }

    /// A new database `name`, made with options: its first schema version, and who decides when its handle syncs.
    ///
    /// ```
    /// use sidedb::{FieldType, InMemoryRepository, KindSchema, Repository, SchemaChange};
    ///
    /// let schema = SchemaChange::first().kind("task", KindSchema::new().field("title", FieldType::Scalar));
    /// let db = InMemoryRepository::new().create_with("tasks").schema(&schema).build()?;
    /// # Ok::<(), sidedb::Error>(())
    /// ```
    fn create_with(&self, name: &str) -> NewDatabaseBuilder<'_, Self> {
        NewDatabaseBuilder::new(self, name)
    }

    /// Syncs each database that is due, as [`Repository::sync_with`] does with [`SyncOptions::new`].
    ///
    /// # Errors
    /// As [`Repository::sync_with`].
    fn sync(
        &self,
    ) -> Result<impl Iterator<Item = (String, Result<Option<SyncReport>>)> + use<'_, Self>> {
        self.sync_with(&SyncOptions::new())
    }

    /// Syncs every database it keeps, and those its remote shares that it doesn't keep yet: each by name, with its
    /// outcome as [`Database::sync_with`] gives it, synced as the iterator reaches it.
    ///
    /// # Errors
    /// What listing the databases refuses, as [`Repository::databases`]; asking its remote what it shares too.
    fn sync_with(
        &self,
        options: &SyncOptions,
    ) -> Result<impl Iterator<Item = (String, Result<Option<SyncReport>>)> + use<'_, Self>>;

    /// How each database it keeps syncs, and how syncing has gone.
    ///
    /// # Errors
    /// As [`Repository::databases`].
    fn status(&self) -> Result<impl Iterator<Item = Result<DatabaseStatus>>>;
}

/// One database of a repository. Each method syncs first when a sync is due, by the database's schedule: the
/// application needn't sync it itself (ADR-006), unless it opened it to ([`SyncControl::Manual`]).
pub trait Database: Sized {
    /// The database as this replica holds it: its items, replica, schema version, settings and syncing.
    ///
    /// # Errors
    /// [`Error::Sqlite`](crate::Error::Sqlite) when its store can't be read.
    fn show(&self) -> Result<DatabaseInfo>;

    /// Changes the settings `settings` names, for this replica alone, and shows the database with them: a manual
    /// database syncs only when asked; a scheduled one by its policy, inside its methods; the author mode decides
    /// whether its writes record the author's email.
    ///
    /// # Errors
    /// [`Error::InvalidPolicy`](crate::Error::InvalidPolicy) for a schedule that doesn't hold (as
    /// [`SyncPolicy`] says), nothing changed; [`Error::ReadOnly`](crate::Error::ReadOnly) and the like for a database
    /// this sidedb may not write.
    fn update(&self, settings: &Settings) -> Result<DatabaseInfo>;

    /// Deletes the database (design §3.6): every item is set aside, kept in its history and in what sync shares, and
    /// it reads as empty. Its next sync carries the deletion to every replica. Returns how many items it set aside.
    ///
    /// # Errors
    /// [`Error::DatabaseDeleted`](crate::Error::DatabaseDeleted) for a database deleted already.
    fn delete(&self) -> Result<usize>;

    /// Undoes the database's latest deletion: its items come back. Returns how many.
    ///
    /// # Errors
    /// [`Error::DatabaseNotDeleted`](crate::Error::DatabaseNotDeleted) for a database no deletion is in force for.
    fn restore(&self) -> Result<usize>;

    /// Sets every item back to what it was at `to`, a database revision ([`Revision::Database`]), as one forward change
    /// each (design §4.5): `revert to <revision>`, merging with every replica's newer changes like any edit. An item
    /// created since gets the tombstone; one this copy lacks is brought back as it was. One transaction.
    ///
    /// # Errors
    /// [`Error::InvalidArgument`](crate::Error::InvalidArgument) for an item's revision;
    /// [`Error::Transport`](crate::Error::Transport) for a revision the database's history doesn't hold
    /// ([`TransportError::Revision`](crate::TransportError::Revision)).
    fn revert(&self, to: &Revision) -> Result<RevertReport>;

    /// The database as it was at `revision`, a database revision: every read works on it, items, search, links,
    /// history, the schema and events, each document checked as a sync checks what it pulls (design §5); a write or a
    /// sync fails with [`Error::ReadOnly`](crate::Error::ReadOnly). It reads the history the last sync brought in.
    ///
    /// # Errors
    /// As [`Database::revert`].
    fn at(&self, revision: &Revision) -> Result<Self>;

    /// The database read and written at the schema version `version`, one it keeps, whatever its head: an older build
    /// of an application opens at its own version, and reads and writes through the lenses (ADR-004).
    ///
    /// # Errors
    /// [`Error::UnknownSchemaVersion`](crate::Error::UnknownSchemaVersion) for a version the database doesn't keep.
    fn at_schema(&self, version: &VersionId) -> Result<Self>;

    /// The database's syncs, newest first, as far as the last sync brought them in: a page of them with
    /// [`LogQuery::limit`], all of them without. A sync between two pages comes before both, so none is repeated or
    /// missed.
    ///
    /// # Errors
    /// [`Error::InvalidArgument`](crate::Error::InvalidArgument) for a limit of 0, or a position from another kind of
    /// list; [`Error::Transport`](crate::Error::Transport) when the history can't be read, or doesn't hold the
    /// position's sync ([`TransportError::Revision`](crate::TransportError::Revision)).
    fn log(&self, query: &LogQuery) -> Result<Page<DatabaseRevision>>;

    /// One feed of what an application must not miss while the database syncs on its own schedule (ADR-006): item
    /// changes, each item's unsettled clashes, documents a sync refused, and syncing failing or working again, each at a cursor
    /// ([`Update::cursor`]) to read on from. The iterator reads as it goes: with [`ChangesQuery::follow`] it waits for
    /// each next change, and syncs whenever one is due.
    ///
    /// # Errors
    /// [`Error::Sqlite`](crate::Error::Sqlite) when the database can't be read, from the iterator too, which then ends:
    /// a failed sync is an [`Update::SyncFailed`], not an error.
    fn changes(
        &self,
        query: &ChangesQuery,
    ) -> Result<impl Iterator<Item = Result<Update>> + use<'_, Self>>;

    /// The cursor after the latest change the database holds, its own or synced, without reading any item: a stamp to
    /// tell whether an answer still holds, or where a feed starts from now ([`ChangesQuery::since`]). A write, a merge,
    /// a refusal, a schema change and the database's deletion or restore each move it; a sync that brings nothing and a
    /// change of its settings don't.
    ///
    /// Take it before reading what it stamps: a change in between then makes the stamp old, never wrong.
    ///
    /// ```
    /// # use sidedb::{Change, Database, FieldType, InMemoryRepository, Items, Kind, KindSchema, Query, Repository, SchemaChange};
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
    /// [`Error::Sqlite`](crate::Error::Sqlite) when the database can't be read.
    fn cursor(&self) -> Result<Cursor>;

    /// The database, writing as `author` (SDB-39): each change records it, with its time.
    #[must_use]
    fn with_author(self, author: Author) -> Self;

    /// Runs `work`, several operations with no sync between them, and returns what it returns; then syncs once, if a sync
    /// is due by the database's schedule, also when `work` failed. A handle opened with [`SyncControl::Manual`] doesn't
    /// sync then either. In a batch inside another, the outer one's end is when it syncs.
    ///
    /// It isn't a transaction: each write is saved by itself, other processes see it at once, and an error undoes none
    /// ([`Items::import`] writes all its changes or none). Only this handle holds back: another one syncs as it would,
    /// and [`Database::sync`] called in `work` syncs.
    ///
    /// ```
    /// # use sidedb::{Change, Database, FieldType, InMemoryRepository, Items, Kind, KindSchema, Query, Repository, SchemaChange};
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
    /// What `work` fails with; otherwise [`Error::Sqlite`](crate::Error::Sqlite) and the like when the database can't be
    /// read after it. A sync that fails is in [`Database::status`], as any that wasn't asked for.
    fn batch<T, E: From<crate::Error>>(
        &self,
        work: impl FnOnce(&Self) -> std::result::Result<T, E>,
    ) -> std::result::Result<T, E>;

    /// Syncs if a sync is due, as [`Database::sync_with`] does with [`SyncOptions::new`].
    ///
    /// # Errors
    /// As [`Database::sync_with`].
    fn sync(&self) -> Result<Option<SyncReport>> {
        self.sync_with(&SyncOptions::new())
    }

    /// Syncs if a sync is due, or with [`SyncOptions::now`] whether one is or not. A sync is due by the database's
    /// policy ([`SyncPolicy`]), and at once for a write no sync pushed yet, unless it backs off after a failure. `None`
    /// when none was due, as in a repository with nothing to sync with. It works on every handle, and whatever the
    /// database's settings: a manual one is synced by being asked.
    ///
    /// Documents are checked before they are merged (design §5), and what came in is indexed and derived in the same
    /// transaction.
    ///
    /// # Errors
    /// [`Error::Transport`](crate::Error::Transport) when the remote fails; [`Error::ReadOnly`](crate::Error::ReadOnly),
    /// [`Error::NewerLoro`](crate::Error::NewerLoro) or [`Error::UnreadableSchema`](crate::Error::UnreadableSchema) for a database
    /// this sidedb may not write; with [`SyncOptions::now`], [`Error::NoRemote`](crate::Error::NoRemote) when the
    /// repository has nothing to sync it with.
    fn sync_with(&self, options: &SyncOptions) -> Result<Option<SyncReport>>;

    /// How it syncs, and how syncing has gone, as its file records it; nothing is synced.
    ///
    /// # Errors
    /// [`Error::Sqlite`](crate::Error::Sqlite) when its file can't be read.
    fn status(&self) -> Result<DatabaseStatus>;

    /// Its items.
    fn items(&self) -> impl Items + '_;

    /// Its schema (ADR-004).
    fn schema(&self) -> impl Schema + '_;

    /// The events its schema derives (ADR-005).
    fn events(&self) -> impl Events + '_;

    /// Its items' unsettled clashes (ADR-010).
    fn clashes(&self) -> impl Clashes + '_;
}

/// A database's items.
pub trait Items {
    /// The items the query matches, in ID order unless [`Query::order`] says another: as many as its limit, and where
    /// the rest starts ([`Page::next`], passed to [`Query::after`]). Without a limit it's all of them, each loaded, so
    /// give a long list one.
    ///
    /// ```
    /// # use sidedb::{Change, Database, FieldType, InMemoryRepository, Items, Kind, KindSchema, Repository, SchemaChange};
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
    /// or in a list of events; [`Error::Sqlite`](crate::Error::Sqlite) when the index can't be read; what the first item
    /// that can't be read fails with.
    fn list(&self, query: &Query) -> Result<Page<Item>>;

    /// The IDs of the items the query matches, as [`Items::list`] matches them (the kind, the conditions, deleted items,
    /// the order, the position and the limit), answered from the index without loading any item: a set to read a few of,
    /// or to look things up in.
    ///
    /// # Errors
    /// [`Error::InvalidArgument`](crate::Error::InvalidArgument) for a limit of 0, or a position made in another order
    /// or in a list of events; [`Error::Sqlite`](crate::Error::Sqlite) when the index can't be read.
    fn ids(&self, query: &Query) -> Result<Page<ItemId>>;

    /// How many items the query matches, as [`Items::list`] matches them, its position and limit too, counted by the
    /// index without loading any item: a filter's count. How many there are over all pages is the query's count without
    /// either.
    ///
    /// # Errors
    /// As [`Items::ids`]; a limit of 0 counts 0.
    fn count(&self, query: &Query) -> Result<usize>;

    /// How many of a query's items have each value of a field, counted by the index in one go: the items with each
    /// label, or in each status, with the query's filters.
    ///
    /// ```
    /// # use sidedb::{Change, Database, FieldType, InMemoryRepository, Items, Kind, KindSchema, Repository, SchemaChange};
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
    /// [`Error::Sqlite`](crate::Error::Sqlite) when the index can't be read.
    fn count_by(&self, query: &CountQuery) -> Result<Page<ValueCount>>;

    /// The items whose searched fields match the query's text, of its kind when it has one, best match first, deleted
    /// items left out: as many as its limit, 1,000 unless it sets one, and where the rest starts, as [`Items::list`]
    /// gives items.
    ///
    /// A page starts after as many matches as were read before it. A match that's deleted, or an item that comes to
    /// match better than those read, moves the others by one place, so one can be missed or repeated between two pages.
    /// Every page ranks all the matches, so each costs what the first does.
    ///
    /// # Errors
    /// [`Error::InvalidArgument`](crate::Error::InvalidArgument) for a limit of 0, or a position of another
    /// search or of another kind of list ([`SearchQuery::after`]); [`Error::Sqlite`](crate::Error::Sqlite) for a text
    /// FTS5 can't parse; what the first item that can't be read fails with.
    fn search(&self, query: &SearchQuery) -> Result<Page<Item>>;

    /// The items `ids`, in that order.
    ///
    /// # Errors
    /// Each entry: [`Error::ItemNotFound`](crate::Error::ItemNotFound) for an item the database doesn't have.
    fn show(&self, ids: &[ItemId]) -> Result<impl Iterator<Item = Result<Item>> + use<Self>>;

    /// The item's links of relation `rel` (any relation for `None`): those it holds, those pointing to it, or both.
    ///
    /// # Errors
    /// [`Error::Sqlite`](crate::Error::Sqlite) when the index can't be read.
    fn links(&self, id: ItemId, rel: Option<&str>, direction: Direction) -> Result<Vec<Edge>>;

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
    fn history(&self, id: ItemId, query: &HistoryQuery) -> Result<History>;

    /// Creates an item of `kind` with `change`'s operations, as its first revision; its ID.
    ///
    /// # Errors
    /// What the schema refuses: [`Error::UnknownKind`](crate::Error::UnknownKind),
    /// [`Error::UnknownField`](crate::Error::UnknownField), [`Error::FieldTypeMismatch`](crate::Error::FieldTypeMismatch),
    /// [`Error::UnknownRelation`](crate::Error::UnknownRelation), [`Error::LinkTargetKind`](crate::Error::LinkTargetKind);
    /// [`Error::UnreadableSchema`](crate::Error::UnreadableSchema) or [`Error::NewerLoro`](crate::Error::NewerLoro) for a database
    /// this sidedb may not write. Nothing is written then.
    fn create(&self, kind: &Kind, change: &Change) -> Result<ItemId>;

    /// Writes `change` to the item `id`, as one revision.
    ///
    /// # Errors
    /// [`Error::ItemNotFound`](crate::Error::ItemNotFound) for an item the database doesn't have; what the schema
    /// refuses, as [`Items::create`], and [`Error::TextOutOfRange`](crate::Error::TextOutOfRange),
    /// [`Error::UnknownLink`](crate::Error::UnknownLink).
    fn update(&self, id: ItemId, change: &Change) -> Result<()>;

    /// Gives the items `ids` the tombstone, one revision each with `message`, all in one transaction.
    ///
    /// # Errors
    /// As [`Items::update`], for the first item refused: nothing is written then.
    fn delete(&self, ids: &[ItemId], message: Option<&str>) -> Result<()>;

    /// Takes the tombstone off the items `ids`, as [`Items::delete`] gives it.
    ///
    /// # Errors
    /// As [`Items::delete`].
    fn restore(&self, ids: &[ItemId], message: Option<&str>) -> Result<()>;

    /// Writes the changes `changes` reads, one JSON object a line ([`Change::from_json`]; blank lines left out), in one
    /// transaction: all of them or none. Returns each change's item, in order.
    ///
    /// # Errors
    /// [`Error::MalformedChange`](crate::Error::MalformedChange) naming the line that isn't a change, nothing
    /// written; [`Error::Io`](crate::Error::Io) when `changes` can't be read; as [`Items::create`] and
    /// [`Items::update`] for a change the schema refuses.
    fn import(&self, changes: &mut dyn std::io::Read) -> Result<Vec<ItemId>>;

    /// Sets the items `ids` back to what they were at `to`, as [`Database::revert`] does for every item: a database
    /// revision, or one of an item's revisions ([`Revision::Item`]) for that one item alone, which undoes every later
    /// revision, a concurrent one another replica made included.
    ///
    /// # Errors
    /// [`Error::InvalidArgument`](crate::Error::InvalidArgument) for an item's revision with other than one item;
    /// [`Error::ItemNotFound`](crate::Error::ItemNotFound) or [`Error::UnknownRevision`](crate::Error::UnknownRevision) for
    /// an item's revision its item doesn't hold; as [`Database::revert`] otherwise.
    fn revert(&self, ids: &[ItemId], to: &Revision) -> Result<RevertReport>;

    /// Asks the next sync to trim the item's history, as far as every replica the remote has recorded holds, never
    /// further (design §4.2).
    ///
    /// # Errors
    /// [`Error::ItemNotFound`](crate::Error::ItemNotFound) for an item the database doesn't have.
    fn trim(&self, id: ItemId) -> Result<()>;
}

/// The unsettled clashes of a database's items (ADR-010): scalar fields written on two or more replicas apart from each
/// other, whose value now was chosen by chance. Every replica lists the same ones. Any later write of the field settles
/// its clash, made here or with [`Items::update`], when it changes the value.
pub trait Clashes {
    /// The unsettled clashes the query matches, by item, then field: as many as its limit, and where the rest starts, as
    /// [`Items::list`] gives items. A deleted item's aren't listed; they come back when it's restored. Nor are those of
    /// an item with more than 2,000 changes written apart from others: finding them would take too long.
    ///
    /// # Errors
    /// [`Error::InvalidArgument`](crate::Error::InvalidArgument) for a limit of 0, or a position from another kind of
    /// list; [`Error::Sqlite`](crate::Error::Sqlite) when the index can't be read.
    fn list(&self, query: &ClashQuery) -> Result<Page<Clash>>;

    /// Settles the clash: writes `value`, one of its sides' or another, as the field's, or unsets it with `None`. It's a
    /// revision of the item like any other, written also when the field has that value already.
    ///
    /// ```
    /// # use sidedb::{Change, FieldType, InMemoryRepository, Items, Kind, KindSchema, Repository, SchemaChange, SyncOptions};
    /// use sidedb::{ClashQuery, Clashes, Database};
    /// # let schema = SchemaChange::first().kind("task", KindSchema::new().field("title", FieldType::Scalar));
    /// # let repo = InMemoryRepository::new();
    /// # let db = repo.create_with("tasks").schema(&schema).build()?;
    /// # let id = db.items().create(&Kind::new("task"), &Change::new().set("title", "Sign in"))?;
    /// # db.sync_with(&SyncOptions::new().now())?;
    /// # let theirs = repo.replica().database("tasks")?;
    /// # theirs.sync_with(&SyncOptions::new().now())?;
    /// # theirs.items().update(id, &Change::new().set("title", "Log in"))?;
    /// # theirs.sync_with(&SyncOptions::new().now())?;
    /// # db.items().update(id, &Change::new().set("title", "Sign-in page"))?;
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
    fn settle(&self, clash: &ClashId, value: Option<Scalar>) -> Result<()>;
}

/// A database's schema (ADR-004): every version it keeps, which sync to every replica.
pub trait Schema {
    /// Every version the database keeps, each after its parent, with what it changed.
    ///
    /// # Errors
    /// [`Error::Sqlite`](crate::Error::Sqlite) when the database's record can't be read.
    fn list(&self) -> Result<impl Iterator<Item = Result<SchemaVersion>>>;

    /// The kinds in full at `version`, or at the version the database reads and writes at: no kinds for a database
    /// with no schema yet.
    ///
    /// # Errors
    /// [`Error::UnknownSchemaVersion`](crate::Error::UnknownSchemaVersion) for a version the database doesn't keep.
    fn show(&self, version: Option<&VersionId>) -> Result<SchemaDescription>;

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
    fn update(&self, change: &SchemaChange) -> Result<VersionId>;
}

/// The events a database's schema derives (ADR-005).
pub trait Events {
    /// The events the query matches, by time, then item, oldest first unless it asks for the
    /// [newest](EventQuery::newest_first): as many as its limit, and where the rest starts, as [`Items::list`] gives
    /// items.
    ///
    /// Each page is the list as it is when it's read: an event that comes to be before the position is missed. When an
    /// item's events at the position's own time change between two pages, one of them can be repeated or missed.
    ///
    /// # Errors
    /// [`Error::InvalidArgument`](crate::Error::InvalidArgument) for a limit of 0, or a position made in the other
    /// order or in a list of items ([`EventQuery::after`]); [`Error::Sqlite`](crate::Error::Sqlite) when the index can't
    /// be read.
    fn list(&self, query: &EventQuery) -> Result<Page<(ItemId, Event)>>;

    /// How many events the query matches in each bucket of `width`, each starting at a multiple of it; only buckets
    /// with events, by group (with [`EventQuery::by_group`]) then time.
    ///
    /// # Errors
    /// [`Error::InvalidArgument`](crate::Error::InvalidArgument) for a query with a limit or a position, as a part of a
    /// list has no whole buckets; [`Error::Sqlite`](crate::Error::Sqlite) when the index can't be read.
    fn count(&self, query: &EventQuery, width: Width) -> Result<Vec<EventCount>>;
}

/// Where a [`GitRepository`] is, and who writes.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct RepositoryOptions {
    /// The clone, or any folder in one.
    pub repo: PathBuf,
    /// Who its databases' writes are by; the clone's git user (`user.name`, `user.email`) without one.
    pub author: Option<Author>,
}

impl Default for RepositoryOptions {
    fn default() -> Self {
        Self {
            repo: PathBuf::from("."),
            author: None,
        }
    }
}

impl RepositoryOptions {
    /// The clone at `repo`, written as its git user.
    #[must_use]
    pub fn new(repo: impl Into<PathBuf>) -> Self {
        Self {
            repo: repo.into(),
            author: None,
        }
    }

    /// Its databases' writes by `author`.
    #[must_use]
    pub fn author(mut self, author: Author) -> Self {
        self.author = Some(author);
        self
    }
}

/// How a sync runs: only when one is due, unless told otherwise.
#[derive(Debug, Clone, Default)]
#[non_exhaustive]
pub struct SyncOptions {
    /// Whether one is due or not.
    pub now: bool,
    /// The message of what it pushes, in the remote's history; never item text (design §3.2).
    pub message: Option<String>,
}

impl SyncOptions {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether a sync is due or not: for a "sync" button, or to get others' changes at once.
    #[must_use]
    pub fn now(mut self) -> Self {
        self.now = true;
        self
    }

    /// The message of what it pushes.
    #[must_use]
    pub fn message(mut self, message: impl Into<String>) -> Self {
        self.message = Some(message.into());
        self
    }
}

/// A database's syncing: how its repository syncs it, and how syncing has gone, as its file records it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[non_exhaustive]
pub struct DatabaseStatus {
    pub name: String,
    pub schedule: SyncSchedule,
    /// Its `next_due` is set when the schedule is [`SyncSchedule::WhenDue`].
    #[serde(flatten)]
    pub status: SyncStatus,
}

/// A database as one replica holds it ([`Database::show`]).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[non_exhaustive]
pub struct DatabaseInfo {
    /// Its name, items and deletion, as [`Repository::databases`] lists it.
    #[serde(flatten)]
    pub summary: DatabaseSummary,
    /// The replica this copy writes as.
    pub replica: ReplicaId,
    /// The schema version it reads and writes at; `None` before it has a schema, or when it has none this sidedb can
    /// read.
    pub schema_version: Option<VersionId>,
    /// How many of its schema versions this sidedb can't read: with any, it's read and never written
    /// ([`Error::UnreadableSchema`](crate::Error::UnreadableSchema)).
    pub unreadable_schema_versions: usize,
    /// Its settings ([`Database::update`]): this replica's own, never synced.
    pub sync: SyncMode,
    pub policy: SyncPolicy,
    pub author_mode: AuthorMode,
    pub status: DatabaseStatus,
}

/// How many items have a value ([`Items::count_by`]).
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
#[non_exhaustive]
pub struct ValueCount {
    /// `None` for the items with nothing in the field, as [`Query::empty`] finds them. A boolean is 0 or 1.
    pub value: Option<Scalar>,
    pub count: u64,
}

/// How many events one bucket holds.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[non_exhaustive]
pub struct EventCount {
    /// The bucket's start, a multiple of the width, in milliseconds since the Unix epoch.
    pub bucket: i64,
    /// The events' group; empty when not counted by group.
    pub group: String,
    pub count: u64,
}

/// Refuses a name no database can have: it names the git ref the database syncs through, `refs/sidedb/db/<name>`, so
/// it is one ref component by git's rules (`git check-ref-format`), checked the same in every repository, so a
/// database made in memory could be made in a clone. Checked where a name is set: [`Repository::create`].
pub(crate) fn check_database_name(name: &str) -> Result<()> {
    let refused = |why: &str| {
        Err(crate::Error::InvalidArgument(format!(
            "\"{}\" can't name a database: {why}",
            crate::output::escaped(name)
        )))
    };
    if name.is_empty() {
        return refused("a name has at least one character");
    }
    if let Some(c) = name
        .chars()
        .find(|c| c.is_ascii_control() || " ~^:?*[\\/".contains(*c))
    {
        return refused(&format!(
            "a name has no spaces, control characters, or any of ~^:?*[\\/ ({c:?})"
        ));
    }
    if name.starts_with('.') || name.ends_with('.') || name.contains("..") {
        return refused("a name doesn't start or end with a dot, nor hold two in a row");
    }
    // In any case: on a file system that ignores case (macOS, Windows) `x.LOCK` is git's lock file for the ref `x`
    if name.to_ascii_lowercase().ends_with(".lock") || name.contains("@{") {
        return refused("a name doesn't end with .lock (in any case), nor hold @{");
    }
    Ok(())
}

#[cfg(test)]
mod database_tests {
    use super::tests::NAMES;
    use super::*;

    #[test]
    fn a_database_is_created_under_each_name_it_can_have() {
        for name in NAMES {
            let repo = InMemoryRepository::new();
            assert_eq!(repo.create(name).unwrap().name(), name);
        }
    }
}
#[cfg(test)]
mod tests;
