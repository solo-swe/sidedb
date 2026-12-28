//! Sync (design §3): what a transport does, and what a sync reports.
//!
//! A transport holds one document per item, each with its version. A database's sync pulls every item the transport
//! has changes for, checks each document before it imports it, merges, and pushes every item it has changes for.

pub(crate) mod git;
mod memory;
#[cfg(test)]
mod tests;

use std::fmt;
use std::time::Duration;

use loro::{LoroDoc, VersionVector};

use crate::{Clash, Item, ItemId, ReplicaId, SyncFailureKind};

pub use git::DatabaseRevision;
pub(crate) use git::PastState;
pub(crate) use memory::{CommitSnapshot, MemoryRemote, MemoryTransport, RemoteHandle};
/// The document `bytes` hold, read on its own, and its item: every document from a transport is checked so before it's
/// merged or read (design §5). Its size is checked first, by the caller, against [`SyncLimits::document_bytes`].
pub(crate) fn checked_document(id: ItemId, bytes: &[u8]) -> Result<(LoroDoc, Item), Refusal> {
    if LoroDoc::decode_import_blob_meta(bytes, true).is_err() {
        return Err(Refusal::Corrupt);
    }
    // Read alone first: merged into ours, another item's `id` would be a concurrent write ours could win, unseen
    let doc = LoroDoc::new();
    if doc.import(bytes).is_err() {
        return Err(Refusal::Corrupt);
    }
    let item = Item::read(id, &doc).map_err(|_| Refusal::WrongItem)?;
    Ok((doc, item))
}

/// The version of an item's document: which changes, by which peers, it holds.
///
/// Opaque: a transport stores it with [`Version::to_bytes`] and reads it back with [`Version::from_bytes`].
#[derive(Clone, PartialEq, Eq)]
pub struct Version(pub(crate) VersionVector);

impl Version {
    #[must_use]
    pub fn to_bytes(&self) -> Vec<u8> {
        self.0.encode()
    }

    /// # Errors
    /// [`TransportError::MalformedVersion`] for bytes no version encodes to.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, TransportError> {
        VersionVector::decode(bytes)
            .map(Self)
            .map_err(|_| TransportError::MalformedVersion)
    }
}

impl fmt::Debug for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Version").field(&self.0).finish()
    }
}

/// An item a transport holds, and its document's version there.
#[derive(Debug, Clone)]
pub struct RemoteItem {
    pub id: ItemId,
    pub version: Version,
}

/// Where replicas meet: one document per item, each stored with its version.
///
/// Everything a transport returns is untrusted (design §5): the store checks every document before importing it.
pub trait Transport {
    /// Every item it holds. A sync with nothing new should cost no more than this call.
    ///
    /// # Errors
    /// What the transport can't read.
    fn list(&mut self) -> Result<Vec<RemoteItem>, TransportError>;

    /// The item's document: a Loro snapshot.
    ///
    /// # Errors
    /// What the transport can't read, also an item it doesn't hold.
    fn fetch(&mut self, id: ItemId) -> Result<Vec<u8>, TransportError>;

    /// The documents the last `list` found in a place the database moved away from, stored there by replicas that
    /// don't know (ADR-018): a sync merges them, and stores nothing there. An item may be in both lists. None by
    /// default.
    fn strays(&self) -> Vec<RemoteItem> {
        Vec::new()
    }

    /// A stray's document, as [`Transport::fetch`] gives an item's.
    ///
    /// # Errors
    /// As [`Transport::fetch`].
    fn fetch_stray(&mut self, id: ItemId) -> Result<Vec<u8>, TransportError> {
        self.fetch(id)
    }

    /// Replaces the item's document, only if its version there is still `expected` (`None`: it holds no such item).
    ///
    /// # Errors
    /// [`TransportError::Conflict`] when another replica stored the item since; what the transport can't write.
    fn store(
        &mut self,
        id: ItemId,
        document: &[u8],
        version: &Version,
        expected: Option<&Version>,
    ) -> Result<(), TransportError>;

