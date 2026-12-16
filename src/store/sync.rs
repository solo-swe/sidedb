//! A sync between a store and a transport (design §3.1), and the merge of one document into the store.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use loro::{
    ContainerID, ContainerType, ExportMode, JsonMapOp, JsonOpContent, LoroDoc, VersionVector,
};
use rusqlite::{Transaction, TransactionBehavior};

use super::deletion::{self, DeletionRecord};
use super::{Committer, Store, db, derive, migrate, put_in_all};
use crate::changes::ChangeSource;
use crate::item::FIELDS;
use crate::sync::{
    ConcurrentWrite, Refusal, RefusedItem, ReplicaRecord, SyncLimits, SyncReport, Transport,
    TransportError, Version,
};
use crate::{Error, Item, ItemId, Result, Scalar, Schema, Value};

/// How many times a sync pulls and pushes again when another replica's push beats its own.
const PUSH_ATTEMPTS: u32 = 3;

impl Store {
    /// Pulls every item `transport` has changes for, merges them, and pushes every item this store has changes for,
    /// with the default [`SyncLimits`].
    ///
    /// # Errors
    /// [`Error::Transport`](crate::Error::Transport) when the transport fails, also when it refuses a push to a remote
    /// store a later Loro wrote; [`Error::Sqlite`](crate::Error::Sqlite) when the store's file does;
    /// [`Error::NewerLoro`](crate::Error::NewerLoro) for a store a later Loro wrote, before anything is pulled. What was
    /// merged before a failure stays merged.
    pub fn sync(&mut self, transport: &mut dyn Transport) -> Result<SyncReport> {
        self.sync_with(transport, SyncLimits::default())
    }

    /// [`Store::sync`] with other limits on what it takes in.
    ///
    /// Each document is checked before it's imported: its size, its header and checksum, and that it is the item it's
    /// stored as. One that fails is refused and reported, and the sync goes on. An item whose document wasn't
    /// imported isn't pushed: the transport's copy has changes this store lacks.
    ///
    /// # Errors
    /// As [`Store::sync`].
    pub fn sync_with(
        &mut self,
        transport: &mut dyn Transport,
        limits: SyncLimits,
    ) -> Result<SyncReport> {
        // A merge writes to the store as much as a put does
        self.writable()?;
        // It counts as the schedule's attempt (design §3.5), and its outcome goes in the file
        db::record_attempt(&self.conn, self.clock.now_millis())?;
        self.recorded_sync(transport, limits)
    }

    /// Puts what a sync refused in the change log, so a store waiting on the file hears of it too (design §3.5).
    fn log_refusals(&self, refused: &[RefusedItem]) -> Result<()> {
        if refused.is_empty() {
            return Ok(());
        }
        let time = self.clock.now_millis();
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        for refused in refused {
            let kind = db::kind_of(&tx, refused.item)?;
            db::log_refusal(&tx, refused.item, kind.as_ref(), &refused.reason, time)?;
        }
        tx.commit()?;
        Ok(())
    }

    /// The sync itself, its outcome left to the caller to record.
    pub(super) fn unrecorded_sync(
        &mut self,
        transport: &mut dyn Transport,
        limits: SyncLimits,
    ) -> Result<SyncReport> {
        let mut report = SyncReport::default();
        let now = self.clock.now_millis();
        let ttl = i64::try_from(limits.replica_ttl.as_millis()).unwrap_or(i64::MAX);
        let forget_before = now.saturating_sub(ttl);
        for attempt in 1..=PUSH_ATTEMPTS {
            let (this, merged_all) = self.sync_once(transport, limits, forget_before)?;
            report.pulled.extend(this.pulled);
            report.concurrent_writes.extend(this.concurrent_writes);
            report.refused.extend(this.refused);
            report.trimmed.extend(this.trimmed);
            let record = ReplicaRecord {
                replica: self.replica,
                time: now,
                merged_all,
                forget_before,
            };
            match transport.finish(&record) {
                Ok(dropped) => {
                    report.pushed = this.pushed;
                    report.deferred = this.deferred;
                    report.dropped_replicas = dropped;
                    break;
                }
                // Another replica pushed in between: pull its changes and push again
                Err(TransportError::Conflict) if attempt < PUSH_ATTEMPTS => {}
                Err(TransportError::Conflict) => {
                    report.deferred = this.deferred;
                    report.deferred.extend(this.pushed);
                }
                Err(e) => return Err(e.into()),
            }
        }
        report.pulled.sort();
        report.pulled.dedup();
        report.trimmed.sort();
        report.trimmed.dedup();
        // The database's record is sidedb's own, never an item the application reads
        for ids in [&mut report.pulled, &mut report.pushed, &mut report.deferred] {
            ids.retain(|id| *id != ItemId::DATABASE);
        }
        Ok(report)
    }

