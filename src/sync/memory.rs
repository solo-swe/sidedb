//! The in-memory remote (ADR-006): what the replicas of one [`InMemoryRepository`](crate::InMemoryRepository)
//! push to and pull from, held in the process's memory. Nothing on disk, no git, no process, no network.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};

use super::{RemoteItem, ReplicaRecord, RevisionRefusal, Transport, TransportError, Version};
use crate::clock::{Clock, SystemClock};
use crate::{Author, DatabaseRevision, ItemId, ReplicaId};

/// The documents of one database, by item.
type Documents = BTreeMap<ItemId, (Vec<u8>, Version)>;

/// Every database the replicas share, by name: each item's document and its version, as the last push left them, and
/// each push before, as git keeps a database's ref's commits.
#[derive(Debug, Default)]
pub(crate) struct MemoryRemote {
    databases: BTreeMap<String, Documents>,
    /// Each database's pushes, oldest first.
    commits: BTreeMap<String, Vec<MemoryCommit>>,
    /// How many pushes it took in, every database's: the next one's ID.
    pushes: u64,
}

/// Every document of a database as one commit left them, unchecked, and that commit's ID.
#[derive(Debug)]
pub(crate) struct CommitSnapshot {
    pub(crate) commit: String,
    pub(crate) documents: Vec<(ItemId, Vec<u8>)>,
}

/// One push: what [`MemoryRemote::log`] lists of it, and every document as it left them.
#[derive(Debug)]
struct MemoryCommit {
    commit: DatabaseRevision,
    documents: Documents,
}

impl MemoryRemote {
    /// A remote holding one database, `name`, of `documents` as they are: their versions read from them.
    pub(crate) fn holding(name: &str, documents: Vec<(ItemId, Vec<u8>)>) -> Self {
        let documents = documents
            .into_iter()
            .map(|(id, bytes)| {
                let version = super::git::version_of_blob(&bytes);
                (id, (bytes, version))
            })
            .collect();
        Self {
            databases: BTreeMap::from([(name.to_owned(), documents)]),
            ..Self::default()
        }
    }

    /// The names of the databases it holds an item of: those a replica pushed to.
    pub(crate) fn names(&self) -> impl Iterator<Item = &str> {
        self.databases
            .iter()
            .filter(|(_, items)| !items.is_empty())
            .map(|(name, _)| name.as_str())
    }

    /// The database `name`'s pushes, newest first, at most `limit` of them; only those before the push `after`, when
    /// it's given.
    ///
    /// # Errors
    /// [`TransportError::Revision`] for an `after` that isn't the ID of one.
    pub(crate) fn log(
        &self,
        name: &str,
        limit: usize,
        after: Option<&str>,
    ) -> Result<Vec<DatabaseRevision>, TransportError> {
        let mut pushes = self.commits.get(name).map_or(&[][..], Vec::as_slice);
        if let Some(rev) = after {
            let at = pushes
                .iter()
                .position(|pushed| pushed.commit.id == rev)
                .ok_or_else(|| TransportError::Revision {
                    rev: rev.to_owned(),
                    reason: RevisionRefusal::Unknown,
                })?;
            pushes = &pushes[..at];
        }
        Ok(pushes
            .iter()
            .rev()
            .take(limit)
            .map(|pushed| pushed.commit.clone())
            .collect())
    }

    /// The push `rev` names among the database `name`'s, by its ID or the start of it, and every document as it left
    /// them. A memory remote has no tags.
    ///
    /// # Errors
    /// [`TransportError::Revision`] for a `rev` that names none of them, or several.
    pub(crate) fn documents_at(
        &self,
        name: &str,
        rev: &str,
    ) -> Result<CommitSnapshot, TransportError> {
        let mut found = self
            .commits
            .get(name)
            .into_iter()
            .flatten()
            .filter(|pushed| pushed.commit.id.starts_with(rev));
        match (found.next(), found.next()) {
            (Some(pushed), None) => Ok(CommitSnapshot {
                commit: pushed.commit.id.clone(),
                documents: pushed
                    .documents
                    .iter()
                    .map(|(id, (bytes, _))| (*id, bytes.clone()))
                    .collect(),
            }),
            _ => Err(TransportError::Revision {
                rev: rev.to_owned(),
                reason: RevisionRefusal::Unknown,
            }),
        }
    }
}

/// The remote shared by a repository's replicas.
pub(crate) type RemoteHandle = Arc<Mutex<MemoryRemote>>;

/// One database of a [`RemoteHandle`], as one replica syncs with it. A push lands whole at the sync's end, as a git
/// push does: until then the remote holds what it held.
#[derive(Debug)]
pub(crate) struct MemoryTransport {
    remote: RemoteHandle,
    name: String,
    /// Each item stored since the list: its document, its version, and the version the remote held then.
    staged: Vec<StagedItem>,
    /// Who its pushes are by, as a git push's commit names the clone's git user.
    author: Option<Author>,
    /// Its pushes' message.
    message: String,
}

