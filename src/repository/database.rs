//! [`LoroSqliteDatabase`]: a database's copy in one repository, Loro documents indexed in SQLite, and the handles on
//! its items, schema and events.

use std::cell::{Cell, RefCell};

use super::memory::DefaultName;
use super::{
    Database, DatabaseInfo, DatabaseStatus, EventCount, Events, Items, Schema, SyncOptions,
};
use crate::change::ChangeTarget;
use crate::store::{DatabaseSettings, Store};
use crate::sync::git::{GitConfig, GitHandle, database_transport, synced_remote};
use crate::sync::{MemoryTransport, RemoteHandle, Transport};
use crate::{
    Author, Change, Direction, Edge, Error, Event, EventQuery, History, Item, ItemId, Kind, Query,
    Result, SchemaChange, SchemaDescription, SchemaVersion, Settings, SyncMode, SyncReport,
    SyncSchedule, VersionId, Width,
};

/// A database's copy in one repository: its items as Loro documents, indexed in SQLite with full-text search (design
/// §2.4). Both repositories hand it out; only where it is kept and how it syncs differ.
///
/// Every method takes `&self`, and syncs first when a sync is due by the database's schedule; one with writes no sync
/// pushed yet pushes them when the database is dropped. Several processes may open the same database: a write is one
/// transaction, and waits up to 5 seconds for another process's.
#[derive(Debug)]
pub struct LoroSqliteDatabase {
    name: String,
    store: RefCell<Store>,
    origin: Origin,
    /// Who it writes as, whole: its writes record as much of it as its author mode says.
    author: Option<Author>,
    /// Whether it found nothing to sync with (a clone without the remote): a due sync doesn't ask again while the
    /// handle lives, so a call costs no git.
    no_remote: Cell<bool>,
}

/// Where a database syncs from: what its repository makes a transport of.
#[derive(Debug, Clone)]
pub(crate) enum Origin {
    /// A git clone's remote, as the clone's configuration names it.
    Git(GitHandle),
    /// The memory its repository's replicas share, and the repository's default database.
    Memory {
        remote: RemoteHandle,
        default: DefaultName,
    },
}

impl Origin {
    /// The transport the database `name` syncs through, its commits by `author` with `message`; or the name of the
    /// remote the clone lacks.
    pub(crate) fn transport(
        &self,
        name: &str,
        author: Option<&Author>,
        message: Option<&str>,
    ) -> Result<std::result::Result<Box<dyn Transport + Send>, String>> {
        match self {
            Self::Git(git) => {
                let config = GitConfig::read(&**git)?;
                Ok(
                    match database_transport(Box::new(git.clone()), &config, name)? {
                        Ok(mut transport) => {
                            if let Some(author) = author {
                                transport = transport.authored_by(author.clone());
                            }
                            if let Some(message) = message {
                                transport = transport.with_message(message);
                            }
                            Ok(Box::new(transport))
                        }
                        Err(remote) => Err(remote),
                    },
                )
            }
            Self::Memory { remote, .. } => {
                Ok(Ok(Box::new(MemoryTransport::new(remote.clone(), name))))
            }
        }
    }

    /// Whether the database `name` has something to sync with.
    fn has_remote(&self, name: &str) -> Result<bool> {
        Ok(match self {
            Self::Git(git) => synced_remote(&GitConfig::read(&**git)?, name).is_ok(),
            Self::Memory { .. } => true,
        })
    }

    /// Clears the repository's default when it names the database `name`, which is deleted.
    fn forget_default(&self, name: &str) -> Result<()> {
        match self {
            Self::Git(git) => super::git::forget_default(&**git, name),
            Self::Memory { default, .. } => {
                super::memory::forget_default(default, name);
                Ok(())
            }
        }
    }
}

impl LoroSqliteDatabase {
    /// The database `name` kept in `store`, writing as `author` as its author mode says.
    pub(crate) fn new(name: &str, store: Store, origin: Origin, author: Option<Author>) -> Self {
        Self {
            name: name.to_owned(),
            store: RefCell::new(store),
            origin,
            author,
            no_remote: Cell::new(false),
        }
    }

    /// Its name in its repository.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// What [`Repository::databases`](super::Repository::databases) lists of it.
    pub(crate) fn store_summary(&self) -> Result<Option<crate::DatabaseSummary>> {
        self.store.borrow().summary()
    }

