//! [`Store::watch`]: the loop over [`Store::changes`] most applications need, written once (design §3.5).

use std::collections::BTreeSet;
use std::fmt;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use super::Store;
use super::changes::stopped;
use crate::changes::{ChangeSource, Cursor, ItemChange, Since, SyncStatus};
use crate::{ConcurrentWrite, Item, ItemId, Kind, KindSchema, Query, Refusal, Result};

/// One thing for a watching application to do, handed to [`Store::watch`]'s closure.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum Update<'a> {
    /// Clear what is shown: every item the store holds follows as [`Update::Show`]. First, and again after the store
    /// lost track of what changed (away longer than its log keeps).
    Reset,
    /// An item to show, new, changed or migrated, already read; never a deleted one.
    Show {
        item: &'a Item,
        /// `false` for an item a newer version of the application wrote and this one may not write (design §2.6), and
        /// in a store that may not write.
        writable: bool,
        /// A pull changed it: someone else's edit, not this file's own or a migration alone.
        from_elsewhere: bool,
        /// What two replicas wrote differently, found by the merges since it was last shown (design §3.3).
        conflicts: &'a [ConcurrentWrite],
    },
    /// The item was deleted.
    Hide(ItemId),
    /// How syncing goes, and where the watch is: after a call to [`Store::changes`] when either differs from the last
    /// one shown. An application that keeps `cursor` passes it to [`Watch::from`] when it watches again.
    Status {
        sync: &'a SyncStatus,
        cursor: Cursor,
    },
    /// Something a person should hear, with a sentence for it (`Display`).
    Notice(Notice),
}

/// What a person should hear about while watching.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum Notice {
    /// Items a newer version of the application changed: shown, maybe not writable.
    NewerVersion { items: Vec<ItemId> },
    /// What a sync didn't take from the remote, and why (a migration step failing included).
    NotTaken { item: ItemId, reason: Refusal },
}

impl fmt::Display for Notice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NewerVersion { items } if items.len() == 1 => f.write_str(
                "1 item was changed by a newer version of this application: update it to edit the item",
            ),
            Self::NewerVersion { items } => write!(
                f,
                "{} items were changed by a newer version of this application: update it to edit them",
                items.len()
            ),
            Self::NotTaken { item, reason } => {
                write!(f, "item {item} wasn't taken from the remote: {reason}")
            }
        }
    }
}

/// How [`Store::watching`] watches: which kinds, how long each wait, from where, until when.
#[derive(Debug)]
#[must_use = "a Watch does nothing until its watch method runs"]
pub struct Watch<'a> {
    store: &'a mut Store,
    kinds: Option<BTreeSet<Kind>>,
    timeout: Duration,
    from: Option<Cursor>,
    stop: Option<&'a AtomicBool>,
}

impl Store {
    /// Watches the store on this thread, handing `update` one thing to do at a time: a [`Update::Reset`] and every
    /// item first, then each change as it happens, the sync status when it changes, and notices. It syncs whenever a
    /// sync is due, as [`Store::changes`] does, and runs until the store fails; [`Store::watching`] has a way to stop it
    /// and the other options.
    ///
    /// # Errors
    /// As [`Store::changes`]: only the store's own errors. A failed sync is in [`Update::Status`].
    pub fn watch(&mut self, update: impl FnMut(Update<'_>)) -> Result<()> {
        self.watching().watch(update)
    }

    /// [`Store::watch`] with options: every kind, 30 s waits, from now with a reset first, and no way to stop, until
    /// changed.
    pub fn watching(&mut self) -> Watch<'_> {
        Watch {
            store: self,
            kinds: None,
            timeout: Duration::from_secs(30),
            from: None,
            stop: None,
        }
    }
}

impl<'a> Watch<'a> {
    /// Only items of these kinds.
    pub fn kinds<K: Into<Kind>>(mut self, kinds: impl IntoIterator<Item = K>) -> Self {
        self.kinds = Some(kinds.into_iter().map(Into::into).collect());
        self
    }

    /// The longest each wait inside lasts: a status line gets an [`Update::Status`] at least this often when the
    /// status changes. 30 s by default.
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// From a cursor an [`Update::Status`] gave, without the first reset: what changed since comes as updates. A
    /// cursor the store lost track of (from another file, or older than its log keeps) starts with a reset all the
    /// same.
    pub fn from(mut self, cursor: Cursor) -> Self {
        self.from = Some(cursor);
        self
    }