#[derive(Debug)]
struct StagedItem {
    id: ItemId,
    document: Vec<u8>,
    version: Version,
    expected: Option<Version>,
}

impl MemoryTransport {
    pub(crate) fn new(remote: RemoteHandle, name: &str) -> Self {
        Self {
            remote,
            name: name.to_owned(),
            staged: Vec::new(),
            author: None,
            message: "sidedb sync".to_owned(),
        }
    }

    /// The transport, its pushes by `author`.
    pub(crate) fn authored_by(mut self, author: Option<Author>) -> Self {
        self.author = author;
        self
    }

    /// The transport, its pushes with `message`.
    pub(crate) fn with_message(mut self, message: Option<&str>) -> Self {
        if let Some(message) = message {
            message.clone_into(&mut self.message);
        }
        self
    }

    /// The database's items, under the remote's lock.
    fn with<T>(&self, f: impl FnOnce(&mut Documents) -> T) -> T {
        // A replica that panicked mid-sync left the map whole: every change to it is one insert
        let mut remote = self.remote.lock().unwrap_or_else(PoisonError::into_inner);
        f(remote.databases.entry(self.name.clone()).or_default())
    }
}

impl Transport for MemoryTransport {
    fn list(&mut self) -> Result<Vec<RemoteItem>, TransportError> {
        self.staged.clear();
        Ok(self.with(|items| {
            items
                .iter()
                .map(|(id, (_, version))| RemoteItem {
                    id: *id,
                    version: version.clone(),
                })
                .collect()
        }))
    }

    fn fetch(&mut self, id: ItemId) -> Result<Vec<u8>, TransportError> {
        self.with(|items| items.get(&id).map(|(bytes, _)| bytes.clone()))
            .ok_or_else(|| std::io::Error::other(format!("no item {id}")).into())
    }

    fn store(
        &mut self,
        id: ItemId,
        document: &[u8],
        version: &Version,
        expected: Option<&Version>,
    ) -> Result<(), TransportError> {
        if self
            .with(|items| items.get(&id).map(|(_, v)| v.clone()))
            .as_ref()
            != expected
        {
            return Err(TransportError::Conflict);
        }
        self.staged.push(StagedItem {
            id,
            document: document.to_vec(),
            version: version.clone(),
            expected: expected.cloned(),
        });
        Ok(())
    }

    /// Lands every store at once, or none when another replica's push changed one of them since: the sync then pulls
    /// and pushes again.
    fn finish(&mut self, _record: &ReplicaRecord) -> Result<Vec<ReplicaId>, TransportError> {
        let staged = std::mem::take(&mut self.staged);
        if staged.is_empty() {
            return Ok(Vec::new());
        }
        // A replica that panicked mid-sync left the remote whole: a push lands under one lock
        let mut remote = self.remote.lock().unwrap_or_else(PoisonError::into_inner);
        let items = remote.databases.entry(self.name.clone()).or_default();
        if staged
            .iter()
            .any(|item| items.get(&item.id).map(|(_, v)| v) != item.expected.as_ref())
        {
            return Err(TransportError::Conflict);
        }
        let mut changed: Vec<ItemId> = staged
            .iter()
            .map(|item| item.id)
            // The database's own record is sidedb's, never an item (design §3.6)
            .filter(|id| *id != ItemId::DATABASE)
            .collect();
        changed.sort();
        changed.dedup();
        for item in staged {
            items.insert(item.id, (item.document, item.version));
        }
        let documents = items.clone();
        remote.pushes += 1;
        let commit = DatabaseRevision {
            id: push_id(remote.pushes),
            // To the second, as a git commit's time is
            time: SystemClock.now_millis() / 1000 * 1000,
            author: self.author.clone(),
            message: self.message.trim_end_matches('\n').to_owned(),
            items: changed,
        };
        remote
            .commits
            .entry(self.name.clone())
            .or_default()
            .push(MemoryCommit { commit, documents });
        Ok(Vec::new())
    }
}

/// The ID of the `n`th push: 40 hex digits as a git commit's, its start spread as a hash's, so a few of them name one
/// push as an abbreviated git ID does; its end is `n`, so no two pushes share one.
fn push_id(n: u64) -> String {
    // SplitMix64's finalizer
    let mut mixed = n.wrapping_add(0x9e37_79b9_7f4a_7c15);
    mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    mixed ^= mixed >> 31;
    format!("{mixed:016x}{n:024x}")
}

#[cfg(test)]
mod tests;
