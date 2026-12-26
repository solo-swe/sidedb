//! How a repository's database is opened or made with options (ADR-012).

use super::{Database, Repository};
use crate::{Error, Result, SchemaChange};

/// Who decides when one handle on a database syncs. It is the handle's alone: it changes no setting, and other handles
/// and processes sync the same database as they would.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SyncControl {
    /// sidedb: inside the handle's methods, when a sync is due by the database's [`Settings`](crate::Settings).
    #[default]
    Managed,
    /// The application: the handle syncs only when [`Database::sync`](super::Database::sync) or
    /// [`Database::sync_with`](super::Database::sync_with) is called, never in another method, in a feed it follows, or
    /// when it is dropped. Its writes stay pending until then, or until another handle syncs.
    Manual,
}

/// Opens a database with options: [`Repository::database_with`] and [`Repository::default_database_with`] make one.
#[derive(Debug)]
#[must_use = "build() opens the database"]
pub struct DatabaseBuilder<'a, R: ?Sized> {
    repository: &'a R,
    /// `None` for the repository's default database, looked up as it is built.
    name: Option<String>,
    sync: SyncControl,
}

impl<'a, R: Repository + ?Sized> DatabaseBuilder<'a, R> {
    pub(super) fn new(repository: &'a R, name: Option<&str>) -> Self {
        Self {
            repository,
            name: name.map(str::to_owned),
            sync: SyncControl::default(),
        }
    }

    /// Who decides when the handle syncs: [`SyncControl::Managed`] unless told otherwise.
    pub fn sync(mut self, sync: SyncControl) -> Self {
        self.sync = sync;
        self
    }

    /// Opens the database.
    ///
    /// # Errors
    /// As [`Repository::database`] and [`Repository::default_database`].
    pub fn build(self) -> Result<Database> {
        let name = match self.name {
            Some(name) => name,
            None => self
                .repository
                .show_default()?
                .ok_or(Error::NoDefaultDatabase)?,
        };
        self.repository.open_database(&name, self.sync)
    }
}

/// Makes a database with options: [`Repository::create_with`] makes one.
#[derive(Debug)]
#[must_use = "build() creates the database"]
pub struct NewDatabaseBuilder<'a, R: ?Sized> {
    repository: &'a R,
    name: String,
    schema: Option<SchemaChange>,
    sync: SyncControl,
}

impl<'a, R: Repository + ?Sized> NewDatabaseBuilder<'a, R> {
    pub(super) fn new(repository: &'a R, name: &str) -> Self {
        Self {
            repository,
            name: name.to_owned(),
            schema: None,
            sync: SyncControl::default(),
        }
    }

    /// The database's first schema version; it has no schema without one.
    pub fn schema(mut self, schema: &SchemaChange) -> Self {
        self.schema = Some(schema.clone());
        self
    }

    /// Who decides when the handle syncs, as [`DatabaseBuilder::sync`].
    pub fn sync(mut self, sync: SyncControl) -> Self {
        self.sync = sync;
        self
    }

    /// Creates the database: nothing is created when it's refused.
    ///
    /// # Errors
    /// As [`Repository::create`]; as [`Schema::update`](super::Schema::update) for the schema.
    pub fn build(self) -> Result<Database> {
        self.repository
            .create_database(&self.name, self.schema.as_ref(), self.sync)
    }
}
