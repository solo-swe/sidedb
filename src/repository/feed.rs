//! [`Database::changes`](super::Database::changes): one feed of what an application must not miss while sidedb syncs on
//! its own schedule (ADR-006), each update at a cursor.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::time::Duration;

use super::LoroSqliteDatabase;
use crate::changes::{ChangeSource, Cursor, SyncFailure};
use crate::{Clash, Item, ItemId, Kind, RefusedItem, Result};

/// What [`Database::changes`](super::Database::changes) reads: from where, which kinds, and how long it goes on.
///
/// By default it reads every item as it is now, then ends; [`ChangesQuery::since`] reads what changed after a cursor
/// instead, and [`ChangesQuery::follow`] goes on reading as changes come.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[must_use]
pub struct ChangesQuery {
    pub(crate) since: Option<Cursor>,
    pub(crate) kinds: BTreeSet<Kind>,
    pub(crate) follow: bool,
    pub(crate) timeout: Option<Duration>,
}

impl ChangesQuery {
    pub fn new() -> Self {
        Self::default()
    }

    /// What changed after `cursor`, one an [`Update`] gave: a cursor the database lost track of (from another copy, or
    /// older than its log keeps) starts with an [`Update::Reset`] all the same.
    pub fn since(mut self, cursor: Cursor) -> Self {
        self.since = Some(cursor);
        self
    }

    /// Only items of `kind`, and their clashes; with several, items of any of them. Refusals, and how syncing goes,
    /// come whatever their kind.
    pub fn kind(mut self, kind: impl Into<Kind>) -> Self {
        self.kinds.insert(kind.into());
        self
    }

    /// Goes on reading: the feed waits for each next change, syncing whenever the database's schedule says a sync is
    /// due, and ends only after its [`ChangesQuery::timeout`].
    pub fn follow(mut self) -> Self {
        self.follow = true;
        self
    }

    /// The longest it waits for something new before it ends: without [`ChangesQuery::follow`], for the first change
    /// (none by default); with it, after each (forever by default).
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = Some(timeout);
        self
    }
}

/// One thing a database's changes feed says, at the cursor a feed resumes after ([`ChangesQuery::since`]). Updates that
/// came together share their cursor: an application keeps it once it handled the last of them.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
#[serde(tag = "update", rename_all = "snake_case")]
#[non_exhaustive]
#[allow(
    clippy::large_enum_variant,
    reason = "nearly every update is an item: boxing it would cost each one an allocation"
)]
pub enum Update {
    /// Forget what was read: every item follows, as [`Update::Item`], then the clashes there are. First without a
    /// cursor, and when the cursor was one the database lost track of.
    Reset { cursor: Cursor },
    /// An item as it is now, new or changed; a deleted one has its tombstone ([`Item::is_deleted`]).
    Item {
        cursor: Cursor,
        item: Item,
        /// Where its changes came from, each once, latest first; none in the items after a reset.
        sources: Vec<ChangeSource>,
    },
    /// An item the database no longer holds: set aside by the database's deletion (design §3.6).
    Removed { cursor: Cursor, id: ItemId },
    /// An item's unsettled clashes as they are now, all of them (ADR-010), for the application to show in place of those
    /// it had for the item, and raise to a person. It comes after the item, when they changed: with none once the last
    /// is settled, or the item deleted. After a reset, once for each item that has some, after the items.
    Clashes {
        cursor: Cursor,
        item: ItemId,
        clashes: Vec<Clash>,
    },
    /// A document a sync didn't take from the remote, and why (design §5).
    Refused {
        cursor: Cursor,
        refused: RefusedItem,
    },
    /// Syncing fails, until a sync succeeds: said when it starts failing, and again when it fails otherwise (another
    /// message); a retry that fails as the last did says nothing.
    SyncFailed {
        cursor: Cursor,
        failure: SyncFailure,
    },
    /// Syncing works again: once, when a sync succeeds after a failure this feed said, whichever process synced. A feed
    /// read on from a cursor knows of no failure an earlier feed said: [`Database::status`](super::Database::status)
    /// says how syncing goes as it begins.
    SyncRecovered {
        cursor: Cursor,
        /// When the sync succeeded, in milliseconds since the epoch.
        time: i64,
    },
}

impl Update {
    /// The cursor a feed resumes after.
    #[must_use]
    pub fn cursor(&self) -> Cursor {
        match self {
            Self::Reset { cursor }
            | Self::Item { cursor, .. }
            | Self::Removed { cursor, .. }
            | Self::Clashes { cursor, .. }
            | Self::Refused { cursor, .. }
            | Self::SyncFailed { cursor, .. }
            | Self::SyncRecovered { cursor, .. } => *cursor,
        }
    }
}

/// The feed [`Database::changes`](super::Database::changes) returns: it reads the database as it is iterated.
#[derive(Debug)]
pub(crate) struct ChangeFeed<'a> {
    database: &'a LoroSqliteDatabase,
    query: ChangesQuery,
    /// Where it reads from next; `None` for every item, after a reset.
    since: Option<Cursor>,
    /// What it read and hasn't handed out yet.
    pending: VecDeque<Update>,
    /// The message of the failure it last said, until it said syncing works again.
    failure: Option<String>,
    /// It read all it will.
    ended: bool,
}

