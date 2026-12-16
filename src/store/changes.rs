//! What changed in the store, and the sync its policy schedules (design §3.5).

use std::collections::HashMap;
use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use rusqlite::{Transaction, TransactionBehavior};

use super::{Store, db, migrate};
use crate::changes::{
    self, Changes, Cursor, ItemChange, Since, SyncFailure, SyncPolicy, SyncStatus,
};
use crate::{Error, ItemId, RefusedItem, Result, SyncLimits, SyncReport, Transport};

/// How often a waiting store looks for another connection's commit and for its stop flag (design §3.5).
pub(crate) const POLL: Duration = Duration::from_millis(100);

pub(crate) fn stopped(stop: Option<&AtomicBool>) -> bool {
    stop.is_some_and(|stop| stop.load(Ordering::Relaxed))
}

/// The remote a store syncs with, and when: what [`Store::sync_through`] attached.
pub(crate) struct SyncTarget {
    transport: Box<dyn Transport + Send>,
    policy: SyncPolicy,
}

impl fmt::Debug for SyncTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SyncTarget")
            .field("policy", &self.policy)
            .finish_non_exhaustive()
    }
}

impl Store {
    /// Attaches the transport the store syncs through, and when: [`Store::changes`] and [`Store::sync_if_due`] then
    /// sync whenever `policy` says one is due. Every process on the store shares one schedule, kept in it.
    ///
    /// # Errors
    /// [`Error::InvalidPolicy`] for an interval under [`SyncPolicy::MIN_INTERVAL`], a delay after a write over the
    /// interval, or a backoff cap under it.
    pub fn sync_through(
        &mut self,
        transport: impl Transport + Send + 'static,
        policy: SyncPolicy,
    ) -> Result<()> {
        if let Some(reason) = policy.invalid() {
            return Err(Error::InvalidPolicy(reason));
        }
        self.remote = Some(SyncTarget {
            transport: Box::new(transport),
            policy,
        });
        Ok(())
    }

    /// The items changed after `since`, each once, and how syncing goes: as soon as something changed, or when
    /// `timeout` has passed. While it waits it syncs whenever a sync is due, and sees another store's writes to the
    /// file, checking every 100 ms.
    ///
    /// It returns early for a change after `since` (a refusal included), for `since` older than the log keeps, and when
    /// syncing starts or stops failing; a sync that brings nothing doesn't end the wait. At the timeout it returns all
    /// the same: no items, the cursor as it was, the status as of now.
    ///
    /// With a zero `timeout` it returns at once, and a write this file has that no sync pushed is due at once (still
    /// after a backoff): a short command calls it, or [`Store::sync_if_due`], before it exits. Each pass first migrates
    /// what an older application wrote in this file (design §2.6). A failed sync doesn't fail the call:
    /// [`SyncStatus::last_failure`] says what the transport said.
    ///
    /// # Errors
    /// The store's own errors: [`Error::Sqlite`], [`Error::Loro`], [`Error::MalformedDocument`], and a migration step's
    /// ([`Error::MigrationStep`], [`Error::MigrationWrite`]) on the open's pass.
    pub fn changes(&mut self, since: Since, timeout: Duration) -> Result<Changes> {
        self.changes_until(since, timeout, None)
    }

    /// [`Store::changes`], returning as well once `stop` is set.
    pub(crate) fn changes_until(
        &mut self,
        since: Since,
        timeout: Duration,
        stop: Option<&AtomicBool>,
    ) -> Result<Changes> {
        let (start, _) = db::log_bounds(&self.conn)?;
        let millis = i64::try_from(timeout.as_millis()).unwrap_or(i64::MAX);
        let deadline = self.clock.now_millis().saturating_add(millis);
        let failing = db::schedule(&self.conn)?.failures > 0;
        loop {
            if self.read_only.is_none() {
                // A deletion or restore another process wrote (design §3.6), as any of its writes
                self.reconcile(crate::changes::ChangeSource::Write)?;
                migrate::migrate_all(&self.conn, &self.schema, self.committer())?;
                self.sync_when_due(timeout.is_zero())?;
            }
            let changes = self.changes_after(since, start)?;
            let now = self.clock.now_millis();
            if timeout.is_zero()
                || !changes.is_empty()
                || !changes.complete
                || (changes.sync.failures > 0) != failing
                || now >= deadline
                || stopped(stop)
            {
                return Ok(changes);
            }
            // A store that may not write never syncs: only the deadline and other stores' writes wake it
            let due = changes.sync.next_due.filter(|_| self.read_only.is_none());
            self.wait(due.map_or(deadline, |due| due.min(deadline)), stop)?;
        }
    }

    /// Waits until `until` (milliseconds since the epoch), another connection's commit to the file, or `stop`, looking
    /// every [`POLL`].
    fn wait(&self, until: i64, stop: Option<&AtomicBool>) -> Result<()> {
        let version = db::data_version(&self.conn)?;
        loop {
            let now = self.clock.now_millis();
            if now >= until || stopped(stop) {
                return Ok(());
            }
            let left = u64::try_from(until - now).unwrap_or(u64::MAX);
            self.clock.sleep(POLL.min(Duration::from_millis(left)));
            if db::data_version(&self.conn)? != version {
                return Ok(());
            }
        }
    }

    /// Syncs when one is due, and returns how syncing goes: the one call a short command makes before it exits. Sugar
    /// for [`Store::changes`] from [`Since::Now`] with a zero timeout.
    ///
    /// # Errors
    /// As [`Store::changes`].
    pub fn sync_if_due(&mut self) -> Result<SyncStatus> {
        Ok(self.changes(Since::Now, Duration::ZERO)?.sync)
    }

