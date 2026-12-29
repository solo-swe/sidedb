//! [`InMemoryRepository`]: databases with nothing on disk, and replicas that sync through memory.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use super::storage_engine::{Origin, StorageEngine};
use super::{Database, DatabaseStatus, Repository, SyncControl, SyncOptions};
use crate::schema::Schema as KindsAtVersion;
use crate::store::{SqliteDriver, Storage, StorageDriver, StoragePlace, Store, check_health};
use crate::sync::RemoteHandle;
use crate::{Author, DatabaseSummary, Error, HealthReport, Result, SchemaChange, SyncReport};

/// Each in-memory database's name among SQLite's shared in-memory databases, unique in the process.
static NEXT_DATABASE: AtomicU64 = AtomicU64::new(0);

/// A new name among SQLite's shared in-memory databases: each connection opening it shares one database, which lives
/// as long as one of them does.
pub(crate) fn memory_uri() -> String {
    format!(
        "file:sidedb-memory-{}-{}?mode=memory&cache=shared",
        std::process::id(),
        NEXT_DATABASE.fetch_add(1, Ordering::Relaxed)
    )
}

/// A repository's default database, shared with the databases it opens: deleting the default clears it.
pub(crate) type DefaultName = Arc<Mutex<Option<String>>>;

/// Clears `default` when it names `name`.
pub(crate) fn forget_default(default: &DefaultName, name: &str) {
    let mut default = default.lock().unwrap_or_else(PoisonError::into_inner);
    if default.as_deref() == Some(name) {
        *default = None;
    }
}

/// A repository with nothing on disk: no file, no git, no process, no network (ADR-006). The repository unit tests
/// use, sidedb's and an application's: its databases are the same [`Database`] a [`GitRepository`] gives,
/// so a test runs the real merge, index and expressions.
///
/// [`InMemoryRepository::replica`] makes another repository that syncs with it, as a second clone of one remote
/// would. Its databases live as long as it does.
///
/// [`GitRepository`]: super::GitRepository
#[derive(Debug)]
pub struct InMemoryRepository {
    remote: RemoteHandle,
    driver: Arc<dyn StorageDriver>,
    databases: RefCell<BTreeMap<String, KeptDatabase>>,
    default: DefaultName,
    author: Option<Author>,
}

#[derive(Debug)]
struct KeptDatabase {
    place: StoragePlace,
    _open_storage_keeping_it_in_memory: Box<dyn Storage + Send>,
}

impl Default for InMemoryRepository {
    fn default() -> Self {
        Self::on(Arc::new(SqliteDriver))
    }
}

impl InMemoryRepository {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub(crate) fn on(driver: Arc<dyn StorageDriver>) -> Self {
        Self {
            remote: RemoteHandle::default(),
            driver,
            databases: RefCell::default(),
            default: DefaultName::default(),
            author: None,
        }
    }

    /// Another repository syncing with this one, as another clone of its remote: it holds none of its databases
    /// until it syncs.
    #[must_use]
    pub fn replica(&self) -> Self {
        Self {
            remote: self.remote.clone(),
            ..Self::on(self.driver.clone())
        }
    }

    /// The repository, its databases' writes by `author`.
    #[must_use]
    pub fn with_author(mut self, author: Author) -> Self {
        self.author = Some(author);
        self
    }

    /// Opens the database `name`, which it keeps, or makes when it doesn't, its handle syncing as `sync` says.
    fn open(&self, name: &str, sync: SyncControl) -> Result<StorageEngine> {
        let kept = self
            .databases
            .borrow()
            .get(name)
            .map(|database| database.place.clone());
        let place = if let Some(place) = kept {
            place
        } else {
            let place = StoragePlace::new(self.driver.clone(), memory_uri());
            let database = KeptDatabase {
                place: place.clone(),
                _open_storage_keeping_it_in_memory: place.storage()?,
            };
            self.databases
                .borrow_mut()
                .insert(name.to_owned(), database);
            place
        };
        let store = Store::open_at(&place, name, KindsAtVersion::stored())?;
        Ok(StorageEngine::new(
            name,
            place,
            store,
            Origin::Memory {
                remote: self.remote.clone(),
                default: self.default.clone(),
            },
            self.author.clone(),
            sync,
        ))
    }