impl<'a> ChangeFeed<'a> {
    pub(crate) fn new(database: &'a LoroSqliteDatabase, query: &ChangesQuery) -> Self {
        Self {
            database,
            since: query.since,
            query: query.clone(),
            pending: VecDeque::new(),
            failure: None,
            ended: false,
        }
    }

    fn wanted(&self, kind: &Kind) -> bool {
        self.query.kinds.is_empty() || self.query.kinds.contains(kind)
    }

    /// Reads until it has something to hand out, or it ends.
    fn read(&mut self) -> Result<()> {
        let started = self.database.now();
        loop {
            let Some(after) = self.since else {
                self.reset()?;
                // Without following, every item is what it reads
                self.ended = !self.query.follow;
                return Ok(());
            };
            // Each sync the database's schedule says is due, then a wait for a change until the next is due
            self.database.sync_due_now()?;
            let now = self.database.now();
            let quiet = self.query.timeout.map(|timeout| {
                started.saturating_add(i64::try_from(timeout.as_millis()).unwrap_or(i64::MAX))
            });
            let until = match (self.query.follow, self.database.next_due()?, quiet) {
                (false, _, quiet) => quiet.unwrap_or(now),
                (true, Some(due), Some(quiet)) => due.min(quiet),
                (true, Some(due), None) => due,
                (true, None, Some(quiet)) => quiet,
                // Nothing due and no end: a wait as long as a change takes, looked at every poll
                (true, None, None) => now.saturating_add(30_000),
            };
            let wait = Duration::from_millis(u64::try_from(until - now).unwrap_or(0));
            // The sync above may have failed or recovered already: the wait ends at once when it isn't as last said
            let said = self.failure.as_deref();
            let changes = self.database.changes_after(after, wait, said)?;
            if !changes.complete {
                self.since = None;
                continue;
            }
            let cursor = changes.cursor;
            for change in changes.items {
                if !self.wanted(&change.kind) {
                    continue;
                }
                let id = change.id;
                let Some(item) = self.database.item_now(id)? else {
                    // Its clashes went with it
                    self.pending.push_back(Update::Removed { cursor, id });
                    continue;
                };
                self.pending.push_back(Update::Item {
                    cursor,
                    item,
                    sources: change.sources,
                });
                self.pending
                    .extend(change.clashes.map(|clashes| Update::Clashes {
                        cursor,
                        item: id,
                        clashes,
                    }));
            }
            self.pending.extend(
                changes
                    .refused
                    .into_iter()
                    .map(|refused| Update::Refused { cursor, refused }),
            );
            let failure = changes.sync.standing_failure();
            // A retry that fails as the last did is no news
            let message = failure.map(|f| f.message.clone());
            if message != self.failure {
                self.pending.extend(match failure {
                    Some(failure) => Some(Update::SyncFailed {
                        cursor,
                        failure: failure.clone(),
                    }),
                    None => changes
                        .sync
                        .last_success
                        .map(|time| Update::SyncRecovered { cursor, time }),
                });
                self.failure = message;
            }
            self.since = Some(cursor);
            // Without following, one read is all; following, it ends once its timeout passed with nothing new
            let now = self.database.now();
            self.ended = !self.query.follow
                || (self.pending.is_empty() && quiet.is_some_and(|quiet| now >= quiet));
            if self.ended || !self.pending.is_empty() {
                return Ok(());
            }
        }
    }

    /// Every item as it is now, after a reset, from a cursor taken first: what changes while they are read comes after
    /// it, again.
    fn reset(&mut self) -> Result<()> {
        let (cursor, items, clashes) = self.database.every_item()?;
        self.pending.push_back(Update::Reset { cursor });
        let mut clashes_of: BTreeMap<ItemId, Vec<Clash>> = BTreeMap::new();
        for clash in clashes {
            clashes_of.entry(clash.item).or_default().push(clash);
        }
        let mut with_clashes = Vec::new();
        for item in items {
            if self.wanted(item.kind()) {
                if let Some(clashes) = clashes_of.remove(&item.id()) {
                    with_clashes.push(Update::Clashes {
                        cursor,
                        item: item.id(),
                        clashes,
                    });
                }
                self.pending.push_back(Update::Item {
                    cursor,
                    item,
                    sources: Vec::new(),
                });
            }
        }
        self.pending.extend(with_clashes);
        self.since = Some(cursor);
        Ok(())
    }
}

impl Iterator for ChangeFeed<'_> {
    type Item = Result<Update>;

    fn next(&mut self) -> Option<Self::Item> {
        while self.pending.is_empty() && !self.ended {
            if let Err(error) = self.read() {
                // A failure ends it: the application reads again from the last cursor it kept
                self.ended = true;
                return Some(Err(error));
            }
        }
        self.pending.pop_front().map(Ok)
    }
}

#[cfg(test)]
mod database_tests;
