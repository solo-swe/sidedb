//! The in-memory remote (ADR-006): what the replicas of one [`InMemoryRepository`](crate::api::InMemoryRepository)
//! push to and pull from, held in the process's memory. Nothing on disk, no git, no process, no network.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};

use super::{RemoteItem, ReplicaRecord, Transport, TransportError, Version};
use crate::{ItemId, ReplicaId};

/// Every database the replicas share, by name: each item's document and its version, as the last push left them.
#[derive(Debug, Default)]
pub(crate) struct MemoryRemote {
    databases: BTreeMap<String, BTreeMap<ItemId, (Vec<u8>, Version)>>,
}

impl MemoryRemote {
    /// The names of the databases it holds an item of: those a replica pushed to.
    pub(crate) fn names(&self) -> impl Iterator<Item = &str> {
        self.databases
            .iter()
            .filter(|(_, items)| !items.is_empty())
            .map(|(name, _)| name.as_str())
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
        }
    }

    /// The database's items, under the remote's lock.
    fn with<T>(&self, f: impl FnOnce(&mut BTreeMap<ItemId, (Vec<u8>, Version)>) -> T) -> T {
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
        self.with(|items| {
            if staged
                .iter()
                .any(|item| items.get(&item.id).map(|(_, v)| v) != item.expected.as_ref())
            {
                return Err(TransportError::Conflict);
            }
            for item in staged {
                items.insert(item.id, (item.document, item.version));
            }
            Ok(Vec::new())
        })
    }
}

#[cfg(test)]
mod tests;