    /// Until `stop` is set, from any thread: checked between updates and on every 100 ms of waiting, after which
    /// [`Watch::watch`] returns `Ok`.
    pub fn until(mut self, stop: &'a AtomicBool) -> Self {
        self.stop = Some(stop);
        self
    }

    /// Watches, as [`Store::watch`] says, with these options.
    ///
    /// # Errors
    /// As [`Store::watch`].
    pub fn watch(self, mut update: impl FnMut(Update<'_>)) -> Result<()> {
        let Self {
            store,
            kinds,
            timeout,
            from,
            stop,
        } = self;
        let mut since = from.map(Since::After);
        let mut shown: Option<(SyncStatus, Cursor)> = None;
        loop {
            if stopped(stop) {
                return Ok(());
            }
            let Some(after) = since else {
                // The cursor first: what changes while every item is read comes after it, again. Read without a sync:
                // the policy's, for a store that stays, comes with the first wait
                let cursor = store.cursor()?;
                update(Update::Reset);
                for id in store.query(&Query::all())? {
                    if let Some(item) = store.get(id)?
                        && kinds.as_ref().is_none_or(|k| k.contains(item.kind()))
                    {
                        let writable = store.may_write(&item);
                        update(Update::Show {
                            item: &item,
                            writable,
                            from_elsewhere: false,
                            conflicts: &[],
                        });
                    }
                }
                since = Some(Since::After(cursor));
                continue;
            };
            let changes = store.changes_until(after, timeout, stop)?;
            since = changes.complete.then_some(Since::After(changes.cursor));
            if changes.complete {
                let watched: Vec<&ItemChange> = changes
                    .items
                    .iter()
                    .filter(|c| kinds.as_ref().is_none_or(|k| k.contains(&c.kind)))
                    .collect();
                for change in &watched {
                    store.show(change, &mut update)?;
                }
                let newer: Vec<ItemId> = watched
                    .iter()
                    .filter(|c| store.newer_than_mine(c))
                    .map(|c| c.id)
                    .collect();
                if !newer.is_empty() {
                    update(Update::Notice(Notice::NewerVersion { items: newer }));
                }
                for refused in changes.refused {
                    update(Update::Notice(Notice::NotTaken {
                        item: refused.item,
                        reason: refused.reason,
                    }));
                }
            }
            let now = (changes.sync, changes.cursor);
            if shown.as_ref() != Some(&now) {
                update(Update::Status {
                    sync: &now.0,
                    cursor: now.1,
                });
                shown = Some(now);
            }
        }
    }
}

impl Store {
    /// Where the log ends now, as a cursor.
    fn cursor(&self) -> Result<Cursor> {
        Ok(Cursor {
            replica: self.replica,
            seq: super::db::log_bounds(&self.conn)?.0,
        })
    }

    /// The change as an update: the item read as it is now, or its removal.
    fn show(&self, change: &ItemChange, update: &mut impl FnMut(Update<'_>)) -> Result<()> {
        match self.get(change.id)? {
            Some(item) if !item.is_deleted() => update(Update::Show {
                item: &item,
                writable: self.may_write(&item),
                from_elsewhere: change.sources.contains(&ChangeSource::Pull),
                conflicts: &change.concurrent_writes,
            }),
            _ => update(Update::Hide(change.id)),
        }
        Ok(())
    }

    /// Whether this store may write the item: it may write at all, and the item's floor isn't above the application's
    /// version of its kind (design §2.6).
    fn may_write(&self, item: &Item) -> bool {
        self.read_only.is_none()
            && item.writable_from()
                <= self
                    .schema
                    .get(item.kind())
                    .map_or(0, KindSchema::schema_version)
    }

    /// Whether a newer version of the application than this one wrote the change: its kind is the application's, at a
    /// lower version.
    fn newer_than_mine(&self, change: &ItemChange) -> bool {
        self.schema
            .get(&change.kind)
            .is_some_and(|kind| change.schema_version > kind.schema_version())
    }
}

#[cfg(test)]
mod tests;
