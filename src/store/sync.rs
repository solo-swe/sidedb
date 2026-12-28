//! A sync between a store and a transport (design §3.1), and the merge of one document into the store.

use std::collections::{BTreeMap, HashMap};

use loro::{ExportMode, LoroDoc, VersionVector};

use super::changes::SyncPulse;
use super::deletion;
use super::storage::StorageTransaction;
use super::{Committer, Store, derive, documents, put_in_all};
use crate::changes::ChangeSource;
use crate::clash::{self, FoundClash, RESOLUTION};
use crate::schema::Schema;
use crate::sync::{
    Refusal, RefusedItem, ReplicaRecord, SyncLimits, SyncReport, Transport, TransportError, Version,
};
use crate::{Change, Clash, Item, ItemId, Result, Scalar};

/// How many times a sync pulls and pushes again when another replica's push beats its own.
const PUSH_ATTEMPTS: u32 = 3;

impl Store {
    /// Pulls every item `transport` has changes for, merges them, and pushes every item this store has changes for,
    /// with the default [`SyncLimits`].
    ///
    /// # Errors
    /// [`Error::Transport`](crate::Error::Transport) when the transport fails, also when it refuses a push to a remote
    /// store a later Loro wrote; [`Error::Storage`](crate::Error::Storage) when the store's file does;
    /// [`Error::NewerDocumentFormat`](crate::Error::NewerDocumentFormat) for a store a later Loro wrote, before anything
    /// is pulled. What was merged before a failure stays merged.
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
        let now = self.clock.now_millis();
        let tx = self.storage.begin()?;
        let pulse = SyncPulse::new(tx.record_attempt(now)?, now);
        tx.commit()?;
        self.recorded_sync(transport, limits, &pulse)
    }

    /// Puts what a sync refused in the change log, so a store waiting on the file hears of it too (design §3.5).
    fn log_refusals(&self, refused: &[RefusedItem]) -> Result<()> {
        if refused.is_empty() {
            return Ok(());
        }
        let time = self.clock.now_millis();
        let tx = self.storage.begin()?;
        for refused in refused {
            let kind = tx.kind_of(refused.item)?;
            documents::log_refusal(&*tx, refused.item, kind.as_ref(), &refused.reason, time)?;
        }
        tx.commit()?;
        Ok(())
    }

    /// The sync itself, its outcome left to the caller to record.
    pub(super) fn unrecorded_sync(
        &mut self,
        transport: &mut dyn Transport,
        limits: SyncLimits,
        pulse: &SyncPulse,
    ) -> Result<SyncReport> {
        let mut report = SyncReport::default();
        let now = self.clock.now_millis();
        let ttl = i64::try_from(limits.replica_ttl.as_millis()).unwrap_or(i64::MAX);
        let forget_before = now.saturating_sub(ttl);
        for attempt in 1..=PUSH_ATTEMPTS {
            let (this, merged_all) = self.sync_once(transport, limits, forget_before, pulse)?;
            report.pulled.extend(this.pulled);
            report.clashes.extend(this.clashes);
            report.refused.extend(this.refused);
            report.trimmed.extend(this.trimmed);
            let record = ReplicaRecord {
                replica: self.replica,
                time: now,
                merged_all,
                forget_before,
            };
            match transport.finish_beating(&record, &|| self.beat(pulse)) {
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
        // What a second attempt pulled may have changed a clash the first found
        let mut standing = Vec::new();
        for clash in std::mem::take(&mut report.clashes) {
            let listed = documents::clashes_of(&*self.storage, clash.item)?;
            if listed.iter().any(|known| known.id == clash.id) {
                standing.push(clash);
            }
        }
        report.clashes = standing;
        // The database's record is sidedb's own, never an item the application reads
        for ids in [&mut report.pulled, &mut report.pushed, &mut report.deferred] {
            ids.retain(|id| *id != ItemId::DATABASE);
        }
        Ok(report)
    }

    /// Merges a pulled set-aside document, or the database's record, into its set-aside copy; after the record, applies
    /// what it now says (design §3.6).
    fn pull_set_aside(&mut self, id: ItemId, bytes: &[u8], report: &mut SyncReport) -> Result<()> {
        let tx = self.storage.begin()?;
        let merged = if id == ItemId::DATABASE {
            deletion::merge_record(&*tx, bytes, self.clock.now_millis())?
        } else {
            deletion::merge_set_aside(&*tx, id, bytes)?
        };
        match merged {
            Ok(()) => {
                tx.commit()?;
                report.pulled.push(id);
            }
            Err(reason) => {
                drop(tx);
                report.refused.push(RefusedItem { item: id, reason });
            }
        }
        if id == ItemId::DATABASE {
            self.reconcile(ChangeSource::Pull)?;
        }
        Ok(())
    }

    /// One pull and push; with whether it merged every item the transport listed.
    fn sync_once(
        &mut self,
        transport: &mut dyn Transport,
        limits: SyncLimits,
        forget_before: i64,
        pulse: &SyncPulse,
    ) -> Result<(SyncReport, bool)> {
        // In line with the database's record first: a deletion or restore another process wrote (design §3.6)
        self.reconcile(ChangeSource::Pull)?;
        let mut report = SyncReport::default();
        let remote: HashMap<ItemId, Version> = transport
            .list_beating(&|| self.beat(pulse))?
            .into_iter()
            .map(|item| (item.id, item.version))
            .collect();
        let mut room = PullRoom {
            document_bytes: limits.document_bytes,
            left: limits.pull_bytes,
        };
        for id in self.behind_on(&remote)? {
            self.beat(pulse);
            let bytes = transport.fetch(id)?;
            self.pull_document(id, &bytes, &mut room, &mut report)?;
        }
        let strays = transport.strays().into_iter();
        let strays: HashMap<_, _> = strays.map(|item| (item.id, item.version)).collect();
        if !strays.is_empty() {
            for id in self.behind_on(&strays)? {
                self.beat(pulse);
                let bytes = transport.fetch_stray(id)?;
                self.pull_document(id, &bytes, &mut room, &mut report)?;
            }
        }

        // The schema's versions the remote didn't bring, pushed with the rest: no write left for the next sync
        let tx = self.storage.begin()?;
        self.publish_versions(&*tx, ChangeSource::Pull)?;
        tx.commit()?;
        self.unpublished.clear();
        self.log_refusals(&report.refused)?;
        let merged_all = report.refused.is_empty() && report.deferred.is_empty();
        for (id, ours) in documents::synced_versions(&*self.storage)? {
            self.beat(pulse);
            let theirs = remote.get(&id);
            self.push_item(
                transport,
                (id, &ours),
                theirs,
                limits,
                forget_before,
                &mut report,
            )?;
        }
        Ok((report, merged_all))
    }

    /// The items of `theirs` that have changes this store lacks. In ID order, which puts the database's record (the nil
    /// ID) first: what it says applies before any item it names is merged.
    fn behind_on(&self, theirs: &HashMap<ItemId, Version>) -> Result<Vec<ItemId>> {
        let ours: HashMap<ItemId, VersionVector> = documents::synced_versions(&*self.storage)?
            .into_iter()
            .collect();
        let mut behind: Vec<ItemId> = theirs
            .iter()
            .filter(|(id, theirs)| ours.get(id).is_none_or(|ours| !ours.includes_vv(&theirs.0)))
            .map(|(id, _)| *id)
            .collect();
        behind.sort();
        Ok(behind)
    }

    /// Merges a pulled document, unless it is too large or the sync has no room left for it.
    fn pull_document(
        &mut self,
        id: ItemId,
        bytes: &[u8],
        room: &mut PullRoom,
        report: &mut SyncReport,
    ) -> Result<()> {
        if bytes.len() > room.document_bytes {
            report.refused.push(RefusedItem {
                item: id,
                reason: Refusal::TooLarge {
                    bytes: bytes.len(),
                    limit: room.document_bytes,
                },
            });
            return Ok(());
        }
        let Some(left) = room.left.checked_sub(bytes.len()) else {
            report.deferred.push(id);
            return Ok(());
        };
        room.left = left;
        let record = self.record.get(&*self.storage)?;
        if id == ItemId::DATABASE || record.set_aside.contains(&id) {
            return self.pull_set_aside(id, bytes, report);
        }
        let tx = self.storage.begin()?;
        let by_rules = self.settles_by_rules;
        match merge_document(&*tx, &self.schema, id, bytes, self.committer(), by_rules)? {
            Ok(clashes) => {
                tx.commit()?;
                report.pulled.push(id);
                report.clashes.extend(clashes);
            }
            Err(reason) => report.refused.push(RefusedItem { item: id, reason }),
        }
        Ok(())
    }

    /// Pushes the document `id`, at the version `ours` here, when the transport lacks changes of it: trimmed first where a
    /// trim is due (design §4.2).
    fn push_item(
        &mut self,
        transport: &mut dyn Transport,
        (id, ours): (ItemId, &VersionVector),
        theirs: Option<&Version>,
        limits: SyncLimits,
        forget_before: i64,
        report: &mut SyncReport,
    ) -> Result<()> {
        let requested = self.trim_requests.contains(&id)
            || id == ItemId::DATABASE && deletion::record_trim(&*self.storage)?.is_some();
        match theirs {
            Some(theirs) if theirs.0.includes_vv(ours) && !requested => return Ok(()),
            // It has changes this store didn't import (refused or deferred): storing ours would drop them
            Some(theirs) if !ours.includes_vv(&theirs.0) => return Ok(()),
            _ => {}
        }
        // A set-aside document is pushed whole, never trimmed: it's kept for a restore (the record: below)
        let (mut doc, trimmable) = match documents::load(&*self.storage, id)? {
            Some(doc) => (doc, true),
            None => match documents::load_set_aside(&*self.storage, id)? {
                Some(doc) => (doc, false),
                None => return Ok(()),
            },
        };
        let mut snapshot = doc.export(ExportMode::snapshot())?;
        let trimmed = if trimmable && (requested || snapshot.len() > limits.history_bytes) {
            self.trim_requests.remove(&id);
            // Losing a clash is better than an item too large to sync
            let keep = if snapshot.len() > limits.clash_history_bytes {
                None
            } else {
                clash::trim_limit(&doc)?
            };
            let trimmed = self.trimmed_item(transport, id, &doc, forget_before, keep.as_ref())?;
            report.trimmed.extend(trimmed.as_ref().map(|_| id));
            trimmed
        } else {
            let trimmed = self.trimmed_record(transport, id, &doc, forget_before)?;
            // The record's trim not due yet, with nothing new to push
            if trimmed.is_none() && theirs.is_some_and(|theirs| theirs.0.includes_vv(ours)) {
                return Ok(());
            }
            trimmed
        };
        if let Some(trimmed) = trimmed {
            snapshot = trimmed.export(ExportMode::snapshot())?;
            doc = trimmed;
        }
        match transport.store(id, &snapshot, &Version(doc.oplog_vv()), theirs) {
            Ok(()) => report.pushed.push(id),
            Err(TransportError::Conflict) => report.deferred.push(id),
            Err(e) => return Err(e.into()),
        }
        Ok(())
    }

    /// The item's document trimmed as far as every replica holds, and no further than `keep`, kept in place of `doc`.
    /// `None` when it can't be trimmed further.
    fn trimmed_item(
        &self,
        transport: &mut dyn Transport,
        id: ItemId,
        doc: &LoroDoc,
        forget_before: i64,
        keep: Option<&VersionVector>,
    ) -> Result<Option<LoroDoc>> {
        let Some((trimmed, _)) = trimmed_document(transport, doc, id, forget_before, keep)? else {
            return Ok(None);
        };
        let item = self.schema.read(id, &trimmed)?;
        let kind = self.schema.get(item.kind());
        let tx = self.storage.begin()?;
        documents::replace_document(&*tx, &item, &trimmed, kind, self.clock.now_millis())?;
        tx.commit()?;
        Ok(Some(trimmed))
    }

    /// The database's record trimmed as far as every replica holds, kept in place of `record`, when fields were
    /// dropped from it ([`deletion::drop_restored`]); once trimmed through the version they were dropped at, no later
    /// sync trims it again. `None` for another document, or when no trim is asked for or none can be made yet.
    fn trimmed_record(
        &self,
        transport: &mut dyn Transport,
        id: ItemId,
        record: &LoroDoc,
        forget_before: i64,
    ) -> Result<Option<LoroDoc>> {
        if id != ItemId::DATABASE {
            return Ok(None);
        }
        let Some(through) = deletion::record_trim(&*self.storage)? else {
            return Ok(None);
        };
        let Some((trimmed, at)) =
            trimmed_document(transport, record, ItemId::DATABASE, forget_before, None)?
        else {
            return Ok(None);
        };
        let tx = self.storage.begin()?;
        documents::write_set_aside(&*tx, ItemId::DATABASE, &trimmed)?;
        if at.includes_vv(&through) {
            deletion::record_trimmed(&*tx)?;
        }
        tx.commit()?;
        Ok(Some(trimmed))
    }
}

/// How much a sync still takes in (design §5).
struct PullRoom {
    document_bytes: usize,
    left: usize,
}

/// The document trimmed (design §4.2) as far as every replica the transport recorded holds: a shallow snapshot at the
/// version they all have, or the part of it `keep` has too, which keeps the state and every change after it; with that
/// version. `None` when the transport can't tell how far, or the document is trimmed that far already.
fn trimmed_document(
    transport: &mut dyn Transport,
    doc: &LoroDoc,
    id: ItemId,
    forget_before: i64,
    keep: Option<&VersionVector>,
) -> Result<Option<(LoroDoc, VersionVector)>> {
    let Some(floor) = transport.trim_floor(id, forget_before)? else {
        return Ok(None);
    };
    // Never past this replica's own version
    let mut at = clash::common(&floor.0, &doc.oplog_vv());
    if let Some(keep) = keep {
        at = clash::common(&at, keep);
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
    Ok(Some((trimmed, at)))
}

#[cfg(test)]
mod tests;

/// Merges another replica's document of item `id` into the store: checked first, then imported, written with its index
/// rows, read at the store's schema version, and its clashes looked for: those a rule settles are settled, when
/// `by_rules`, and the unsettled ones this replica didn't list before are returned. `Ok(Err(_))` when it's refused, with
/// nothing written. Whatever version wrote it, nothing is written back: it's translated on read (ADR-004).
pub(crate) fn merge_document(
    tx: &dyn StorageTransaction,
    schema: &Schema,
    id: ItemId,
    bytes: &[u8],
    committer: Committer,
    by_rules: bool,
) -> Result<Result<Vec<Clash>, Refusal>> {
    let incoming = match crate::sync::checked_document(id, bytes) {
        Ok((incoming, _)) => incoming,
        Err(refusal) => return Ok(Err(refusal)),
    };
    let theirs = incoming.oplog_vv();

    let ours = documents::load(tx, id)?;
    let before = ours.as_ref().map(LoroDoc::oplog_vv);
    let held = ours.as_ref().map(|doc| schema.read(id, doc)).transpose()?;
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
    let item = schema.read(id, &doc)?;
    let kind = schema.get(item.kind());
    let listed = documents::clashes_of(tx, id)?;
    let found = clash::find(&doc, &item, kind)?;
    let (resolutions, unsettled) = if by_rules {
        settle(schema, &item, found)
    } else {
        let all = found.into_iter().map(|found| found.clash).collect();
        (Vec::new(), all)
    };
    let former_targets = documents::write(
        tx,
        &documents::ItemRow {
            item: &item,
            doc: &doc,
            loaded,
            schema: kind,
            source: ChangeSource::Pull,
            time: committer.millis,
            // Not those settled below: nobody has to hear of them
            clashes: Some(&unsettled),
        },
    )?;
    let changed = derive::ChangedItems {
        written: BTreeMap::from([(id, held)]),
        alone: former_targets.into_iter().collect(),
    };
    derive::refresh(tx, schema, &changed)?;
    if !resolutions.is_empty() {
        put_in_all(tx, schema, (committer, ChangeSource::Resolve), resolutions)?;
    }
    let mut new = documents::clashes_of(tx, id)?;
    new.retain(|clash| !listed.iter().any(|known| known.id == clash.id));
    Ok(Ok(new))
}

/// Settles the clashes the item's kind has a rule for (ADR-006): the changes that write each choice, also one the merge
/// kept already, as only a write settles a clash (ADR-010); and the clashes left unsettled.
pub(super) fn settle(
    schema: &Schema,
    item: &Item,
    clashes: Vec<FoundClash>,
) -> (Vec<Change>, Vec<Clash>) {
    let rules = schema.rules(item.kind());
    let mut resolutions = Vec::new();
    let mut unsettled = Vec::new();
    for FoundClash {
        clash,
        between_rules,
    } in clashes
    {
        let mut values: Vec<Scalar> = clash.sides.iter().filter_map(|s| s.value.clone()).collect();
        // One order on every replica, each value once
        values.sort_by(Scalar::order);
        values.dedup();
        let chosen = rules
            .filter(|_| !between_rules)
            .and_then(|rules| rules.settle(&clash.field, item, &values));
        match chosen {
            Some(value) => resolutions.push(
                Change::update(item.id())
                    .settle(clash.field, Some(value))
                    .message(RESOLUTION),
            ),
            None => unsettled.push(clash),
        }
    }
    (resolutions, unsettled)
}