    fn sync_when_due(&mut self, immediate: bool) -> Result<()> {
        let Some(mut remote) = self.remote.take() else {
            return Ok(());
        };
        let result = self.sync_when_scheduled(&mut remote, immediate);
        self.remote = Some(remote);
        result
    }

    fn sync_when_scheduled(&mut self, remote: &mut SyncTarget, immediate: bool) -> Result<()> {
        let now = self.clock.now_millis();
        // Read first without the write lock: a waiting store passes here at every other store's commit
        let unlocked = db::schedule(&self.conn)?;
        if now < changes::next_due(&remote.policy, &unlocked, self.replica, immediate) {
            return Ok(());
        }
        // Taken under the write lock: two processes finding it due at once make one sync
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        let schedule = db::schedule(&tx)?;
        if now < changes::next_due(&remote.policy, &schedule, self.replica, immediate) {
            return Ok(());
        }
        db::record_attempt(&tx, now)?;
        tx.commit()?;
        match self.recorded_sync(&mut *remote.transport, SyncLimits::default()) {
            Ok(_) | Err(Error::Transport(_)) => Ok(()),
            Err(e) => Err(e),
        }
    }

    /// A sync whose outcome goes in the file's schedule: on success, the store's own writes it pushed and the remote's
    /// commit; on the transport's failure, the failure. The attempt was recorded by the caller.
    pub(super) fn recorded_sync(
        &mut self,
        transport: &mut dyn Transport,
        limits: SyncLimits,
    ) -> Result<SyncReport> {
        let (start, _) = db::log_bounds(&self.conn)?;
        let result = self.unrecorded_sync(transport, limits);
        let now = self.clock.now_millis();
        match &result {
            Ok(report) => {
                // Every write before the sync is pushed, unless something was left for the next one; a write another
                // store made while it ran may not be
                let pushed_through = if report.deferred.is_empty() {
                    let (end, _) = db::log_bounds(&self.conn)?;
                    Some(db::first_write_between(&self.conn, start, end)?.map_or(end, |w| w - 1))
                } else {
                    None
                };
                let commit = transport.last_commit();
                db::record_success(&self.conn, now, pushed_through, commit.as_deref())?;
            }
            Err(Error::Transport(e)) => db::record_failure(&self.conn, now, &e.to_string())?,
            Err(_) => {}
        }
        result
    }

    fn changes_after(&self, since: Since, start: i64) -> Result<Changes> {
        let (end, oldest) = db::log_bounds(&self.conn)?;
        let (after, complete) = match since {
            Since::Now => (start, true),
            Since::After(cursor)
                if cursor.replica == self.replica
                    && cursor.seq <= end
                    && oldest.is_none_or(|oldest| cursor.seq >= oldest - 1) =>
            {
                (cursor.seq, true)
            }
            // Another file's, one from past this file's end, or older than the log keeps: everything it has
            Since::After(_) => (0, false),
        };
        let mut items: HashMap<ItemId, (i64, ItemChange)> = HashMap::new();
        let mut refused = Vec::new();
        let mut item_of = HashMap::new();
        for row in db::log_after(&self.conn, after)? {
            match row.source {
                Ok(source) => {
                    item_of.insert(row.seq, row.item);
                    let entry = items.entry(row.item).or_insert_with(|| {
                        (
                            row.seq,
                            ItemChange {
                                id: row.item,
                                kind: row.kind.clone(),
                                schema_version: row.version,
                                deleted: row.deleted,
                                sources: Vec::new(),
                                concurrent_writes: Vec::new(),
                            },
                        )
                    });
                    entry.0 = row.seq;
                    entry.1.kind = row.kind;
                    entry.1.schema_version = row.version;
                    entry.1.deleted = row.deleted;
                    // Each source once, latest first
                    entry.1.sources.retain(|s| *s != source);
                    entry.1.sources.insert(0, source);
                }
                Err(reason) => refused.push(RefusedItem {
                    item: row.item,
                    reason,
                }),
            }
        }
        for (seq, write) in db::conflicts_after(&self.conn, after)? {
            if let Some((_, change)) = item_of.get(&seq).and_then(|id| items.get_mut(id)) {
                change.concurrent_writes.push(write);
            }
        }
        let mut items: Vec<(i64, ItemChange)> = items.into_values().collect();
        items.sort_by_key(|(seq, _)| *seq);
        Ok(Changes {
            cursor: Cursor {
                replica: self.replica,
                seq: end.max(after),
            },
            items: items.into_iter().map(|(_, change)| change).collect(),
            refused,
            complete,
            sync: self.sync_status()?,
        })
    }
}

#[cfg(test)]
mod tests;

impl Store {
    fn sync_status(&self) -> Result<SyncStatus> {
        let (last_success, failure, failures, last_commit) = db::sync_record(&self.conn)?;
        let schedule = db::schedule(&self.conn)?;
        let now = self.clock.now_millis();
        Ok(SyncStatus {
            last_success,
            last_failure: failure.map(|(time, message)| SyncFailure { time, message }),
            failures,
            next_due: self.remote.as_ref().map(|remote| {
                changes::next_due(&remote.policy, &schedule, self.replica, false).max(now)
            }),
            pending_writes: schedule.pending_since.is_some(),
            last_commit,
        })
    }
}
