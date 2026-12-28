//! What changed in the store, and the sync its policy schedules (design §3.5).

use std::cell::Cell;
use std::collections::HashMap;
use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use super::storage::{LogBounds, StorageTransaction};
use super::{Store, documents};
use crate::changes::{
    self, Changes, Cursor, ItemChange, RENEWAL, Since, SyncFailure, SyncPolicy, SyncStatus, millis,
};
use crate::sync::{SyncLimits, Transport, TransportError};
use crate::{Error, ItemId, RefusedItem, Result, SyncReport};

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

/// The sync this store has under way, and when it last showed it was alive.
pub(super) struct SyncPulse {
    attempt: u32,
    renewed: Cell<i64>,
}

impl SyncPulse {
    pub(super) fn new(attempt: u32, now: i64) -> Self {
        Self {
            attempt,
            renewed: Cell::new(now),
        }
    }
}

impl fmt::Debug for SyncTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SyncTarget")
            .field("policy", &self.policy)
            .finish_non_exhaustive()
    }
}

impl Store {
    /// Where the log ends now, as a cursor: read from the log alone, no item loaded.
    pub(crate) fn cursor(&self) -> Result<Cursor> {
        Ok(Cursor {
            replica: self.replica,
            seq: self.storage.log_bounds()?.newest,
        })
    }