    /// Makes the stores since the last `list` visible to other replicas, all at once; called at the end of every
    /// sync, with what the replica tells about itself. A transport that writes each store as it comes, and keeps no
    /// record of replicas, has nothing to do.
    ///
    /// Returns the replicas it dropped from its record, unseen since [`ReplicaRecord::forget_before`].
    ///
    /// # Errors
    /// [`TransportError::Conflict`] when another replica wrote in between: the sync pulls and pushes again.
    fn finish(&mut self, record: &ReplicaRecord) -> Result<Vec<ReplicaId>, TransportError> {
        let _ = record;
        Ok(Vec::new())
    }

    /// [`Transport::list`], calling `heartbeat` every second or so while it waits for the remote, as one that can wait
    /// long does (ADR-015).
    ///
    /// # Errors
    /// As [`Transport::list`].
    fn list_beating(&mut self, heartbeat: &dyn Fn()) -> Result<Vec<RemoteItem>, TransportError> {
        let _ = heartbeat;
        self.list()
    }

    /// [`Transport::finish`], calling `heartbeat` as [`Transport::list_beating`] does.
    ///
    /// # Errors
    /// As [`Transport::finish`].
    fn finish_beating(
        &mut self,
        record: &ReplicaRecord,
        heartbeat: &dyn Fn(),
    ) -> Result<Vec<ReplicaId>, TransportError> {
        let _ = heartbeat;
        self.finish(record)
    }

    /// The database's revision after the last sync, for a transport that keeps revisions: what
    /// [`SyncStatus::last_revision`](crate::SyncStatus::last_revision) shows. `None` by default.
    fn last_revision(&self) -> Option<String> {
        None
    }

    /// The version of the item that every replica it has recorded since `forget_before` holds, as of their last
    /// record: an item's history may be trimmed up to it (design §4.2). `None` when it can't tell, as a transport that
    /// keeps no history can't: its items are never trimmed.
    ///
    /// # Errors
    /// What the transport can't read.
    fn trim_floor(
        &mut self,
        id: ItemId,
        forget_before: i64,
    ) -> Result<Option<Version>, TransportError> {
        let _ = (id, forget_before);
        Ok(None)
    }
}

/// A transport lent for one sync: a store's attached one.
impl<T: Transport + ?Sized> Transport for &mut T {
    fn list(&mut self) -> Result<Vec<RemoteItem>, TransportError> {
        (**self).list()
    }

    fn fetch(&mut self, id: ItemId) -> Result<Vec<u8>, TransportError> {
        (**self).fetch(id)
    }

    fn strays(&self) -> Vec<RemoteItem> {
        (**self).strays()
    }

    fn fetch_stray(&mut self, id: ItemId) -> Result<Vec<u8>, TransportError> {
        (**self).fetch_stray(id)
    }

    fn store(
        &mut self,
        id: ItemId,
        document: &[u8],
        version: &Version,
        expected: Option<&Version>,
    ) -> Result<(), TransportError> {
        (**self).store(id, document, version, expected)
    }

    fn finish(&mut self, record: &ReplicaRecord) -> Result<Vec<ReplicaId>, TransportError> {
        (**self).finish(record)
    }

    fn list_beating(&mut self, heartbeat: &dyn Fn()) -> Result<Vec<RemoteItem>, TransportError> {
        (**self).list_beating(heartbeat)
    }

    fn finish_beating(
        &mut self,
        record: &ReplicaRecord,
        heartbeat: &dyn Fn(),
    ) -> Result<Vec<ReplicaId>, TransportError> {
        (**self).finish_beating(record, heartbeat)
    }

    fn last_revision(&self) -> Option<String> {
        (**self).last_revision()
    }

    fn trim_floor(
        &mut self,
        id: ItemId,
        forget_before: i64,
    ) -> Result<Option<Version>, TransportError> {
        (**self).trim_floor(id, forget_before)
    }
}

