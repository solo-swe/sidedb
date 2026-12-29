//! [`GitRepository`]: a git clone's databases, kept in its git folder and synced over its remotes (ADR-002).

use std::path::PathBuf;
use std::sync::Arc;

use super::storage_engine::{Origin, StorageEngine};
use super::{Database, DatabaseStatus, Repository, SyncControl, SyncOptions};
use crate::schema::Schema as KindsAtVersion;
use crate::store::{
    NAME, StorageDriver, StoragePlace, Store, check_health, database_in, databases_in, summaries_in,
};
use crate::sync::git::{
    Git, GitConfig, GitHandle, clone_user, shared_databases, store_folder, stores_folder,
};
use crate::{Author, DatabaseSummary, Error, HealthReport, Result, SchemaChange, SyncReport};

/// The file in the clone's folder of stores that names its default database: the clone's own, never committed or
/// synced, and no git config key (ADR-006).
const DEFAULT_FILE: &str = "default";

/// The clone's default database, as its file names it.
fn default_of(git: &dyn Git) -> Result<Option<String>> {
    match std::fs::read_to_string(stores_folder(git)?.join(DEFAULT_FILE)) {
        Ok(name) => Ok(Some(name).filter(|name| !name.is_empty())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn clear_default_of(git: &dyn Git) -> Result<()> {
    match std::fs::remove_file(stores_folder(git)?.join(DEFAULT_FILE)) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
        _ => Ok(()),
    }
}

/// Clears the clone's default when it names `name`: what deleting that database does.
pub(crate) fn forget_default(git: &dyn Git, name: &str) -> Result<()> {
    if default_of(git)?.as_deref() == Some(name) {
        clear_default_of(git)?;
    }
    Ok(())
}

/// A git clone's databases (ADR-002): each kept in the clone's git folder, never committed and shared by its
/// worktrees, and synced through a ref of its own on the clone's `origin` (`sidedb.<name>.remote` names another). The
/// place and what it holds are sidedb's own.
#[derive(Debug)]
pub struct GitRepository {
    git: GitHandle,
    driver: Arc<dyn StorageDriver>,
    /// The author the options gave, over the clone's git user.
    author: Option<Author>,
}

impl GitRepository {
    /// [`GitRepository::open`] (in the git transport's one edge with the system), running `git`, its databases' files
    /// opened by `driver`.
    pub(crate) fn with_git(
        git: GitHandle,
        driver: Arc<dyn StorageDriver>,
        author: Option<Author>,
    ) -> Result<Self> {
        let repository = Self {
            git,
            driver,
            author,
        };
        // A folder that isn't in a clone is refused here, not at the first database
        repository.stores()?;
        Ok(repository)
    }

    fn stores(&self) -> Result<PathBuf> {
        Ok(stores_folder(&*self.git)?)
    }

    /// The database `name`'s folder, and whether it is kept there.
    fn folder(&self, name: &str) -> Result<(PathBuf, bool)> {
        let folder = store_folder(&*self.git, name)?;
        let kept = database_in(&folder).is_file();
        Ok((folder, kept))
    }

    /// Opens the database `name` kept in `folder`, creating it there when it isn't, its handle syncing as `sync` says.
    fn open_at(
        &self,
        folder: &std::path::Path,
        name: &str,
        sync: SyncControl,
    ) -> Result<StorageEngine> {
        std::fs::create_dir_all(folder)?;
        let place = StoragePlace::new(self.driver.clone(), database_in(folder));
        let store = Store::open_at(&place, name, KindsAtVersion::stored())?;
        // The clone's git user, whole: the database's author mode says how much of it a write records
        let author = match &self.author {
            Some(author) => Some(author.clone()),
            None => clone_user(&GitConfig::read(&*self.git)?),
        };
        Ok(StorageEngine::new(
            name,
            place,
            store,
            Origin::Git(self.git.clone()),
            author,
            sync,
        ))
    }

    /// Its databases by name, deleted ones too.
    fn kept_names(&self) -> Result<Vec<String>> {
        Ok(summaries_in(&self.stores()?, &*self.driver)?
            .into_iter()
            .map(|summary| summary.name)
            .collect())
    }
}

impl Repository for GitRepository {
    fn databases(
        &self,
        include_deleted: bool,
    ) -> Result<impl Iterator<Item = Result<DatabaseSummary>>> {
        let kept = summaries_in(&self.stores()?, &*self.driver)?;
        let names: Vec<String> = kept.iter().map(|summary| summary.name.clone()).collect();
        let mut found: Vec<Result<DatabaseSummary>> = kept
            .into_iter()
            .filter(|summary| include_deleted || !summary.deleted)
            .map(Ok)
            .collect();
        // Asking the remote may fail (offline): the databases kept here are listed all the same
        match shared_databases(&*self.git) {
            Ok(shared) => found.extend(
                shared
                    .into_iter()
                    .filter(|name| !names.contains(name))
                    .map(|name| Ok(DatabaseSummary::shared(name))),
            ),
            Err(e) => found.push(Err(e.into())),
        }
        Ok(found.into_iter())
    }

    fn open_database(&self, name: &str, sync: SyncControl) -> Result<Database> {
        let (folder, kept) = self.folder(name)?;
        let name_owned = name.to_owned();
        if !kept && !shared_databases(&*self.git)?.contains(&name_owned) {
            return Err(Error::DatabaseNotFound(name_owned));
        }
        Ok(Database::on(self.open_at(&folder, name, sync)?))
    }

    fn set_default(&self, name: &str) -> Result<()> {
        if !self.folder(name)?.1 {
            return Err(Error::DatabaseNotFound(name.to_owned()));
        }
        let stores = self.stores()?;
        std::fs::create_dir_all(&stores)?;
        std::fs::write(stores.join(DEFAULT_FILE), name)?;
        Ok(())
    }

    fn show_default(&self) -> Result<Option<String>> {
        default_of(&*self.git)
    }

    fn clear_default(&self) -> Result<()> {
        clear_default_of(&*self.git)
    }

    fn create_database(
        &self,
        name: &str,
        schema: Option<&SchemaChange>,
        sync: SyncControl,
    ) -> Result<Database> {
        super::check_database_name(name)?;
        let (folder, kept) = self.folder(name)?;
        if kept {
            return Err(Error::DatabaseExists(name.to_owned()));
        }
        let database = Database::on(self.open_at(&folder, name, sync)?);
        let refused = schema.and_then(|change| database.schema().update(change).err());
        if let Some(refused) = refused {
            // Nothing is created then: the folder made for it goes, once its file is closed
            drop(database);
            std::fs::remove_dir_all(&folder)?;
            return Err(refused);
        }
        Ok(database)
    }

    fn sync_with(
        &self,
        options: &SyncOptions,
    ) -> Result<impl Iterator<Item = (String, Result<Option<SyncReport>>)> + use<'_>> {
        let mut names = self.kept_names()?;
        names.extend(shared_databases(&*self.git)?);
        names.sort();
        names.dedup();
        let options = options.clone();
        Ok(names.into_iter().map(move |name| {
            let report = self
                .folder(&name)
                .and_then(|(folder, _)| self.open_at(&folder, &name, SyncControl::Managed))
                .and_then(|db| db.sync_with(&options));
            (name, report)
        }))
    }

    fn status(&self) -> Result<impl Iterator<Item = Result<DatabaseStatus>>> {
        let names = self.kept_names()?;
        Ok(names.into_iter().map(move |name| {
            self.folder(&name)
                .and_then(|(folder, _)| self.open_at(&folder, &name, SyncControl::Manual))
                .and_then(|db| db.status())
        }))
    }

    fn check(&self, name: &str) -> Result<HealthReport> {
        let (folder, kept) = self.folder(name)?;
        if !kept {
            return Err(Error::DatabaseNotFound(name.to_owned()));
        }
        let place = StoragePlace::new(self.driver.clone(), database_in(&folder));
        Ok(check_health(Some(name.to_owned()), &place))
    }

    fn check_all(&self) -> Result<impl Iterator<Item = HealthReport>> {
        let mut kept: Vec<(Option<String>, StoragePlace)> = databases_in(&self.stores()?)?
            .into_iter()
            .map(|database| {
                let place = StoragePlace::new(self.driver.clone(), database);
                (place.meta(NAME), place)
            })
            .collect();
        kept.sort_by(|(a, _), (b, _)| (a.is_none(), a).cmp(&(b.is_none(), b)));
        Ok(kept
            .into_iter()
            .map(|(name, place)| check_health(name, &place)))
    }
}

#[cfg(test)]
mod repository_tests;
#[cfg(test)]
mod tests;
