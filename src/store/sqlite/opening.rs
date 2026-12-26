//! Opening a store on SQLite.

use std::path::Path;

use super::SqliteStorage;
use crate::Result;
use crate::schema::Schema;
use crate::store::Store;

/// The database in a store's folder. Its name says nothing on purpose: the folder's contents are sidedb's own.
pub(crate) fn database_in(folder: &Path) -> std::path::PathBuf {
    folder.join("0")
}

impl Store {
    /// Opens the store kept in `folder`, creating both when there are none: the engine alone, for its tests and the
    /// fuzzer. Applications open a [`Database`](crate::Database) through a [`Repository`](crate::Repository).
    ///
    /// The store opens at the schema's version (ADR-004): every item, whatever version wrote it, reads at that one.
    /// The schema's versions the database lacks are added to it, and sync to every replica; [`Schema::stored`] opens at
    /// the database's own head. The index is rebuilt from the documents when it's missing, or was built for another
    /// version, or other indexed or searched fields.
    ///
    /// # Errors
    /// - [`Error::Io`](crate::Error::Io) when the folder can't be created;
    /// - [`Error::Storage`](crate::Error::Storage) when the store can't be opened or what the folder holds isn't one;
    /// - [`Error::NewerStoreFormat`](crate::Error::NewerStoreFormat) when a later sidedb wrote it in a format this one
    ///   doesn't know;
    /// - [`Error::LensRefused`](crate::Error::LensRefused) for a lens of the schema's that doesn't apply, or holds an
    ///   expression that is refused;
    /// - [`Error::ExpressionRefused`](crate::Error::ExpressionRefused) for an expression of the schema's first version
    ///   that is refused (ADR-005);
    /// - [`Error::SchemaChangeRefused`](crate::Error::SchemaChangeRefused) for a schema whose first version isn't the
    ///   database's: a schema changes by a lens.
    #[cfg(any(test, fuzzing))]
    pub fn open(folder: impl AsRef<Path>, schema: Schema) -> Result<Self> {
        let folder = folder.as_ref();
        std::fs::create_dir_all(folder)?;
        Self::open_database(database_in(folder), schema)
    }

    /// [`Store::open`], recording the name its application opens it by: how the `sidedb` command finds it (design
    /// §3.6).
    pub(crate) fn open_named(folder: &Path, name: &str, schema: Schema) -> Result<Self> {
        std::fs::create_dir_all(folder)?;
        Self::open_named_database(database_in(folder), name, schema)
    }

    /// [`Store::open_named`] of the database itself: a path, or one of SQLite's `file:` URIs.
    pub(crate) fn open_named_database(
        database: impl AsRef<Path>,
        name: &str,
        schema: Schema,
    ) -> Result<Self> {
        let store = Self::open_database(database, schema)?;
        store.record_name(name)?;
        Ok(store)
    }

    /// [`Store::open`] of the database itself: a path, or one of SQLite's `file:` URIs.
    pub(crate) fn open_database(database: impl AsRef<Path>, schema: Schema) -> Result<Self> {
        Self::on(Box::new(SqliteStorage::open(database.as_ref())?), schema)
    }

    /// A store in memory, gone when it is dropped: for the engine's tests and the fuzzer.
    ///
    /// # Errors
    /// [`Error::Storage`](crate::Error::Storage) when SQLite can't create it.
    #[cfg(any(test, fuzzing))]
    pub fn in_memory(schema: Schema) -> Result<Self> {
        Self::on(Box::new(SqliteStorage::in_memory()?), schema)
    }

    /// Opens the store kept in `folder` (as [`Store::open`] keeps one) to read it, at the database's own schema
    /// ([`Schema::stored`]), without its application's: [`Store::get`], [`Store::history`] and the index's queries
    /// work, and nothing in the store changes, not even its index. A write or a sync is refused with
    /// [`Error::ReadOnly`](crate::Error::ReadOnly).
    ///
    /// # Errors
    /// - [`Error::Storage`](crate::Error::Storage) when the folder holds no store, or it can't be opened;
    /// - [`Error::NewerStoreFormat`](crate::Error::NewerStoreFormat) or
    ///   [`Error::OlderStoreFormat`](crate::Error::OlderStoreFormat) for a store in another format than this sidedb's.
    #[cfg(any(test, fuzzing))]
    pub fn open_read_only(folder: impl AsRef<Path>) -> Result<Self> {
        let database = database_in(folder.as_ref());
        Self::read_only_on(Box::new(SqliteStorage::open_read_only(&database)?))
    }
}