    /// Merges a pulled set-aside document, or the database's record, into its set-aside copy; after the record, applies
    /// what it now says (design §3.6).
    fn pull_set_aside(&mut self, id: ItemId, bytes: &[u8], report: &mut SyncReport) -> Result<()> {
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        match deletion::merge_set_aside(&tx, id, bytes)? {
            Ok(()) => {
                tx.commit()?;
                report.pulled.push(id);
            }
            Err(reason) => report.refused.push(RefusedItem { item: id, reason }),
        }
        if id == ItemId::DATABASE {
            self.reconcile(ChangeSource::Pull)?;
        }
        Ok(())
    }

    /// The application's answer to the concurrent writes, written as this store's own changes and pushed with them.
    fn resolve(&mut self, writes: &[ConcurrentWrite]) -> Result<()> {
        if let Some(hook) = self.schema.derive_hook()
            && !writes.is_empty()
        {
            let resolutions = hook.resolve(writes);
            if !resolutions.is_empty() {
                let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
                put_in_all(
                    &tx,
                    &self.schema,
                    (self.committer(), ChangeSource::Resolve),
                    resolutions,
                )?;
                tx.commit()?;
            }
        }
        Ok(())
    }

    /// One pull and push; with whether it merged every item the transport listed.
    fn sync_once(
        &mut self,
        transport: &mut dyn Transport,
        limits: SyncLimits,
        forget_before: i64,
    ) -> Result<(SyncReport, bool)> {
        // In line with the database's record first: a deletion or restore another process wrote (design §3.6)
        self.reconcile(ChangeSource::Pull)?;
        let mut report = SyncReport::default();
        let remote: HashMap<ItemId, Version> = transport
            .list()?
            .into_iter()
            .map(|item| (item.id, item.version))
            .collect();
        let local: HashMap<ItemId, VersionVector> =
            db::synced_versions(&self.conn)?.into_iter().collect();

        let mut pull: Vec<_> = remote
            .iter()
            .filter(|(id, theirs)| {
                local
                    .get(id)
                    .is_none_or(|ours| !ours.includes_vv(&theirs.0))
            })
            .map(|(id, _)| *id)
            .collect();
        // In ID order, which puts the database's record (the nil ID) first: what it says applies before any item it
        // names is merged
        pull.sort();
        let mut set_aside = DeletionRecord::read(&self.conn)?.set_aside();
        let mut fetched = 0_usize;
        for id in pull {
            let bytes = transport.fetch(id)?;
            if bytes.len() > limits.document_bytes {
                report.refused.push(RefusedItem {
                    item: id,
                    reason: Refusal::TooLarge {
                        bytes: bytes.len(),
                        limit: limits.document_bytes,
                    },
                });
                continue;
            }
            if fetched.saturating_add(bytes.len()) > limits.pull_bytes {
                report.deferred.push(id);
                continue;
            }
            fetched += bytes.len();
            if id == ItemId::DATABASE || set_aside.contains(&id) {
                self.pull_set_aside(id, &bytes, &mut report)?;
                if id == ItemId::DATABASE {
                    set_aside = DeletionRecord::read(&self.conn)?.set_aside();
                }
                continue;
            }
            let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
            match merge_document(&tx, &self.schema, id, &bytes, self.committer())? {
                Ok(writes) => {
                    tx.commit()?;
                    report.pulled.push(id);
                    report.concurrent_writes.extend(writes);
                }
                Err(reason) => report.refused.push(RefusedItem { item: id, reason }),
            }
        }

        self.log_refusals(&report.refused)?;
        self.resolve(&report.concurrent_writes)?;
        let merged_all = report.refused.is_empty() && report.deferred.is_empty();

        for (id, ours) in db::synced_versions(&self.conn)? {
            let theirs = remote.get(&id);
            let requested = self.trim_requests.contains(&id);
            match theirs {
                Some(theirs) if theirs.0.includes_vv(&ours) && !requested => continue,
                // It has changes this store didn't import (refused or deferred): storing ours would drop them
                Some(theirs) if !ours.includes_vv(&theirs.0) => continue,
                _ => {}
            }
            // A set-aside document is pushed whole, never trimmed: it's kept for a restore
            let (mut doc, trimmable) = match db::load(&self.conn, id)? {
                Some(doc) => (doc, true),
                None => match db::load_set_aside(&self.conn, id)? {
                    Some(doc) => (doc, false),
                    None => continue,
                },
            };
            let mut snapshot = doc.export(ExportMode::snapshot())?;
            if trimmable && (requested || snapshot.len() > limits.history_bytes) {
                if let Some(trimmed) = trimmed_document(transport, &doc, id, forget_before)? {
                    let tx =
                        Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
                    db::replace_document(&tx, id, &trimmed)?;
                    tx.commit()?;
                    snapshot = trimmed.export(ExportMode::snapshot())?;
                    doc = trimmed;
                    report.trimmed.push(id);
                }
                self.trim_requests.remove(&id);
            }
            match transport.store(id, &snapshot, &Version(doc.oplog_vv()), theirs) {
                Ok(()) => report.pushed.push(id),
                Err(TransportError::Conflict) => report.deferred.push(id),
                Err(e) => return Err(e.into()),
            }
        }
        Ok((report, merged_all))
    }
}