    /// The sync its schedule says is due, made first by every method; `immediate` for a write no sync pushed yet.
    fn sync_due(&self, immediate: bool) -> Result<Option<SyncReport>> {
        self.sync_due_with(immediate, None)
    }

    /// [`LoroSqliteDatabase::sync_due`], what it pushes with `message`. Its settings are read first, as another process
    /// may have changed them: a manual database is only brought in line with its record.
    fn sync_due_with(&self, immediate: bool, message: Option<&str>) -> Result<Option<SyncReport>> {
        let mut store = self.store.borrow_mut();
        let settings = self.settle(&mut store)?;
        store.sync_due_through(&settings.policy, immediate, |store| {
            if self.no_remote.get() || settings.sync == SyncMode::Manual {
                return Ok(None);
            }
            let transport = self.origin.transport(&self.name, store.author(), message)?;
            self.no_remote.set(transport.is_err());
            Ok(transport.ok())
        })
    }

    /// The database's settings, its writes from now on recording as much of its author as they say.
    fn settle(&self, store: &mut Store) -> Result<DatabaseSettings> {
        let settings = store.settings()?;
        if let Some(author) = &self.author {
            store.set_author(settings.author_mode.of(author));
        }
        Ok(settings)
    }

    /// The store, after the sync that is due.
    fn store(&self) -> Result<std::cell::RefMut<'_, Store>> {
        self.sync_due(false)?;
        Ok(self.store.borrow_mut())
    }

    /// The item `id`, which must be there.
    fn item(&self, id: ItemId) -> Result<Item> {
        self.store.borrow().get(id)?.ok_or(Error::ItemNotFound(id))
    }

    /// Writes one change to each of `ids`, `change` made for each, in one transaction.
    fn write_each(&self, ids: &[ItemId], change: impl Fn(ItemId) -> Change) -> Result<()> {
        self.store()?.put_all(ids.iter().map(|id| change(*id)))?;
        Ok(())
    }
}

/// Pushes what no sync pushed yet, when its schedule allows; a failure is recorded in the schedule, never raised.
impl Drop for LoroSqliteDatabase {
    fn drop(&mut self) {
        let _ = self.sync_due(true);
    }
}

impl Database for LoroSqliteDatabase {
    fn show(&self) -> Result<DatabaseInfo> {
        let status = self.status()?;
        let store = self.store.borrow();
        let settings = store.settings()?;
        Ok(DatabaseInfo {
            // A database it opened has its name in its store: its summary is there
            summary: store
                .summary()?
                .unwrap_or_else(|| crate::DatabaseSummary::shared(self.name.clone())),
            replica: store.replica(),
            schema_version: store.schema_version().cloned(),
            sync: settings.sync,
            policy: settings.policy,
            author_mode: settings.author_mode,
            status,
        })
    }

    fn update(&self, settings: &Settings) -> Result<DatabaseInfo> {
        {
            let mut store = self.store()?;
            store.update_settings(settings)?;
            self.settle(&mut store)?;
        }
        self.show()
    }

    fn delete(&self) -> Result<usize> {
        let deleted = self.store()?.delete_database(&self.name)?;
        self.origin.forget_default(&self.name)?;
        Ok(deleted)
    }

    fn restore(&self) -> Result<usize> {
        self.store()?.restore_database(&self.name)
    }

    fn with_author(mut self, author: Author) -> Self {
        // Its store writes as it from the next call, which reads the author mode first
        self.author = Some(author);
        self
    }

    fn sync(&self, options: &SyncOptions) -> Result<SyncReport> {
        if options.if_due {
            return Ok(self
                .sync_due_with(true, options.message.as_deref())?
                .unwrap_or_default());
        }
        let mut store = self.store.borrow_mut();
        let transport =
            self.origin
                .transport(&self.name, store.author(), options.message.as_deref())?;
        self.no_remote.set(transport.is_err());
        let mut transport = transport.map_err(|remote| Error::NoRemote {
            database: self.name.clone(),
            remote,
        })?;
        store.sync(&mut *transport)
    }

    fn status(&self) -> Result<DatabaseStatus> {
        let synced = self.origin.has_remote(&self.name)?;
        let store = self.store.borrow();
        let settings = store.settings()?;
        let schedule = match (synced, settings.sync) {
            (false, _) => SyncSchedule::Never,
            (true, SyncMode::Manual) => SyncSchedule::WhenAsked,
            (true, SyncMode::Scheduled) => SyncSchedule::WhenDue,
        };
        Ok(DatabaseStatus {
            name: self.name.clone(),
            schedule,
            // When it is next due only when it syncs on its own
            status: store.sync_status_under(
                (schedule == SyncSchedule::WhenDue).then_some(&settings.policy),
            )?,
        })
    }

