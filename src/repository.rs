//! The API as ADR-006 shapes it: a [`Repository`] of databases, each a [`Database`] whose items, clashes, schema and
//! events are handles of their own ([`Items`], [`Clashes`], [`Schema`], [`Events`]). The `sidedb` command is the same tree: a group is a
//! handle, a subcommand its method.
//!
//! Two repositories hand out the same [`Database`]: [`GitRepository`], a git clone, for applications and
//! integration tests; and [`InMemoryRepository`], nothing on disk, for unit tests. What differs is where a database is
//! kept and how it syncs, never the database.

mod builder;
mod database;
mod feed;
mod git;
mod memory;
mod storage_engine;

use std::path::PathBuf;

pub use builder::{DatabaseBuilder, NewDatabaseBuilder, SyncControl};
pub use database::{Clashes, Database, Events, Items, Schema};
pub use feed::{ChangesQuery, Update};
pub use git::GitRepository;
pub use memory::InMemoryRepository;

use crate::{
    Author, AuthorMode, DatabaseSummary, HealthReport, ReplicaId, Result, Scalar, SchemaChange,
    SyncMode, SyncPolicy, SyncReport, SyncSchedule, SyncStatus, VersionId,
};

/// A place databases are kept, each by its name, and synced from.
pub trait Repository {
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
    /// [`Error::Storage`](crate::Error::Storage)).
    fn database(&self, name: &str) -> Result<Database> {
        self.database_with(name).build()
    }

    /// The default database ([`Repository::set_default`]).
    ///
    /// # Errors
    /// [`Error::NoDefaultDatabase`](crate::Error::NoDefaultDatabase) with none set; as [`Repository::database`]
    /// otherwise.
    fn default_database(&self) -> Result<Database> {
        self.default_database_with().build()
    }

    /// The database `name`, opened with options:
    ///
    /// ```
    /// use sidedb::{InMemoryRepository, Repository, SyncControl};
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
    fn open_database(&self, name: &str, sync: SyncControl) -> Result<Database>;

    #[doc(hidden)]
    fn create_database(
        &self,
        name: &str,
        schema: Option<&SchemaChange>,
        sync: SyncControl,
    ) -> Result<Database>;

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
    fn create(&self, name: &str) -> Result<Database> {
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

    /// How each database it keeps syncs, and how syncing has gone. Nothing is synced, whatever is due or waits to be, and
    /// no remote is asked.
    ///
    /// # Errors
    /// As [`Repository::databases`].
    fn status(&self) -> Result<impl Iterator<Item = Result<DatabaseStatus>>>;

    /// Checks the database `name`: that its file is intact, its documents read, and its index is what they give; and
    /// what is left to settle, in its links, its syncing and its clashes (ADR-017). It's checked as it is, without being
    /// opened: nothing is written, upgraded or synced, and no remote is asked. What is wrong is in the report.
    ///
    /// It reads every document and builds an index of them in memory, so it's for when something seems wrong, not for
    /// every start.
    ///
    /// ```
    /// use sidedb::{InMemoryRepository, Repository};
    ///
    /// let repo = InMemoryRepository::new();
    /// repo.create("tasks")?;
    /// let report = repo.check("tasks")?;
    /// assert!(report.is_sound(), "{report}");
    /// # Ok::<(), sidedb::Error>(())
    /// ```
    ///
    /// # Errors
    /// [`Error::DatabaseNotFound`](crate::Error::DatabaseNotFound) for a database it doesn't keep;
    /// [`Error::Transport`](crate::Error::Transport) when git can't run.
    fn check(&self, name: &str) -> Result<HealthReport>;

    /// Checks every database it keeps, as [`Repository::check`] does, each as the iterator reaches it: also those too
    /// damaged for [`Repository::databases`] to list.
    ///
    /// # Errors
    /// As [`Repository::databases`].
    fn check_all(&self) -> Result<impl Iterator<Item = HealthReport>>;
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
    /// `None` for the items with nothing in the field, as [`Query::empty`](crate::Query::empty) finds them. A boolean is 0 or 1.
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
mod tests;