/// What a store tells its transport about itself at the end of a sync.
#[derive(Debug, Clone)]
pub struct ReplicaRecord {
    pub replica: ReplicaId,
    /// When the sync ran: milliseconds since the Unix epoch.
    pub time: i64,
    /// Whether the store merged every item the transport listed: only then does it hold all the transport had, and
    /// only then may the transport record that.
    pub merged_all: bool,
    /// Replicas last recorded before this time are dropped from the record (90 days by default).
    pub forget_before: i64,
}

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum TransportError {
    #[error("another replica stored the item since it was listed")]
    Conflict,
    #[error("a stored version can't be read")]
    MalformedVersion,
    #[error("the transport: {0}")]
    Io(#[from] std::io::Error),
    /// The transport's store was written in a format, or with a layout, this sidedb doesn't know: it neither reads nor
    /// writes it, and says to upgrade.
    #[error(
        "the remote store is format {found} with fan-out {fan_out}: this sidedb knows format {supported} with fan-out 2; upgrade sidedb"
    )]
    UnsupportedStore {
        found: u64,
        fan_out: u64,
        supported: u64,
    },
    /// The transport's store was written with a later Loro (design §4.3): this sidedb pulls from it, and never pushes.
    #[error(
        "the remote store was written with Loro {found}, later than this sidedb's {supported}: it's read, never written; upgrade sidedb to push"
    )]
    NewerDocumentFormat { found: String, supported: String },
    /// A git command failed: its arguments and what it printed on stderr, never item text.
    #[error("git {command}: {stderr}")]
    Git { command: String, stderr: String },
    /// A revision [`Database::at`](crate::Database::at) doesn't read the database at: the one asked for, and why.
    #[error("{rev}: {reason}")]
    Revision {
        rev: String,
        reason: RevisionRefusal,
    },
}

impl TransportError {
    /// What kind of failure a sync that ended in this error is.
    #[must_use]
    pub fn failure_kind(&self) -> SyncFailureKind {
        use std::io::ErrorKind;
        match self {
            Self::Git { command, stderr } => git::failure_kind(command, stderr),
            Self::Io(error) => match error.kind() {
                ErrorKind::ConnectionRefused
                | ErrorKind::ConnectionReset
                | ErrorKind::ConnectionAborted
                | ErrorKind::NotConnected
                | ErrorKind::HostUnreachable
                | ErrorKind::NetworkUnreachable
                | ErrorKind::NetworkDown
                | ErrorKind::TimedOut => SyncFailureKind::Unreachable,
                _ => SyncFailureKind::Other,
            },
            _ => SyncFailureKind::Other,
        }
    }
}

/// Why [`Database::at`](crate::Database::at) refused a revision (design §4.5).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum RevisionRefusal {
    /// Neither hex digits, as a sync's ID is, nor a name git accepts under `refs/tags/`: it never reaches git.
    #[error("neither a sync's ID nor a valid tag name")]
    Malformed,
    /// No sync has that ID, or the source has no tag of that name.
    #[error("no such sync or tag")]
    Unknown,
    /// A revision outside the database's history: another database's, read only through a tag naming it.
    #[error("the revision isn't in {data_ref}'s history")]
    OutsideHistory { data_ref: String },
    /// A revision that holds no sidedb store (`store.json` at its root), so isn't a database's.
    #[error("its tree holds no sidedb store (store.json)")]
    NoStore,
}

/// How much a sync takes in from a transport before it refuses (design §5), and when it trims history (§4.2).
#[derive(Debug, Clone, Copy)]
pub struct SyncLimits {
    /// The largest document it imports.
    pub document_bytes: usize,
    /// The most it fetches in one sync; the items past it wait for the next.
    pub pull_bytes: usize,
    /// A document it pushes is trimmed when its snapshot is larger than this, as far as the transport's
    /// [`Transport::trim_floor`] allows.
    pub history_bytes: usize,
    /// A trim keeps the item's unsettled clashes (ADR-010), unless its snapshot is larger than this.
    pub clash_history_bytes: usize,
    /// A replica the transport hasn't recorded for this long is dropped, and no longer holds trims back.
    pub replica_ttl: Duration,
}