    /// Attaches the transport the store syncs through, and when: [`Store::changes`] and [`Store::sync_if_due`] then
    /// sync whenever `policy` says one is due. Every process on the store shares one schedule, kept in it.
    ///
    /// # Errors
    /// [`Error::InvalidPolicy`] for an interval under [`SyncPolicy::MIN_INTERVAL`], a delay after a write over the
    /// interval, or a backoff cap under it.
    #[cfg(test)]
    pub(crate) fn sync_through(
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
    /// syncing starts or stops failing, or fails otherwise; a sync that brings nothing doesn't end the wait. At the timeout it returns all
    /// the same: no items, the cursor as it was, the status as of now.
    ///
    /// With a zero `timeout` it returns at once, and a write this file has that no sync pushed is due at once (still
    /// after a backoff): a short command calls it, or [`Store::sync_if_due`], before it exits. A failed sync doesn't
    /// fail the call: [`SyncStatus::last_failure`] says what the transport said.
    ///
    /// # Errors
    /// The store's own errors: [`Error::Storage`], [`Error::MalformedDocument`].
    #[cfg(test)]
    pub(crate) fn changes(&mut self, since: Since, timeout: Duration) -> Result<Changes> {
        let status = self.sync_status()?;
        let failure = status.standing_failure().map(|f| f.message.as_str());
        self.changes_until(since, timeout, failure, None)
    }

    /// [`Store::changes`], returning as well once `stop` is set. `failure` is the failure the caller knows of, none when
    /// it takes syncing to work: it returns once that is no longer so, even if it wasn't as the call began.
    pub(crate) fn changes_until(
        &mut self,
        since: Since,
        timeout: Duration,
        failure: Option<&str>,
        stop: Option<&AtomicBool>,
    ) -> Result<Changes> {
        let start = self.storage.log_bounds()?.newest;
        let millis = i64::try_from(timeout.as_millis()).unwrap_or(i64::MAX);
        let deadline = self.clock.now_millis().saturating_add(millis);
        loop {
            // Taken before reading: another store's commit from here on ends the wait, though it lands before the wait
            // starts. The store's own writes (a sync's) leave it as it is
            let version = self.storage.data_version()?;
            // A deletion or restore another process wrote (design §3.6), as any of its writes
            self.sync_due(timeout.is_zero())?;
            let changes = self.changes_after(since, start)?;
            let now = self.clock.now_millis();
            if timeout.is_zero()
                || !changes.is_empty()
                || !changes.complete
                || changes.sync.standing_failure().map(|f| f.message.as_str()) != failure
                || now >= deadline
                || stopped(stop)
            {
                return Ok(changes);
            }
            // A store that may not write never syncs: only the deadline and other stores' writes wake it
            let due = changes.sync.next_due.filter(|_| self.read_only.is_none());
            self.wait(version, due.map_or(deadline, |due| due.min(deadline)), stop)?;
        }
    }

    /// Waits until `until` (milliseconds since the epoch), `stop`, or another connection's commit to the file since it
    /// was at `version`, looking every [`POLL`].
    fn wait(&self, version: i64, until: i64, stop: Option<&AtomicBool>) -> Result<()> {
        loop {
            if self.storage.data_version()? != version {
                return Ok(());
            }
            let now = self.clock.now_millis();
            if now >= until || stopped(stop) {
                return Ok(());
            }
            let left = u64::try_from(until - now).unwrap_or(u64::MAX);
            self.clock.sleep(POLL.min(Duration::from_millis(left)));
        }
    }

    /// Syncs when one is due, and returns how syncing goes: the one call a short command makes before it exits. Sugar
    /// for [`Store::changes`] from [`Since::Now`] with a zero timeout.
    ///
    /// # Errors
    /// As [`Store::changes`].
    #[cfg(test)]
    pub(crate) fn sync_if_due(&mut self) -> Result<SyncStatus> {
        Ok(self.changes(Since::Now, Duration::ZERO)?.sync)
    }

    /// Brings the store in line with its database's record, and syncs through the attached transport when a sync is
    /// due (at once for a write no sync pushed, with `immediate`): what a database's every method does first (ADR-006).
    /// The sync's report, when one ran and the transport didn't fail; its failure is recorded in the schedule, never
    /// returned. A store that may not write does neither.
    pub(crate) fn sync_due(&mut self, immediate: bool) -> Result<Option<SyncReport>> {
        let Some(mut remote) = self.remote.take() else {
            // Brought in line with its record all the same; with nothing to sync with, no schedule to read
            if self.read_only.is_none() {
                self.reconcile(crate::changes::ChangeSource::Write)?;
            }
            return Ok(None);
        };
        let policy = remote.policy;
        let transport: &mut (dyn Transport + Send) = &mut *remote.transport;
        let result = self.sync_due_through(
            &policy,
            immediate,
            Some(move |_: &Self| Ok(Some(Box::new(transport) as Box<dyn Transport + Send>))),
        );
        self.remote = Some(remote);
        Ok(result?.and_then(std::result::Result::ok))
    }

    /// Syncs through the transport `transport` makes when a sync is due by `policy` (at once for a write no sync
    /// pushed, with `immediate`), after bringing the store in line with its database's record: the transport is made
    /// only then, so a call with nothing due starts no git. `transport` gives `None` when there is nothing to sync with;
    /// with no `transport` at all (a database synced only when asked), the schedule isn't read either. `None` when no
    /// sync ran; for one that did, its report or the transport's failure, which the schedule records too.
    pub(crate) fn sync_due_through<'t>(
        &mut self,
        policy: &SyncPolicy,
        immediate: bool,
        transport: Option<impl FnOnce(&Self) -> Result<Option<Box<dyn Transport + Send + 't>>>>,
    ) -> Result<Option<std::result::Result<SyncReport, TransportError>>> {
        if self.read_only.is_some() {
            return Ok(None);
        }
        self.reconcile(crate::changes::ChangeSource::Write)?;
        let Some(transport) = transport else {
            return Ok(None);
        };
        // Read first without the write lock, and before starting git: a waiting store passes here at every other
        // store's commit, and most calls find nothing due
        let now = self.clock.now_millis();
        if now < changes::next_due(policy, &self.storage.schedule()?, self.replica, immediate) {
            return Ok(None);
        }
        let Some(mut transport) = transport(self)? else {
            return Ok(None);
        };
        // Taken under the write lock: two processes finding it due at once make one sync
        let tx = self.storage.begin()?;
        if now < changes::next_due(policy, &tx.schedule()?, self.replica, immediate) {
            return Ok(None);
        }
        let pulse = SyncPulse::new(tx.record_attempt(now)?, now);
        tx.commit()?;
        match self.recorded_sync(&mut *transport, SyncLimits::default(), &pulse) {
            Ok(report) => Ok(Some(Ok(report))),
            Err(Error::Transport(failure)) => Ok(Some(Err(failure))),
            Err(e) => Err(e),
        }
    }

