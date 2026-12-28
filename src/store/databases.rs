//! A repository's databases, by name (design §3.6): their summaries, and a database's deletion and restore.

use std::path::{Path, PathBuf};

use super::deletion::{self, DeletionRecord};
use super::storage::{StorageDriver, StorageView};
use super::{Store, database_in};
use crate::{Error, ItemId, Result};

/// The name a database's file records, in `meta`.
pub(crate) const NAME: &str = "name";

/// A database of a repository, as [`Repository::databases`](crate::Repository::databases) lists it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[non_exhaustive]
pub struct DatabaseSummary {
    /// Its name.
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

/// The files of the databases in `folder`, the clone's folder of stores. A missing folder holds none.
pub(crate) fn databases_in(folder: &Path) -> Result<Vec<PathBuf>> {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return Ok(Vec::new());
    };
    let mut found = Vec::new();
    for entry in entries {
        let database = database_in(&entry?.path());
        if database.is_file() {
            found.push(database);
        }
    }
    Ok(found)
}

/// The databases in `folder`, by name: a store that records no name, or that isn't one this sidedb reads, isn't listed.
pub(crate) fn summaries_in(
    folder: &Path,
    driver: &dyn StorageDriver,
) -> Result<Vec<DatabaseSummary>> {
    let mut found = Vec::new();
    for database in databases_in(folder)? {
        let summary = driver
            .open_read_only(&database)
            .and_then(|storage| summary_in(&*storage));
        if let Ok(Some(summary)) = summary {
            found.push(summary);
        }
    }
    found.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(found)
}

/// The summary of the database `view` shows; `None` for one that records no name.
pub(crate) fn summary_in(view: &dyn StorageView) -> Result<Option<DatabaseSummary>> {
    let Some(name) = view.meta(NAME)? else {
        return Ok(None);
    };
    let record = DeletionRecord::read(view)?;
    let set_aside = record.set_aside();
    let coming_back = view
        .set_aside_ids()?
        .iter()
        .filter(|id| **id != ItemId::DATABASE && !set_aside.contains(id))
        .count();
    let items = view.item_count()? + coming_back;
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
        let tx = self.storage.begin()?;
        let deleted = deletion::delete(&*tx, self.committer())?
            .ok_or_else(|| Error::DatabaseDeleted(name.to_owned()))?;
        tx.commit()?;
        self.reconcile(crate::changes::ChangeSource::Write)?;
        Ok(deleted)
    }

    /// Restores the database this store holds, which its record names `name`; how many items come back, which the
    /// store brings back at once.
    pub(crate) fn restore_database(&mut self, name: &str) -> Result<usize> {
        self.writable()?;
        let tx = self.storage.begin()?;
        let restored = deletion::restore(&*tx, self.committer())?
            .ok_or_else(|| Error::DatabaseNotDeleted(name.to_owned()))?;
        tx.commit()?;
        self.reconcile(crate::changes::ChangeSource::Write)?;
        Ok(restored)
    }

    /// The summary of the database this store holds.
    pub(crate) fn summary(&self) -> Result<Option<DatabaseSummary>> {
        summary_in(&*self.storage)
    }
}

/// When a database syncs ([`Settings`](crate::Settings)).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SyncSchedule {
    /// When a sync is due, by its policy: every method syncs first when one is.
    WhenDue,
    /// Only when asked ([`Database::sync`](crate::Database::sync)).
    WhenAsked,
    /// Never: the repository has nothing to sync it with.
    Never,
}

#[cfg(test)]
mod tests;