    fn default_name(&self) -> std::sync::MutexGuard<'_, Option<String>> {
        self.default.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether its replicas' remote holds the database `name`.
    fn shared(&self, name: &str) -> bool {
        self.shared_names().iter().any(|shared| shared == name)
    }

    fn shared_names(&self) -> Vec<String> {
        let remote = self.remote.lock().unwrap_or_else(PoisonError::into_inner);
        remote.names().map(str::to_owned).collect()
    }

    fn kept(&self, name: &str) -> bool {
        self.databases.borrow().contains_key(name)
    }
}

impl Repository for InMemoryRepository {
    fn databases(
        &self,
        include_deleted: bool,
    ) -> Result<impl Iterator<Item = Result<DatabaseSummary>>> {
        let kept: Vec<String> = self.databases.borrow().keys().cloned().collect();
        let mut found = Vec::new();
        for name in &kept {
            let summary = self.open(name, SyncControl::Manual)?.store_summary()?;
            if let Some(summary) = summary.filter(|s| include_deleted || !s.deleted) {
                found.push(Ok(summary));
            }
        }
        found.extend(
            self.shared_names()
                .into_iter()
                .filter(|name| !kept.contains(name))
                .map(|name| Ok(DatabaseSummary::shared(name))),
        );
        Ok(found.into_iter())
    }

    fn open_database(&self, name: &str, sync: SyncControl) -> Result<Database> {
        if !self.kept(name) && !self.shared(name) {
            return Err(Error::DatabaseNotFound(name.to_owned()));
        }
        Ok(Database::on(self.open(name, sync)?))
    }

    fn set_default(&self, name: &str) -> Result<()> {
        if !self.kept(name) {
            return Err(Error::DatabaseNotFound(name.to_owned()));
        }
        *self.default_name() = Some(name.to_owned());
        Ok(())
    }

    fn show_default(&self) -> Result<Option<String>> {
        Ok(self.default_name().clone())
    }

    fn clear_default(&self) -> Result<()> {
        *self.default_name() = None;
        Ok(())
    }

    fn create_database(
        &self,
        name: &str,
        schema: Option<&SchemaChange>,
        sync: SyncControl,
    ) -> Result<Database> {
        super::check_database_name(name)?;
        if self.kept(name) {
            return Err(Error::DatabaseExists(name.to_owned()));
        }
        let database = Database::on(self.open(name, sync)?);
        let refused = schema.and_then(|change| database.schema().update(change).err());
        if let Some(refused) = refused {
            // Nothing is created then
            drop(database);
            self.databases.borrow_mut().remove(name);
            return Err(refused);
        }
        Ok(database)
    }

    fn sync_with(
        &self,
        options: &SyncOptions,
    ) -> Result<impl Iterator<Item = (String, Result<Option<SyncReport>>)> + use<'_>> {
        let mut names: Vec<String> = self.databases.borrow().keys().cloned().collect();
        names.extend(self.shared_names());
        names.sort();
        names.dedup();
        let options = options.clone();
        Ok(names.into_iter().map(move |name| {
            let report = self
                .open(&name, SyncControl::Managed)
                .and_then(|db| db.sync_with(&options));
            (name, report)
        }))
    }

    fn status(&self) -> Result<impl Iterator<Item = Result<DatabaseStatus>>> {
        let names: Vec<String> = self.databases.borrow().keys().cloned().collect();
        Ok(names.into_iter().map(move |name| {
            self.open(&name, SyncControl::Manual)
                .and_then(|db| db.status())
        }))
    }

    fn check(&self, name: &str) -> Result<HealthReport> {
        match self.databases.borrow().get(name) {
            Some(kept) => Ok(check_health(Some(name.to_owned()), &kept.place)),
            None => Err(Error::DatabaseNotFound(name.to_owned())),
        }
    }

    fn check_all(&self) -> Result<impl Iterator<Item = HealthReport>> {
        let databases = self.databases.borrow();
        let kept: Vec<(String, StoragePlace)> = databases
            .iter()
            .map(|(name, kept)| (name.clone(), kept.place.clone()))
            .collect();
        Ok(kept
            .into_iter()
            .map(|(name, place)| check_health(Some(name), &place)))
    }
}

#[cfg(test)]
mod tests;