impl Default for SyncLimits {
    fn default() -> Self {
        Self {
            document_bytes: 16 << 20,
            pull_bytes: 256 << 20,
            history_bytes: 1 << 20,
            clash_history_bytes: 8 << 20,
            replica_ttl: Duration::from_hours(90 * 24),
        }
    }
}

/// What one sync did.
#[derive(Debug, Default, serde::Serialize)]
pub struct SyncReport {
    /// Items whose changes from the transport were merged.
    pub pulled: Vec<ItemId>,
    /// Items whose document was stored to the transport.
    pub pushed: Vec<ItemId>,
    /// The clashes it brought to this replica that no rule settled (design §3.3): those listed already aren't here.
    /// [`Clashes::list`](crate::Clashes::list) gives all of them.
    pub clashes: Vec<Clash>,
    /// Items the transport offered that weren't imported, and why; the rest of the sync went on.
    pub refused: Vec<RefusedItem>,
    /// Items left for the next sync: past the pull limit, or stored by another replica while this one pushed.
    pub deferred: Vec<ItemId>,
    /// Items whose history this sync trimmed (design §4.2), here and in what it pushed.
    pub trimmed: Vec<ItemId>,
    /// Replicas the transport dropped from its record: unseen for 90 days (design §4.2). An edit such a replica
    /// made before then may be refused as [`Refusal::TooFarBehind`] when it syncs.
    pub dropped_replicas: Vec<ReplicaId>,
}

/// An item a sync didn't import.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct RefusedItem {
    pub item: ItemId,
    pub reason: Refusal,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Refusal {
    /// Larger than the largest document a sync imports, `limit` (16 MiB; design §5).
    TooLarge { bytes: usize, limit: usize },
    /// Not a Loro document, or one whose checksum or encoding is broken.
    Corrupt,
    /// A document, but not of the item it's stored as: another item's, or none's.
    WrongItem,
    /// One side's history was trimmed past changes the other lacks (design §4.2): a replica too far behind, dropped
    /// from the transport's record or never recorded, made changes before the trim. Neither copy is changed and
    /// nothing is lost: this store keeps its own, and doesn't push it over the transport's.
    TooFarBehind,
}

/// As its text: why, in words.
impl serde::Serialize for Refusal {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooLarge { bytes, limit } => {
                write!(
                    f,
                    "its document is {bytes} bytes, over the limit of {limit}"
                )
            }
            Self::Corrupt => f.write_str("its document is corrupt"),
            Self::WrongItem => f.write_str("its document holds another item"),
            Self::TooFarBehind => {
                f.write_str("one side's history was trimmed past the other's changes")
            }
        }
    }
}

impl Refusal {
    /// The refusal as text, as the change log keeps it.
    pub(crate) fn encode(&self) -> String {
        match self {
            Self::TooLarge { bytes, limit } => format!("too_large:{bytes}:{limit}"),
            Self::Corrupt => "corrupt".to_owned(),
            Self::WrongItem => "wrong_item".to_owned(),
            Self::TooFarBehind => "too_far_behind".to_owned(),
        }
    }

    /// The refusal [`Refusal::encode`] wrote; `None` for text it didn't write.
    pub(crate) fn decode(text: &str) -> Option<Self> {
        let mut parts = text.splitn(3, ':');
        Some(match (parts.next()?, parts.next(), parts.next()) {
            ("too_large", Some(bytes), Some(limit)) => Self::TooLarge {
                bytes: bytes.parse().ok()?,
                limit: limit.parse().ok()?,
            },
            ("corrupt", None, None) => Self::Corrupt,
            ("wrong_item", None, None) => Self::WrongItem,
            ("too_far_behind", None, None) => Self::TooFarBehind,
            _ => return None,
        })
    }
}