    fn items(&self) -> impl Items + '_ {
        DatabaseItems(self)
    }

    fn schema(&self) -> impl Schema + '_ {
        DatabaseSchema(self)
    }

    fn events(&self) -> impl Events + '_ {
        DatabaseEvents(self)
    }
}

/// [`Database::items`].
struct DatabaseItems<'a>(&'a LoroSqliteDatabase);

impl Items for DatabaseItems<'_> {
    fn list(&self, query: &Query) -> Result<impl Iterator<Item = Result<Item>>> {
        let ids = self.0.store()?.query(query)?;
        let db = self.0;
        // An ID the index gives has its document: a missing one was set aside since
        Ok(ids
            .into_iter()
            .filter_map(move |id| db.store.borrow().get(id).transpose()))
    }

    fn search(&self, text: &str) -> Result<impl Iterator<Item = Result<Item>>> {
        let ids = self.0.store()?.search(text)?;
        let db = self.0;
        Ok(ids
            .into_iter()
            .filter_map(move |id| db.store.borrow().get(id).transpose()))
    }

    fn show(&self, ids: &[ItemId]) -> Result<impl Iterator<Item = Result<Item>>> {
        self.0.sync_due(false)?;
        let db = self.0;
        Ok(ids.iter().map(move |id| db.item(*id)))
    }

    fn links(&self, id: ItemId, rel: Option<&str>, direction: Direction) -> Result<Vec<Edge>> {
        self.0.store()?.links_of(id, rel, direction)
    }

    fn history(&self, id: ItemId) -> Result<History> {
        self.0.store()?.history(id)?.ok_or(Error::ItemNotFound(id))
    }

    fn create(&self, kind: &Kind, change: &Change) -> Result<ItemId> {
        self.0
            .store()?
            .put(change.targeting(ChangeTarget::Create(kind.clone())))
    }

    fn update(&self, id: ItemId, change: &Change) -> Result<()> {
        self.0
            .store()?
            .put(change.targeting(ChangeTarget::Update(id)))?;
        Ok(())
    }

    fn delete(&self, ids: &[ItemId], message: Option<&str>) -> Result<()> {
        self.0
            .write_each(ids, |id| with_message(Change::update(id).delete(), message))
    }

    fn restore(&self, ids: &[ItemId], message: Option<&str>) -> Result<()> {
        self.0.write_each(ids, |id| {
            with_message(Change::update(id).restore(), message)
        })
    }

    fn import(&self, changes: &mut dyn std::io::Read) -> Result<Vec<ItemId>> {
        use std::io::BufRead;
        let mut parsed = Vec::new();
        // Every line read and checked before anything is written
        for (n, line) in std::io::BufReader::new(changes).lines().enumerate() {
            let line = line?;
            if line.trim().is_empty() {
                continue;
            }
            parsed.push(Change::from_json_at(&line, Some(n + 1))?);
        }
        self.0.store()?.put_all(parsed)
    }

    fn trim(&self, id: ItemId) -> Result<()> {
        let mut store = self.0.store()?;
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

/// [`Database::schema`].
struct DatabaseSchema<'a>(&'a LoroSqliteDatabase);

impl Schema for DatabaseSchema<'_> {
    fn list(&self) -> Result<impl Iterator<Item = Result<SchemaVersion>>> {
        Ok(self.0.store()?.schema_versions()?.into_iter().map(Ok))
    }

    fn show(&self, version: Option<&VersionId>) -> Result<SchemaDescription> {
        self.0.store()?.schema_description(version)
    }

    fn update(&self, change: &SchemaChange) -> Result<VersionId> {
        self.0.store()?.set_schema(change)
    }
}

/// [`Database::events`].
struct DatabaseEvents<'a>(&'a LoroSqliteDatabase);

impl Events for DatabaseEvents<'_> {
    fn list(&self, query: &EventQuery) -> Result<impl Iterator<Item = Result<(ItemId, Event)>>> {
        Ok(self.0.store()?.events(query)?.into_iter().map(Ok))
    }

    fn count(&self, query: &EventQuery, width: Width) -> Result<Vec<EventCount>> {
        let width = width.as_millis();
        let store = self.0.store()?;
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
mod tests;