/// The document trimmed (design §4.2) as far as every replica the transport recorded holds: a shallow snapshot at the
/// version they all have, which keeps the state and every change after it. `None` when the transport can't tell how
/// far, or the document is trimmed that far already.
fn trimmed_document(
    transport: &mut dyn Transport,
    doc: &LoroDoc,
    id: ItemId,
    forget_before: i64,
) -> Result<Option<LoroDoc>> {
    let Some(floor) = transport.trim_floor(id, forget_before)? else {
        return Ok(None);
    };
    // Never past this replica's own version
    let ours = doc.oplog_vv();
    let mut at = VersionVector::new();
    for (peer, counter) in floor.0.iter() {
        let held = ours.get(peer).copied().unwrap_or(0).min(*counter);
        if held > 0 {
            at.insert(*peer, held);
        }
    }
    // A trimmed document starts at its root: the floor must hold it, and a floor at it trims nothing more. Compared by
    // frontiers: `shallow_since_vv` leaves the root's own changes out
    let root = doc.is_shallow().then(|| doc.shallow_since_frontiers());
    if let Some(root) = &root
        && !root.iter().all(|id| at.includes_id(id))
    {
        return Ok(None);
    }
    let frontiers = doc.vv_to_frontiers(&at);
    if frontiers.is_empty() || root.as_ref() == Some(&frontiers) {
        return Ok(None);
    }
    let trimmed = LoroDoc::new();
    trimmed.import(&doc.export(ExportMode::shallow_snapshot(&frontiers))?)?;
    Ok(Some(trimmed))
}

#[cfg(test)]
mod tests;