    /// A sync whose outcome goes in the file's schedule: on success, the store's own writes it pushed and the remote's
    /// commit; on the transport's failure, the failure. The attempt, `pulse`'s, was recorded by the caller; the sync is no
    /// longer under way after it, however it ends.
    pub(super) fn recorded_sync(
        &mut self,
        transport: &mut dyn Transport,
        limits: SyncLimits,
        pulse: &SyncPulse,
    ) -> Result<SyncReport> {
        let result = self.sync_with_outcome(transport, limits, pulse);
        if result.is_err() {
            // The sync's own error says more than one here; its mark then counts for nothing once it is silent
            let _ = self.write_schedule(|tx| tx.end_sync(pulse.attempt));
        }
        result
    }

    fn sync_with_outcome(
        &mut self,
        transport: &mut dyn Transport,
        limits: SyncLimits,
        pulse: &SyncPulse,
    ) -> Result<SyncReport> {
        let start = self.storage.log_bounds()?.newest;
        let result = self.unrecorded_sync(transport, limits, pulse);
        let now = self.clock.now_millis();
        match &result {
            Ok(report) => {
                // Every write before the sync is pushed, unless something was left for the next one; a write another
                // store made while it ran may not be
                let pushed_through = if report.deferred.is_empty() {
                    let end = self.storage.log_bounds()?.newest;
                    let first = self.storage.first_write_between(start, end)?;
                    Some(first.map_or(end, |w| w - 1))
                } else {
                    None
                };
                let commit = transport.last_revision();
                self.write_schedule(|tx| {
                    tx.record_success(now, pushed_through, commit.as_deref())?;
                    tx.end_sync(pulse.attempt)
                })?;
            }
            Err(Error::Transport(e)) => self.write_schedule(|tx| {
                tx.record_failure(&SyncFailure {
                    time: now,
                    kind: e.failure_kind(),
                    message: e.to_string(),
                })?;
                tx.end_sync(pulse.attempt)
            })?,
            Err(_) => {}
        }
        result
    }

    fn write_schedule(
        &self,
        write: impl FnOnce(&dyn StorageTransaction) -> Result<()>,
    ) -> Result<()> {
        let tx = self.storage.begin()?;
        write(&*tx)?;
        tx.commit()
    }

    /// Shows that the sync under way is alive, when it last did [`RENEWAL`] ago or longer. One that can't, as another
    /// process holds the file, tries at the next call.
    pub(super) fn beat(&self, pulse: &SyncPulse) {
        let now = self.clock.now_millis();
        if now.saturating_sub(pulse.renewed.get()) >= millis(RENEWAL)
            && self
                .write_schedule(|tx| tx.renew_sync(pulse.attempt, now))
                .is_ok()
        {
            pulse.renewed.set(now);
        }
    }

    fn changes_after(&self, since: Since, start: i64) -> Result<Changes> {
        let LogBounds {
            oldest,
            newest: end,
        } = self.storage.log_bounds()?;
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
        for row in self.storage.log_after(after)? {
            match row.source {
                // The database's own record, which no application reads
                Ok(_) if row.item == ItemId::DATABASE => {}
                Ok(source) => {
                    let entry = items.entry(row.item).or_insert_with(|| {
                        (
                            row.seq,
                            ItemChange {
                                id: row.item,
                                kind: row.kind.clone(),
                                deleted: row.deleted,
                                sources: Vec::new(),
                                clashes: None,
                            },
                        )
                    });
                    if row.clashes_changed && entry.1.clashes.is_none() {
                        entry.1.clashes = Some(documents::clashes_of(&*self.storage, row.item)?);
                    }
                    entry.0 = row.seq;
                    entry.1.kind = row.kind;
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
mod database_tests;
#[cfg(test)]
mod tests;

impl Store {
    fn sync_status(&self) -> Result<SyncStatus> {
        self.sync_status_under(self.remote.as_ref().map(|remote| &remote.policy))
    }

    /// How syncing goes, as the file records it: the next sync due by `policy`, `None` without one.
    pub(crate) fn sync_status_under(&self, policy: Option<&SyncPolicy>) -> Result<SyncStatus> {
        let record = self.storage.sync_record()?;
        let schedule = self.storage.schedule()?;
        let now = self.clock.now_millis();
        Ok(SyncStatus {
            last_success: record.last_success,
            last_failure: record.last_failure,
            failures: record.failures_in_a_row,
            next_due: policy
                .map(|policy| changes::next_due(policy, &schedule, self.replica, false).max(now)),
            pending_writes: schedule.pending_since.is_some(),
            last_revision: record.last_commit,
        })
    }
}
