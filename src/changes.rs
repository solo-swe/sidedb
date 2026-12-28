//! What changed in a database, and when it syncs (design §3.5): [`Database::changes`](crate::Database::changes)
//! returns the updates since a [`Cursor`], and syncs when its [`SyncPolicy`] says one is due.

use std::fmt;
use std::str::FromStr;
use std::time::Duration;

use crate::{Clash, ItemId, Kind, RefusedItem, ReplicaId};

/// Where a store's changes start from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Since {
    /// Nothing from before the call: what its own sync brought, and what changes during it.
    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "a database's changes start after a cursor; the engine's tests start from now"
        )
    )]
    Now,
    /// Everything after the cursor a call returned.
    After(Cursor),
}

/// A place in a store's change log: opaque, and good only in the store it came from. It reads and writes as text
/// (`Display`, `FromStr`), for a command that keeps it between runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Cursor {
    pub(crate) replica: ReplicaId,
    pub(crate) seq: i64,
}

impl fmt::Display for Cursor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}", self.replica, self.seq)
    }
}

/// Text that isn't a [`Cursor`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("not a cursor: expected the text a Changes::cursor wrote")]
pub struct MalformedCursor;

/// As its text.
impl serde::Serialize for Cursor {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl FromStr for Cursor {
    type Err = MalformedCursor;

    fn from_str(text: &str) -> Result<Self, MalformedCursor> {
        let (replica, seq) = text.split_once('.').ok_or(MalformedCursor)?;
        let digits = !seq.is_empty() && seq.bytes().all(|b| b.is_ascii_digit());
        Ok(Self {
            replica: replica.parse().map_err(|_| MalformedCursor)?,
            seq: digits
                .then(|| seq.parse().ok())
                .flatten()
                .ok_or(MalformedCursor)?,
        })
    }
}

/// What a call to [`Store::changes`](crate::Store::changes) returns.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct Changes {
    /// Where the next call starts from, as `Since::After(cursor)`; the one passed in when nothing changed.
    pub cursor: Cursor,
    /// Each item that changed, once, in the order of its latest change.
    pub items: Vec<ItemChange>,
    /// What a sync refused since `since`, and why.
    pub refused: Vec<RefusedItem>,
    /// `false` when `since` is older than the log keeps, or from another file: changes may be missing, so read
    /// everything again.
    pub complete: bool,
    pub sync: SyncStatus,
}

impl Changes {
    /// Whether there's nothing to redraw: no item changed and nothing was refused.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.items.is_empty() && self.refused.is_empty()
    }
}

/// An item that changed: its ID, not its contents, which [`Store::get`](crate::Store::get) reads.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct ItemChange {
    pub id: ItemId,
    pub kind: Kind,
    pub deleted: bool,
    /// Where its changes came from, each once, latest first.
    pub sources: Vec<ChangeSource>,
    /// Its unsettled clashes as they are now (ADR-010), when a change since `since` changed them: none left when the
    /// last was settled, or the item was deleted.
    pub clashes: Option<Vec<Clash>>,
}

/// Where a change came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize)]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub enum ChangeSource {
    /// A write to this copy of the database: an item's create, update, deletion or revert.
    Write,
    /// A merge of another replica's changes, from a sync.
    Pull,
    /// This replica's write of the value a rule chose for a concurrent write
    /// ([`KindSchema::resolve`](crate::KindSchema::resolve)), in the sync that found it.
    Resolve,
}

impl ChangeSource {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Write => "write",
            Self::Pull => "pull",
            Self::Resolve => "resolve",
        }
    }

    pub(crate) fn parse(text: &str) -> Option<Self> {
        Some(match text {
            // A code migration's, which a store before format 6 logged: its own write
            "write" | "migration" => Self::Write,
            "pull" => Self::Pull,
            "resolve" => Self::Resolve,
            _ => return None,
        })
    }
}

