//! [`StorageEngine`]: a database's copy in one repository, Loro documents indexed in SQLite.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use crate::changes::{Changes, Cursor, Since};

use super::memory::DefaultName;
use super::{DatabaseInfo, DatabaseStatus, SyncControl, SyncOptions};
use crate::page::page_of;
use crate::schema::Schema as KindsAtVersion;
use crate::store::{DatabaseSettings, Store};
use crate::sync::git::{
    GitConfig, GitHandle, GitRepository as GitReader, database_transport, synced_remote,
};
use crate::sync::{
    CommitSnapshot, MemoryRemote, MemoryTransport, PastState, RemoteHandle, SyncLimits, Transport,
};
use crate::{
    Author, Change, Clash, ClashQuery, DatabaseRevision, Error, Item, ItemId, LogQuery, Page,
    Position, Query, Result, RevertReport, Revision, Settings, SyncMode, SyncReport, SyncSchedule,
    VersionId,
};

/// What a [`Database`](super::Database) runs on: its items as Loro documents, indexed in SQLite with full-text search
/// (design §2.4), and the sync its schedule says is due. No public type names it (ADR-014).
#[derive(Debug)]
pub(crate) struct StorageEngine {
    name: String,
    /// Where its store is: a file, or one of SQLite's `file:` URIs in memory.
    location: PathBuf,
    store: RefCell<Store>,
    origin: Origin,
    /// Who it writes as, whole: its writes record as much of it as its author mode says.
    author: Option<Author>,
    /// Whether it found nothing to sync with (a clone without the remote): a due sync doesn't ask again while the
    /// handle lives, so a call costs no git.
    no_remote: Cell<bool>,
    /// Who decides when this handle syncs.
    control: SyncControl,
    /// How many batches run on it, each inside the one before: it doesn't sync by itself during one.
    batches: Cell<usize>,
}

/// One batch running on a database, over when it is dropped, also by a panic.
struct RunningBatch<'a>(&'a Cell<usize>);

impl<'a> RunningBatch<'a> {
    fn start(batches: &'a Cell<usize>) -> Self {
        batches.set(batches.get() + 1);
        Self(batches)
    }
}

impl Drop for RunningBatch<'_> {
    fn drop(&mut self) {
        self.0.set(self.0.get() - 1);
    }
}

