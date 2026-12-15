//! Sync (design §3): what a transport does, and what a sync reports.
//!
//! A transport holds one document per item, each with its version. [`Store::sync`](crate::Store::sync) pulls every
//! item the transport has changes for, checks each document before it imports it, merges, and pushes every item it
//! has changes for.

mod folder;
mod git;

use std::fmt;

use loro::VersionVector;

use crate::{ItemId, Scalar};

pub use folder::FolderTransport;
pub use git::GitTransport;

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
    /// sync. A transport that writes each store as it comes has nothing to do.
    ///
    /// # Errors
    /// [`TransportError::Conflict`] when another replica wrote in between: the sync pulls and pushes again.
    fn finish(&mut self) -> Result<(), TransportError> {
        Ok(())
    }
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
    /// A git command failed: its arguments and what it printed on stderr, never item text.
    #[error("git {command}: {stderr}")]
    Git { command: String, stderr: String },
}

/// How much a sync takes in from a transport before it refuses (design §5).
#[derive(Debug, Clone, Copy)]
pub struct SyncLimits {
    /// The largest document it imports.
    pub document_bytes: usize,
    /// The most it fetches in one sync; the items past it wait for the next.
    pub pull_bytes: usize,
}

impl Default for SyncLimits {
    fn default() -> Self {
        Self {
            document_bytes: 16 << 20,
            pull_bytes: 256 << 20,
        }
    }
}

/// What one sync did.
#[derive(Debug, Default)]
pub struct SyncReport {
    /// Items whose changes from the transport were merged.
    pub pulled: Vec<ItemId>,
    /// Items whose document was stored to the transport.
    pub pushed: Vec<ItemId>,
    /// Scalar fields both sides wrote since they last agreed: Loro kept one value, arbitrarily (design §3.3).
    pub concurrent_writes: Vec<ConcurrentWrite>,
    /// Items the transport offered that weren't imported, and why; the rest of the sync went on.
    pub refused: Vec<RefusedItem>,
    /// Items left for the next sync: past the pull limit, or stored by another replica while this one pushed.
    pub deferred: Vec<ItemId>,
}

/// A field both replicas wrote concurrently, with each side's value and the one the merge kept; `None` is a field
/// unset.
#[derive(Debug, Clone, PartialEq)]
pub struct ConcurrentWrite {
    pub item: ItemId,
    pub field: String,
    pub ours: Option<Scalar>,
    pub theirs: Option<Scalar>,
    pub kept: Option<Scalar>,
}

/// An item a sync didn't import.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefusedItem {
    pub item: ItemId,
    pub reason: Refusal,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Refusal {
    /// Larger than [`SyncLimits::document_bytes`].
    TooLarge { bytes: usize, limit: usize },
    /// Not a Loro document, or one whose checksum or encoding is broken.
    Corrupt,
    /// A document, but not of the item it's stored as: another item's, or none's.
    WrongItem,
}