/// How syncing goes, as of a call: for a status line ("synced 2 min ago", "offline, retrying at 10:15").
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize)]
#[non_exhaustive]
pub struct SyncStatus {
    /// When the last sync succeeded, in milliseconds since the epoch.
    pub last_success: Option<i64>,
    pub last_failure: Option<SyncFailure>,
    /// Syncs failed in a row: the backoff follows it.
    pub failures: u32,
    /// When the next sync is due, in milliseconds since the epoch; `None` without a transport.
    pub next_due: Option<i64>,
    /// This file has writes no sync has pushed.
    pub pending_writes: bool,
    /// The database's revision after the last sync (a sync's ID, as [`Database::log`](crate::Database::log) lists
    /// them), with a remote that keeps revisions.
    pub last_revision: Option<String>,
}

impl SyncStatus {
    /// The last failure, while no sync succeeded since.
    pub(crate) fn standing_failure(&self) -> Option<&SyncFailure> {
        self.last_failure.as_ref().filter(|_| self.failures > 0)
    }
}

/// A sync that failed: when, and what the transport said (offline, a rejected push, a remote refusing).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[non_exhaustive]
pub struct SyncFailure {
    /// In milliseconds since the epoch.
    pub time: i64,
    /// What an application can do about it, told without reading the message.
    pub kind: SyncFailureKind,
    pub message: String,
}

/// What kind of failure a sync ended in ([`SyncFailure::kind`],
/// [`TransportError::failure_kind`](crate::TransportError::failure_kind)). Writes are kept in each case, and every kind is
/// tried again.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum SyncFailureKind {
    /// The remote couldn't be reached: offline, a server that doesn't answer, or no repository there. Trying again may
    /// work.
    Unreachable,
    /// The remote answered and declined: a login it doesn't take, a permission, a hook or a rule, a host that takes only
    /// branches and tags. Trying again doesn't help until someone changes that.
    Refused,
    /// Any other, also one sidedb doesn't recognize: the message says what it is.
    Other,
}

impl SyncFailureKind {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Unreachable => "unreachable",
            Self::Refused => "refused",
            Self::Other => "other",
        }
    }

    pub(crate) fn parse(text: &str) -> Self {
        match text {
            "unreachable" => Self::Unreachable,
            "refused" => Self::Refused,
            _ => Self::Other,
        }
    }
}

/// When a scheduled database syncs ([`Settings`](crate::Settings)).
///
/// Due when no sync has run; when the interval has passed since the last attempt; or when a write is pending and its
/// delay has passed. After failures in a row the interval doubles per failure, up to the cap, and a pending write
/// waits for it too. Each interval is lengthened by up to 10%, by a fraction derived from the replica's ID and the
/// attempt's number, so replicas that started together spread out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SyncPolicy {
    pub(crate) every: Duration,
    pub(crate) after_write: Duration,
    pub(crate) backoff_cap: Duration,
}

impl Default for SyncPolicy {
    /// Every 60 s; 5 s after a write; backing off up to 15 min.
    fn default() -> Self {
        Self {
            every: Duration::from_secs(60),
            after_write: Duration::from_secs(5),
            backoff_cap: Duration::from_mins(15),
        }
    }
}

/// Its durations in milliseconds: `every_ms`, `after_write_ms`, `backoff_cap_ms`.
impl serde::Serialize for SyncPolicy {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        let mut policy = serializer.serialize_struct("SyncPolicy", 3)?;
        policy.serialize_field("every_ms", &millis(self.every))?;
        policy.serialize_field("after_write_ms", &millis(self.after_write))?;
        policy.serialize_field("backoff_cap_ms", &millis(self.backoff_cap))?;
        policy.end()
    }
}

impl SyncPolicy {
    /// The shortest interval allowed.
    pub const MIN_INTERVAL: Duration = Duration::from_secs(5);

    /// The interval between syncs: at least [`SyncPolicy::MIN_INTERVAL`].
    #[must_use]
    pub fn every(mut self, interval: Duration) -> Self {
        self.every = interval;
        self
    }

    /// How long after a write it syncs, in a store that stays open: at most the interval. The call that syncs waits for
    /// the remote, so a longer delay makes fewer calls wait.
    #[must_use]
    pub fn after_write(mut self, delay: Duration) -> Self {
        self.after_write = delay;
        self
    }

    /// The longest interval backing off reaches: at least the interval.
    #[must_use]
    pub fn backoff_cap(mut self, cap: Duration) -> Self {
        self.backoff_cap = cap;
        self
    }