/// The refusal of a revision no sync brought in.
fn unknown_revision(rev: &str) -> crate::TransportError {
    crate::TransportError::Revision {
        rev: rev.to_owned(),
        reason: crate::RevisionRefusal::Unknown,
    }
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
            Self::Memory { remote, .. } => Ok(Ok(Box::new(
                MemoryTransport::new(remote.clone(), name)
                    .authored_by(author.cloned())
                    .with_message(message),
            ))),
        }
    }

    /// The database `name`'s syncs, newest first, at most `limit` of them: none before its first. Only those before the
    /// sync `after`, when it's given.
    fn log(&self, name: &str, limit: usize, after: Option<&str>) -> Result<Vec<DatabaseRevision>> {
        match self {
            Self::Git(git) => {
                let reader = GitReader::last_sync_of_with_git(Box::new(git.clone()), name)?;
                match (reader.database(name)?, after) {
                    (Some(database), after) => Ok(reader.log(&database, limit, after)?),
                    (None, None) => Ok(Vec::new()),
                    (None, Some(rev)) => Err(unknown_revision(rev).into()),
                }
            }
            Self::Memory { remote, .. } => Ok(lock(remote).log(name, limit, after)?),
        }
    }

    /// The commit `rev` names in the database `name`'s history, and every document as it left them, unchecked.
    fn documents_at(&self, name: &str, rev: &str) -> Result<CommitSnapshot> {
        match self {
            Self::Git(git) => {
                let reader = GitReader::last_sync_of_with_git(Box::new(git.clone()), name)?;
                let database = reader
                    .database(name)?
                    .ok_or_else(|| unknown_revision(rev))?;
                let at = reader.database_at(&database, rev)?;
                Ok(CommitSnapshot {
                    documents: reader.documents(&at)?,
                    commit: at.commit().to_owned(),
                })
            }
            Self::Memory { remote, .. } => Ok(lock(remote).documents_at(name, rev)?),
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

/// The remote, whole: a replica that panicked mid-sync left it so, every push landing under one lock.
fn lock(remote: &RemoteHandle) -> std::sync::MutexGuard<'_, MemoryRemote> {
    remote.lock().unwrap_or_else(PoisonError::into_inner)
}

impl StorageEngine {
    /// The database `name` kept in `store`, which opened at `location`, writing as `author` as its author mode says.
    pub(crate) fn new(
        name: &str,
        location: PathBuf,
        store: Store,
        origin: Origin,
        author: Option<Author>,
    ) -> Self {
        Self {
            name: name.to_owned(),
            location,
            store: RefCell::new(store),
            origin,
            author,
            no_remote: Cell::new(false),
            control: SyncControl::Managed,
            batches: Cell::new(0),
        }
    }

    /// The database, its handle syncing as `control` says.
    pub(crate) fn controlled_by(mut self, control: SyncControl) -> Self {
        self.control = control;
        self
    }

    /// The database as the documents `documents` hold it, synced into a store of its own in memory, read-only: each
    /// document checked as any sync checks what it pulls (design §5). Also the documents it refused.
    fn past(&self, documents: Vec<(ItemId, Vec<u8>)>) -> Result<(Self, Vec<crate::RefusedItem>)> {
        let remote: RemoteHandle =
            Arc::new(Mutex::new(MemoryRemote::holding(&self.name, documents)));
        let location = PathBuf::from(super::memory::memory_uri());
        let mut store =
            Store::open_named_database(&location, &self.name, KindsAtVersion::stored())?
                .without_rules();
        // Every document at once, each checked (its size, its header, that it is the item it's stored as): the clone
        // holds them all already, as the past state read them before (design §5)
        let limits = SyncLimits {
            pull_bytes: usize::MAX,
            ..SyncLimits::default()
        };
        let mut transport = MemoryTransport::new(remote.clone(), &self.name);
        let refused = store.sync_with(&mut transport, limits)?.refused;
        // It syncs only when asked, and then refuses: the past is read
        store.update_settings(&Settings::new().sync(SyncMode::Manual))?;
        let origin = Origin::Memory {
            remote,
            default: DefaultName::default(),
        };
        Ok((
            Self::new(&self.name, location, store.into_read_only(), origin, None),
            refused,
        ))
    }

    /// The database as it was at `revision`, a database revision, and the documents it refused; also the commit it
    /// names.
    fn past_at(&self, revision: &Revision) -> Result<(Self, Vec<crate::RefusedItem>, String)> {
        let Revision::Database(rev) = revision else {
            return Err(Error::InvalidArgument(format!(
                "{revision} is an item's revision: a database goes back to a sync's ID or a tag"
            )));
        };
        let snapshot = self.origin.documents_at(&self.name, rev)?;
        let (past, refused) = self.past(snapshot.documents)?;
        Ok((past, refused, snapshot.commit))
    }

    /// Every item as it was at `revision`, a database revision: what a revert sets items back to.
    fn past_state(&self, revision: &Revision) -> Result<PastState> {
        let (past, refused, commit) = self.past_at(revision)?;
        let store = past.store.borrow();
        store.past_state(&commit, refused)
    }

    pub(super) fn name(&self) -> &str {
        &self.name
    }

    /// What [`Repository::databases`](super::Repository::databases) lists of it.
    pub(crate) fn store_summary(&self) -> Result<Option<crate::DatabaseSummary>> {
        self.store.borrow().summary()
    }

    /// The sync its schedule says is due, made first by every method; `immediate` for a write no sync pushed yet. One
    /// that fails is recorded in the schedule, not returned. Its settings are read first, as another process may have
    /// changed them: a manual database, or handle, is only brought in line with its record.
    fn sync_due(&self, immediate: bool) -> Result<()> {
        let mut store = self.store.borrow_mut();
        let settings = self.settle(&mut store)?;
        // Nothing to sync with, or synced only when asked: the schedule isn't read at all
        let syncs =
            self.syncs_itself() && !self.no_remote.get() && settings.sync != SyncMode::Manual;
        let transport = syncs.then_some(|store: &Store| self.transport(store, None));
        store.sync_due_through(&settings.policy, immediate, transport)?;
        Ok(())
    }

    /// Whether its methods sync when a sync is due, as far as the handle has a say: not a manual one, nor any in a
    /// batch.
    fn syncs_itself(&self) -> bool {
        self.control == SyncControl::Managed && self.batches.get() == 0
    }

    /// What it syncs through, its commits with `message`; `None` when there is nothing to sync with.
    fn transport(
        &self,
        store: &Store,
        message: Option<&str>,
    ) -> Result<Option<Box<dyn Transport + Send>>> {
        let transport = self.origin.transport(&self.name, store.author(), message)?;
        self.no_remote.set(transport.is_err());
        Ok(transport.ok())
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
    pub(super) fn store(&self) -> Result<std::cell::RefMut<'_, Store>> {
        self.sync_due(false)?;
        Ok(self.store.borrow_mut())
    }

    /// The sync its schedule says is due, as every method makes first: for a feed between its waits.
    pub(super) fn sync_due_now(&self) -> Result<()> {
        self.sync_due(false)?;
        Ok(())
    }

    /// When its next sync is due, by its schedule: `None` for a database, or a handle, that syncs only when asked, or
    /// that has nothing to sync with.
    pub(super) fn next_due(&self) -> Result<Option<i64>> {
        if !self.syncs_itself() {
            return Ok(None);
        }
        let status = self.status()?;
        Ok(status
            .status
            .next_due
            .filter(|_| status.schedule == SyncSchedule::WhenDue))
    }

    /// Reads the time from `clock` from now on: its schedule, its waits and its commits.
    #[cfg(test)]
    pub(crate) fn set_clock(&self, clock: Arc<dyn crate::clock::Clock>) {
        self.store.borrow_mut().set_clock(clock);
    }

    /// The time by its store's clock, in milliseconds since the Unix epoch.
    pub(super) fn now(&self) -> i64 {
        self.store.borrow().now_millis()
    }

    /// The items changed after `after`, waiting up to `wait` for one, for another process's write, or until syncing no
    /// longer fails with `failure` (works, when none).
    pub(super) fn changes_after(
        &self,
        after: Cursor,
        wait: Duration,
        failure: Option<&str>,
    ) -> Result<Changes> {
        self.store
            .borrow_mut()
            .changes_until(Since::After(after), wait, failure, None)
    }

    /// The item `id` as it is now, the tombstone included; `None` when it isn't there.
    pub(super) fn item_now(&self, id: ItemId) -> Result<Option<Item>> {
        read_item(&self.store.borrow(), id)
    }

    /// The page's items. An ID the index gives has its document: a missing one was set aside since, and is left out.
    pub(super) fn items_of(&self, ids: Page<ItemId>) -> Result<Page<Item>> {
        let entries = ids
            .entries
            .into_iter()
            .filter_map(|id| self.item_now(id).transpose())
            .collect::<Result<_>>()?;
        Ok(Page {
            entries,
            next: ids.next,
        })
    }

    /// Every item it holds, deleted ones left out, their unsettled clashes, and the cursor taken before they were read:
    /// what changes while they are read comes after it.
    pub(super) fn every_item(&self) -> Result<(Cursor, Vec<Item>, Vec<Clash>)> {
        let store = self.store.borrow();
        let cursor = store.cursor()?;
        let mut items = Vec::new();
        for id in store.list(&Query::all())? {
            items.extend(read_item(&store, id)?);
        }
        let clashes = store.clashes(&ClashQuery::new())?.entries;
        Ok((cursor, items, clashes))
    }

    /// The item `id`, which must be there.
    pub(super) fn item(&self, id: ItemId) -> Result<Item> {
        read_item(&self.store.borrow(), id)?.ok_or(Error::ItemNotFound(id))
    }

    /// Writes one change to each of `ids`, `change` made for each, in one transaction.
    pub(super) fn write_each(
        &self,
        ids: &[ItemId],
        change: impl Fn(ItemId) -> Change,
    ) -> Result<()> {
        self.store()?.put_all(ids.iter().map(|id| change(*id)))?;
        Ok(())
    }
}

/// The item `id` as every read gives it: its document, read at the store's version, and its derived fields from the
/// index (ADR-006); `None` for an item the store doesn't have.
fn read_item(store: &Store, id: ItemId) -> Result<Option<Item>> {
    store
        .get(id)?
        .map(|item| Ok(item.with_derived(store.derived(id)?)))
        .transpose()
}

/// Pushes what no sync pushed yet, when its schedule allows; a failure is recorded in the schedule, never raised.
impl Drop for StorageEngine {
    fn drop(&mut self) {
        let _ = self.sync_due(true);
    }
}

impl StorageEngine {
    pub(super) fn show(&self) -> Result<DatabaseInfo> {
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
            unreadable_schema_versions: store.unreadable_schema_versions()?,
            sync: settings.sync,
            policy: settings.policy,
            author_mode: settings.author_mode,
            status,
        })
    }

    pub(super) fn update(&self, settings: &Settings) -> Result<DatabaseInfo> {
        {
            // A setting is this replica's own, applied before any sync: a database set to manual syncs no more
            let mut store = self.store.borrow_mut();
            store.update_settings(settings)?;
            self.settle(&mut store)?;
        }
        self.show()
    }

    pub(super) fn delete(&self) -> Result<usize> {
        let deleted = self.store()?.delete_database(&self.name)?;
        self.origin.forget_default(&self.name)?;
        Ok(deleted)
    }

    pub(super) fn restore(&self) -> Result<usize> {
        self.store()?.restore_database(&self.name)
    }

    pub(super) fn revert(&self, to: &Revision, ids: Option<&[ItemId]>) -> Result<RevertReport> {
        let past = self.past_state(to)?;
        self.store()?.revert_to(&past, ids)
    }

    pub(super) fn at(&self, revision: &Revision) -> Result<Self> {
        Ok(self.past_at(revision)?.0)
    }

    pub(super) fn at_schema(&self, version: &VersionId) -> Result<Self> {
        let read_only = self.store.borrow().is_read_only();
        let mut store =
            Store::open_database(&self.location, KindsAtVersion::stored_at(version.clone()))?;
        if read_only {
            store = store.into_read_only();
        }
        Ok(Self::new(
            &self.name,
            self.location.clone(),
            store,
            self.origin.clone(),
            self.author.clone(),
        )
        .controlled_by(self.control))
    }

    pub(super) fn log(&self, query: &LogQuery) -> Result<Page<DatabaseRevision>> {
        let after = query.after.as_ref().map(Position::in_log).transpose()?;
        let (entries, more) = page_of(query.limit, |limit| {
            let limit = limit.map_or(usize::MAX, |n| usize::try_from(n).unwrap_or(usize::MAX));
            self.origin.log(&self.name, limit, after)
        })?;
        let next = entries
            .last()
            .filter(|_| more)
            .map(|last| Position::of_sync(&last.id));
        Ok(Page { entries, next })
    }

    pub(super) fn with_author(mut self, author: Author) -> Self {
        // Its store writes as it from the next call, which reads the author mode first
        self.author = Some(author);
        self
    }

    pub(super) fn batch<T, E: From<Error>>(
        &self,
        work: impl FnOnce() -> std::result::Result<T, E>,
    ) -> std::result::Result<T, E> {
        let running = RunningBatch::start(&self.batches);
        let done = work();
        drop(running);
        let synced = self.sync_due(false);
        // What the work failed with says more than what came after it
        let value = done?;
        synced?;
        Ok(value)
    }

    pub(super) fn sync_with(&self, options: &SyncOptions) -> Result<Option<SyncReport>> {
        let mut store = self.store.borrow_mut();
        if !options.now {
            store.writable()?;
            let settings = self.settle(&mut store)?;
            let transport = |store: &Store| self.transport(store, options.message.as_deref());
            let synced = store.sync_due_through(&settings.policy, true, Some(transport))?;
            return Ok(synced.transpose()?);
        }
        let transport =
            self.origin
                .transport(&self.name, store.author(), options.message.as_deref())?;
        self.no_remote.set(transport.is_err());
        let mut transport = transport.map_err(|remote| Error::NoRemote {
            database: self.name.clone(),
            remote,
        })?;
        Ok(Some(store.sync(&mut *transport)?))
    }

    pub(super) fn status(&self) -> Result<DatabaseStatus> {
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
}

#[cfg(test)]
mod tests;
