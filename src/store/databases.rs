//! A clone's databases, by name (design §3.6): what the `sidedb` command lists, deletes and restores. These read and
//! write a store without its application's schema, so they never touch its index beyond taking set-aside items out:
//! the application's store does the rest when it next opens, syncs or looks for changes.

use std::path::Path;

use loro::LoroDoc;
use rusqlite::{Connection, Transaction, TransactionBehavior};

use super::deletion::{self, DeletionRecord};
use super::{Committer, Store, database_in, db};
use crate::clock::{Clock, SystemClock};
use crate::{
    Author, Error, ItemId, Result, Schema, SchemaChange, SyncPolicy, SyncReport, SyncStatus,
    Transport, VersionId,
};

/// The name an application opened its store with, in `meta`.
pub(crate) const NAME: &str = "name";

/// A database of a clone, as `sidedb listdbs` lists it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[non_exhaustive]
pub struct DatabaseSummary {
    /// The name its application opens it by ([`Store::open_in_repository`](crate::Store::open_in_repository)).
    pub name: String,
    /// How many items it holds; for a restored database, the items the application's store brings back when it next
    /// opens.
    pub items: usize,
    /// Whether it is deleted: a deletion is in force, and it holds no items.
    pub deleted: bool,
    /// How many items a restore would bring back.
    pub restorable: usize,
    /// Whether the repository keeps a copy: `false` for one its remote shares that it hasn't synced yet, which holds
    /// no items until it does.
    pub kept: bool,
}

impl DatabaseSummary {
    /// A database the remote shares, which the repository hasn't synced yet.
    pub(crate) fn shared(name: String) -> Self {
        Self {
            name,
            items: 0,
            deleted: false,
            restorable: 0,
            kept: false,
        }
    }
}

/// The databases in `folder`, the clone's folder of stores, by name: a store that records no name (opened with
/// [`Store::open`](crate::Store::open)), or that isn't one this sidedb reads, isn't listed. A missing folder holds
/// none.
pub(crate) fn summaries_in(folder: &Path) -> Result<Vec<DatabaseSummary>> {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return Ok(Vec::new());
    };
    let mut found = Vec::new();
    for entry in entries {
        let database = database_in(&entry?.path());
        if !database.is_file() {
            continue;
        }
        if let Ok(Some(summary)) = summary_of(&database) {
            found.push(summary);
        }
    }
    found.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(found)
}

fn summary_of(database: &Path) -> Result<Option<DatabaseSummary>> {
    summary_in(&db::open_read_only(database)?)
}

/// The summary of the database `conn` holds; `None` for one that records no name.
pub(crate) fn summary_in(conn: &Connection) -> Result<Option<DatabaseSummary>> {
    let Some(name) = db::meta(conn, NAME)? else {
        return Ok(None);
    };
    let record = DeletionRecord::read(conn)?;
    let set_aside = record.set_aside();
    let coming_back = db::set_aside_versions(conn)?
        .iter()
        .filter(|(id, _)| *id != ItemId::DATABASE && !set_aside.contains(id))
        .count();
    let items = db::item_count(conn)? + coming_back;
    Ok(Some(DatabaseSummary {
        name,
        items,
        deleted: record.deleted() && items == 0,
        restorable: record.restorable(),
        kept: true,
    }))
}

impl Store {
    /// Deletes the database this store holds, which its record names `name` (design §3.6); how many items it set
    /// aside. The store sets them aside from its index at once.
    pub(crate) fn delete_database(&mut self, name: &str) -> Result<usize> {
        self.writable()?;
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        let deleted = deletion::delete(&tx, self.committer())?
            .ok_or_else(|| Error::DatabaseDeleted(name.to_owned()))?;
        tx.commit()?;
        self.reconcile(crate::changes::ChangeSource::Write)?;
        Ok(deleted)
    }

    /// Restores the database this store holds, which its record names `name`; how many items come back, which the
    /// store brings back at once.
    pub(crate) fn restore_database(&mut self, name: &str) -> Result<usize> {
        self.writable()?;
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        let restored = deletion::restore(&tx, self.committer())?
            .ok_or_else(|| Error::DatabaseNotDeleted(name.to_owned()))?;
        tx.commit()?;
        self.reconcile(crate::changes::ChangeSource::Write)?;
        Ok(restored)
    }

    /// The summary of the database this store holds.
    pub(crate) fn summary(&self) -> Result<Option<DatabaseSummary>> {
        summary_in(&self.conn)
    }
}

/// How a clone syncs one of its databases, as its git config says.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SyncSchedule {
    /// When a sync is due, by [`SyncPolicy::default`]: as the `sidedb` command syncs it before and after each command.
    WhenDue,
    /// Only when asked (`sidedb sync`): `git config sidedb.<name>.sync manual`.
    WhenAsked,
    /// Never: the clone has nothing to sync it with, as `sidedb sync` says.
    Never,
}

/// A database's syncing, as `sidedb status` shows it: how the clone syncs it, and how syncing has gone, as the
/// database's file records it.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct DatabaseSyncStatus {
    pub schedule: SyncSchedule,
    /// Its `next_due` by [`SyncPolicy::default`] when the schedule is [`SyncSchedule::WhenDue`], `None` otherwise.
    pub status: SyncStatus,
}