    /// Why the policy is invalid, if it is.
    pub(crate) fn invalid(&self) -> Option<String> {
        if self.every < Self::MIN_INTERVAL {
            Some(format!(
                "an interval of {:?} is under the {:?} allowed",
                self.every,
                Self::MIN_INTERVAL
            ))
        } else if self.after_write > self.every {
            Some(format!(
                "a delay after a write of {:?} is over the interval, {:?}",
                self.after_write, self.every
            ))
        } else if self.backoff_cap < self.every {
            Some(format!(
                "a backoff cap of {:?} is under the interval, {:?}",
                self.backoff_cap, self.every
            ))
        } else {
            None
        }
    }
}

/// What the schedule is computed from, as the store file keeps it; times in milliseconds since the epoch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct Schedule {
    pub last_attempt: Option<i64>,
    /// Every attempt so far: the jitter's input with the replica's ID.
    pub attempts: u32,
    pub failures: u32,
    /// The oldest write no sync has pushed.
    pub pending_since: Option<i64>,
    pub under_way: Option<SyncUnderWay>,
}

/// A sync that started and hasn't ended, as the store file says: its process may have been killed since.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SyncUnderWay {
    /// When its process last showed it was alive.
    pub renewed: i64,
    /// The first write made since it started, which it may not push.
    pub written_since: Option<i64>,
}

/// How often a sync under way shows it is alive.
pub(crate) const RENEWAL: Duration = Duration::from_secs(5);

/// How long a sync under way may show nothing before its process counts as killed (ADR-015).
pub(crate) const SILENCE: Duration = Duration::from_secs(15);

pub(crate) fn millis(duration: Duration) -> i64 {
    i64::try_from(duration.as_millis()).unwrap_or(i64::MAX)
}

/// A fraction in `[0, 0.1)` derived from the replica and the attempt (splitmix64): the same for both, always.
pub(crate) fn jitter(replica: ReplicaId, attempt: u32) -> f64 {
    let bits = replica.as_u128();
    #[allow(clippy::cast_possible_truncation, reason = "both halves are mixed in")]
    let mut x = (bits as u64)
        ^ ((bits >> 64) as u64)
        ^ u64::from(attempt).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^= x >> 31;
    // The top 53 bits, as a fraction in [0, 1)
    #[allow(clippy::cast_precision_loss, reason = "53 bits fit a double exactly")]
    let fraction = (x >> 11) as f64 / (1_u64 << 53) as f64;
    fraction * 0.1
}

/// When the next sync is due, in milliseconds since the epoch. `immediate` is a call with a zero timeout: its pending
/// write is due at once, still after any backoff. While another sync is under way none is due before that one would
/// count as killed, but an immediate one for a write made since it started (ADR-015).
pub(crate) fn next_due(
    policy: &SyncPolicy,
    schedule: &Schedule,
    replica: ReplicaId,
    immediate: bool,
) -> i64 {
    let Some(last) = schedule.last_attempt else {
        return i64::MIN;
    };
    let every = millis(policy.every);
    let interval = if schedule.failures == 0 {
        every
    } else {
        // Doubled per failure, up to the cap
        let doubled = every.saturating_mul(1_i64 << schedule.failures.min(32));
        doubled.min(millis(policy.backoff_cap))
    };
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_precision_loss,
        reason = "a tenth of an interval"
    )]
    let lengthened =
        interval.saturating_add((interval as f64 * jitter(replica, schedule.attempts)) as i64);
    let regular = last.saturating_add(lengthened);
    let write_due = |written: i64| {
        let due = if immediate {
            written
        } else {
            written.saturating_add(millis(policy.after_write))
        };
        if schedule.failures > 0 {
            due.max(regular)
        } else {
            due
        }
    };
    let scheduled = schedule
        .pending_since
        .map_or(regular, |written| write_due(written).min(regular));
    let Some(sync) = schedule.under_way else {
        return scheduled;
    };
    let after_it = scheduled.max(sync.renewed.saturating_add(millis(SILENCE)));
    match sync.written_since {
        Some(written) if immediate => write_due(written).min(after_it),
        _ => after_it,
    }
}

#[cfg(test)]
mod tests;