/// Merges another replica's document of item `id` into the store: checked first, then imported, migrated (design
/// §2.6), written with its index rows, and its concurrent writes found. `Ok(Err(_))` when it's refused, with nothing
/// written.
///
/// The migration runs from the item's version when it's below its kind's, and from the lowest version among the
/// commits this import brought when that is lower: an older writer's edit made after the migration, which the steps
/// move into the new shape. The migration's commit is `committer`'s, so the sync pushes it.
pub(crate) fn merge_document(
    tx: &Transaction<'_>,
    schema: &Schema,
    id: ItemId,
    bytes: &[u8],
    committer: Committer,
) -> Result<Result<Vec<ConcurrentWrite>, Refusal>> {
    let incoming = match crate::sync::checked_document(id, bytes) {
        Ok((incoming, _)) => incoming,
        Err(refusal) => return Ok(Err(refusal)),
    };
    let theirs = incoming.oplog_vv();

    let ours = db::load(tx, id)?;
    let before = ours.as_ref().map(LoroDoc::oplog_vv);
    let mut doc = ours.unwrap_or_default();
    match doc.import(bytes) {
        Ok(status) if status.pending.is_none() => {}
        // Changes that depend on history one side trimmed (design §4.2): Loro applies none of them
        Ok(_) | Err(loro::LoroError::ImportUpdatesThatDependsOnOutdatedVersion) => {
            return Ok(Err(Refusal::TooFarBehind));
        }
        Err(_) => return Ok(Err(Refusal::Corrupt)),
    }
    // A trimmed document this replica has nothing to add to replaces its own whole, so its history is trimmed too
    let mut loaded = before.as_ref();
    if incoming.is_shallow()
        && before
            .as_ref()
            .is_some_and(|before| theirs.includes_vv(before))
    {
        doc = incoming;
        loaded = None;
    }
    let pulled = Item::read(id, &doc)?;
    let version = pulled.schema_version();
    let mut migrated = false;
    if let Some(kind_schema) = schema.get(pulled.kind())
        && version <= kind_schema.schema_version()
    {
        let from = migrate::lowest_stamp(&doc, before.as_ref())
            .map_or(version, |lowest| lowest.min(version));
        // A step failing is the application's bug: that item is refused, and the sync goes on (design §3.5). The steps
        // ran on the document in memory, so nothing of it is written
        migrated = match migrate::migrate(tx, &doc, id, (schema, kind_schema), from, committer) {
            Ok(migrated) => migrated,
            Err(Error::MigrationStep { step, cause, .. }) => {
                return Ok(Err(Refusal::Migration {
                    step,
                    error: cause.to_string(),
                }));
            }
            Err(Error::MigrationWrite { step, write, .. }) => {
                return Ok(Err(Refusal::Migration {
                    step,
                    error: format!("a step may not write {write}"),
                }));
            }
            Err(e) => return Err(e),
        };
    }
    let item = Item::read(id, &doc)?;
    let writes = match &before {
        Some(before) if !before.includes_vv(&theirs) && !theirs.includes_vv(before) => {
            concurrent_writes(&doc, &item, before, &theirs)?
        }
        _ => Vec::new(),
    };
    let former_targets = db::write(
        tx,
        &db::ItemRow {
            item: &item,
            doc: &doc,
            loaded,
            schema: schema.get(item.kind()),
            source: ChangeSource::Pull,
            time: committer.millis,
        },
    )?;
    db::log_conflicts(tx, id, &writes)?;
    if migrated {
        db::log_change(tx, &item, ChangeSource::Migration, committer.millis)?;
    }
    let mut changed: BTreeSet<ItemId> = former_targets.into_iter().collect();
    changed.insert(id);
    derive::refresh(tx, schema, &changed)?;
    Ok(Ok(writes))
}

/// The scalar fields both sides wrote since they last agreed (design §3.3), to different values: one side's changes are
/// those in its version but not in the other's, read from the merged document's history. Both sides writing the same
/// value, as two replicas migrating one item do (§2.6), is agreement, not a conflict.
fn concurrent_writes(
    doc: &LoroDoc,
    item: &Item,
    ours: &VersionVector,
    theirs: &VersionVector,
) -> Result<Vec<ConcurrentWrite>> {
    let our_writes = field_writes(doc, theirs, ours)?;
    let their_writes = field_writes(doc, ours, theirs)?;
    Ok(our_writes
        .into_iter()
        .filter_map(|(field, our_value)| {
            let their_value = their_writes.get(&field)?.clone();
            if their_value == our_value {
                return None;
            }
            let kept = match item.field(&field) {
                Some(Value::Scalar(scalar)) => Some(scalar.clone()),
                _ => None,
            };
            Some(ConcurrentWrite {
                item: item.id(),
                field,
                ours: our_value,
                theirs: their_value,
                kept,
            })
        })
        .collect())
}

/// Each scalar field the changes in `end` but not in `start` wrote, with the last value written (`None`: unset).
fn field_writes(
    doc: &LoroDoc,
    start: &VersionVector,
    end: &VersionVector,
) -> Result<BTreeMap<String, Option<Scalar>>> {
    let fields = ContainerID::new_root(FIELDS, ContainerType::Map);
    let mut writes = BTreeMap::new();
    let json = doc.export_json_updates_without_peer_compression(start, end)?;
    for change in json.changes {
        for op in change.ops {
            if op.container != fields {
                continue;
            }
            if let JsonOpContent::Map(map_op) = op.content {
                let (key, value) = match map_op {
                    JsonMapOp::Insert { key, value } => (key, Scalar::from_loro(&value)),
                    JsonMapOp::Delete { key } => (key, None),
                };
                writes.insert(key, value);
            }
        }
    }
    Ok(writes)
}
