//! A transport in memory for the store's unit tests: it fails, conflicts and records on cue.

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex};

use loro::LoroDoc;

use crate::sync::{RemoteItem, ReplicaRecord, Transport, Version};
use crate::{ItemId, ReplicaId, TransportError};

/// A transport in memory, counting what it's asked for
#[derive(Default)]
pub(crate) struct MemoryTransport {
    pub items: BTreeMap<ItemId, (Vec<u8>, Version)>,
    /// What replicas store in a place the database moved away from
    pub strays: BTreeMap<ItemId, (Vec<u8>, Version)>,
    pub lists: usize,
    pub fetches: usize,
    pub stores: usize,
    /// Items another replica "stores" between this one's list and store
    pub conflict_on: Option<ItemId>,
    pub failing: bool,
    pub staged: Vec<(ItemId, Vec<u8>, Version)>,
    /// Every record a sync finished with
    pub records: Vec<ReplicaRecord>,
    /// What `finish` answers, in turn; then that it dropped no replica
    pub finishes: VecDeque<Result<Vec<ReplicaId>, TransportError>>,
    /// The version every recorded replica holds, by item: how far an item may be trimmed
    pub floors: BTreeMap<ItemId, Version>,
    /// A store fails as a disk or a network can
    pub store_fails: bool,
    /// What `last_revision` answers
    pub commit: Option<String>,
    /// What another process does while a sync finishes, once
    pub during_finish: Option<Box<dyn FnOnce() + Send>>,
    /// What happens while a sync waits for its push to end, a heartbeat after each
    pub while_pushing: Vec<Box<dyn FnOnce() + Send>>,
}

fn remote_items(items: &BTreeMap<ItemId, (Vec<u8>, Version)>) -> Vec<RemoteItem> {
    let items = items.iter().map(|(id, (_, version))| RemoteItem {
        id: *id,
        version: version.clone(),
    });
    items.collect()
}

impl Transport for MemoryTransport {
    fn list(&mut self) -> Result<Vec<RemoteItem>, TransportError> {
        self.lists += 1;
        if self.failing {
            return Err(std::io::Error::other("offline").into());
        }
        Ok(remote_items(&self.items))
    }

    fn fetch(&mut self, id: ItemId) -> Result<Vec<u8>, TransportError> {
        self.fetches += 1;
        Ok(self.items[&id].0.clone())
    }

    fn strays(&self) -> Vec<RemoteItem> {
        remote_items(&self.strays)
    }

    fn fetch_stray(&mut self, id: ItemId) -> Result<Vec<u8>, TransportError> {
        self.fetches += 1;
        Ok(self.strays[&id].0.clone())
    }

    fn store(
        &mut self,
        id: ItemId,
        document: &[u8],
        version: &Version,
        expected: Option<&Version>,
    ) -> Result<(), TransportError> {
        if self.store_fails {
            return Err(std::io::Error::other("disk full").into());
        }
        if self.conflict_on == Some(id) || self.items.get(&id).map(|(_, v)| v) != expected {
            return Err(TransportError::Conflict);
        }
        self.stores += 1;
        self.staged.push((id, document.to_vec(), version.clone()));
        Ok(())
    }

    /// The stores since the list land only when the finish does, as a git push's
    fn finish(&mut self, record: &ReplicaRecord) -> Result<Vec<ReplicaId>, TransportError> {
        self.records.push(record.clone());
        if let Some(happens) = self.during_finish.take() {
            happens();
        }
        let staged = std::mem::take(&mut self.staged);
        let answer = self.finishes.pop_front().unwrap_or(Ok(Vec::new()));
        if answer.is_ok() {
            for (id, document, version) in staged {
                self.items.insert(id, (document, version));
            }
        }
        answer
    }

    fn last_revision(&self) -> Option<String> {
        self.commit.clone()
    }

    fn trim_floor(
        &mut self,
        id: ItemId,
        _forget_before: i64,
    ) -> Result<Option<Version>, TransportError> {
        Ok(self.floors.get(&id).cloned())
    }
}

impl MemoryTransport {
    /// Puts raw bytes in the item's place, as a hostile or broken replica could, with a version that claims news
    pub fn plant(&mut self, id: ItemId, bytes: Vec<u8>) {
        let doc = LoroDoc::new();
        doc.set_peer_id(0x5ad).unwrap();
        doc.get_map("x").insert("y", 1).unwrap();
        doc.commit();
        self.items.insert(id, (bytes, Version(doc.oplog_vv())));
    }
}

/// One memory transport several stores, or a store and its test, hold: a remote they share.
#[derive(Clone, Default)]
pub(crate) struct SharedTransport(pub Arc<Mutex<MemoryTransport>>);

impl SharedTransport {
    pub fn with<T>(&self, f: impl FnOnce(&mut MemoryTransport) -> T) -> T {
        f(&mut self.0.lock().unwrap())
    }
}

impl Transport for SharedTransport {
    fn list(&mut self) -> Result<Vec<RemoteItem>, TransportError> {
        self.with(MemoryTransport::list)
    }

    fn fetch(&mut self, id: ItemId) -> Result<Vec<u8>, TransportError> {
        self.with(|t| t.fetch(id))
    }

    fn store(
        &mut self,
        id: ItemId,
        document: &[u8],
        version: &Version,
        expected: Option<&Version>,
    ) -> Result<(), TransportError> {
        self.with(|t| t.store(id, document, version, expected))
    }

    fn finish(&mut self, record: &ReplicaRecord) -> Result<Vec<ReplicaId>, TransportError> {
        self.with(|t| t.finish(record))
    }

    fn finish_beating(
        &mut self,
        record: &ReplicaRecord,
        heartbeat: &dyn Fn(),
    ) -> Result<Vec<ReplicaId>, TransportError> {
        for happens in self.with(|t| std::mem::take(&mut t.while_pushing)) {
            happens();
            heartbeat();
        }
        self.finish(record)
    }

    fn last_revision(&self) -> Option<String> {
        self.with(|t| t.last_revision())
    }

    fn trim_floor(
        &mut self,
        id: ItemId,
        forget_before: i64,
    ) -> Result<Option<Version>, TransportError> {
        self.with(|t| t.trim_floor(id, forget_before))
    }
}