/// How the database `name` keeps in `folder` syncs by `schedule`, and how syncing has gone: read, nothing synced.
pub(crate) fn sync_status_in(
    folder: &Path,
    name: &str,
    schedule: SyncSchedule,
) -> Result<DatabaseSyncStatus> {
    let store = open_read_only_named(folder, name)?;
    let policy = (schedule == SyncSchedule::WhenDue).then(SyncPolicy::default);
    Ok(DatabaseSyncStatus {
        schedule,
        status: store.sync_status_under(policy.as_ref())?,
    })
}

/// The database `name` keeps in `folder`, opened to write, without its application's schema.
fn open(folder: &Path, name: &str) -> Result<Connection> {
    let database = database_in(folder);
    if !database.is_file() {
        return Err(Error::DatabaseNotFound(name.to_owned()));
    }
    let mut conn = Connection::open(database)?;
    db::prepare(&mut conn)?;
    Ok(conn)
}

/// The store the database `name` keeps in `folder`, opened to read, without its application's schema.
pub(crate) fn open_read_only_named(folder: &Path, name: &str) -> Result<Store> {
    if !database_in(folder).is_file() {
        return Err(Error::DatabaseNotFound(name.to_owned()));
    }
    Store::open_read_only(folder)
}

/// Syncs the database `name` keeps in `folder` through `transport` now, without its application: documents are merged
/// and pushed, and the application's store indexes and derives what came in when it next opens, syncs or looks for
/// changes. A database the clone doesn't hold yet is taken from the transport, when it has one there.
pub(crate) fn sync_now(
    folder: &Path,
    name: &str,
    author: Option<&Author>,
    transport: &mut dyn Transport,
) -> Result<SyncReport> {
    if !database_in(folder).is_file() && transport.list()?.is_empty() {
        return Err(Error::DatabaseNotShared(name.to_owned()));
    }
    let mut store = merging(folder, name, author)?;
    store.sync(transport)
}

/// Syncs the database `name` keeps in `folder` through `transport` when a sync is due (the schedule every store on the
/// file shares, [`SyncPolicy::default`]'s); how syncing goes. Merged as [`sync_now`] merges.
pub(crate) fn sync_if_due(
    folder: &Path,
    name: &str,
    author: Option<&Author>,
    transport: impl Transport + Send + 'static,
) -> Result<SyncStatus> {
    if !database_in(folder).is_file() {
        return Err(Error::DatabaseNotFound(name.to_owned()));
    }
    let mut store = merging(folder, name, author)?;
    store.sync_through(transport, SyncPolicy::default())?;
    store.sync_if_due()
}

/// A commit by a peer of its own, as `author`, now.
fn committer<'a>(author: Option<&'a Author>, clock: &dyn Clock) -> Committer<'a> {
    Committer::now(LoroDoc::new().peer_id(), author, clock)
}

/// The store `name` keeps in `folder`, opened to merge without its application, writing as `author`.
fn merging(folder: &Path, name: &str, author: Option<&Author>) -> Result<Store> {
    let store = Store::open_named(folder, name, Schema::stored())?;
    Ok(match author {
        Some(author) => store.with_author(author.clone()),
        None => store,
    })
}

/// Deletes the database `name` keeps in `folder`, as `author`; how many items it set aside.
pub(crate) fn delete_in(folder: &Path, name: &str, author: Option<&Author>) -> Result<usize> {
    delete_with(folder, name, author, &SystemClock)
}

pub(crate) fn delete_with(
    folder: &Path,
    name: &str,
    author: Option<&Author>,
    clock: &dyn Clock,
) -> Result<usize> {
    let conn = open(folder, name)?;
    let tx = Transaction::new_unchecked(&conn, TransactionBehavior::Immediate)?;
    let deleted = deletion::delete(&tx, committer(author, clock))?
        .ok_or_else(|| Error::DatabaseDeleted(name.to_owned()))?;
    tx.commit()?;
    Ok(deleted)
}

/// Restores the database `name` keeps in `folder`, as `author`; how many items come back.
pub(crate) fn restore_in(folder: &Path, name: &str, author: Option<&Author>) -> Result<usize> {
    restore_with(folder, name, author, &SystemClock)
}

pub(crate) fn restore_with(
    folder: &Path,
    name: &str,
    author: Option<&Author>,
    clock: &dyn Clock,
) -> Result<usize> {
    let conn = open(folder, name)?;
    let tx = Transaction::new_unchecked(&conn, TransactionBehavior::Immediate)?;
    let restored = deletion::restore(&tx, committer(author, clock))?
        .ok_or_else(|| Error::DatabaseNotDeleted(name.to_owned()))?;
    tx.commit()?;
    Ok(restored)
}

/// Adds `change` to the schema of the database `name` keeps in `folder` (ADR-004), as `author`; the version it names.
pub(crate) fn set_schema_in(
    folder: &Path,
    name: &str,
    change: &SchemaChange,
    author: Option<&Author>,
) -> Result<VersionId> {
    set_schema_with(folder, name, change, author, &SystemClock)
}

pub(crate) fn set_schema_with(
    folder: &Path,
    name: &str,
    change: &SchemaChange,
    author: Option<&Author>,
    clock: &dyn Clock,
) -> Result<VersionId> {
    let conn = open(folder, name)?;
    let tx = Transaction::new_unchecked(&conn, TransactionBehavior::Immediate)?;
    let id = super::versions::set(&tx, committer(author, clock), change)?;
    tx.commit()?;
    Ok(id)
}

#[cfg(test)]
mod tests;
