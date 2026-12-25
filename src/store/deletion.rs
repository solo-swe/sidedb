//! Deleting a database, and restoring it (design §3.6): changes to the database's own record, a document that syncs
//! like an item and that the application never sees.
//!
//! A deletion sets aside every item the database holds where it is made, and every item each replica holds when it
//! first learns of the deletion, its changes no sync pushed yet included: the record names them all. A restore brings
//! back what the latest deletion in force set aside. No item is removed: a set-aside document is kept whole, synced
//! like any other, and merges the changes it gets. What a restored deletion set aside is dropped from the record, and
//! its history trimmed by the syncs: nothing reads it, and every read of the record would pay for it.

use std::collections::{BTreeMap, BTreeSet};

use loro::{LoroDoc, LoroMap, VersionVector};

use super::record::DatabaseRecord;
use super::storage::{StorageTransaction, StorageView};
use super::{Committer, derive, documents};
use crate::changes::ChangeSource;
use crate::clash;
use crate::item::{FIELDS, ITEM};
use crate::schema::Schema;
use crate::{Item, ItemId, Refusal, Result, Scalar, Value};

/// The record's kind.
const RECORD_KIND: &str = "sidedb.database";
/// The record's fields: `deletion:<deletion>` and `restore:<deletion>`, when each was made (milliseconds since the
/// epoch); `deleted:<deletion>:<item>`, an item the deletion set aside. A deletion is named by a UUID v7.
const DELETION: &str = "deletion:";
const RESTORE: &str = "restore:";
const DELETED: &str = "deleted:";
/// The deletions this replica has set its items aside for, in `meta`, a line each.
const APPLIED: &str = "applied_deletions";

/// What the database's record says.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct DeletionRecord {
    deletions: BTreeMap<String, DeletionEntry>,
}

/// One deletion: when it was made, whether a restore undid it, and the items it set aside.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct DeletionEntry {
    made: Option<i64>,
    restored: bool,
    items: BTreeSet<ItemId>,
}

impl DeletionRecord {
    /// The record as the store keeps it: empty when the database was never deleted.
    pub(crate) fn read(view: &dyn StorageView) -> Result<Self> {
        Ok(documents::load_set_aside(view, ItemId::DATABASE)?
            .map(|doc| Self::of(&doc))
            .unwrap_or_default())
    }

    /// The record a document holds. It came from a replica, maybe another's: a field that doesn't read is left out.
    pub(crate) fn of(doc: &LoroDoc) -> Self {
        let mut record = Self::default();
        let Ok(item) = Item::read(ItemId::DATABASE, doc) else {
            return record;
        };
        for (name, value) in item.fields() {
            let Value::Scalar(value) = value else {
                continue;
            };
            if let Some(id) = name.strip_prefix(DELETION) {
                if let Scalar::Int(time) = value {
                    record.entry(id).made = Some(*time);
                }
            } else if let Some(id) = name.strip_prefix(RESTORE) {
                if matches!(value, Scalar::Int(_)) {
                    record.entry(id).restored = true;
                }
            } else if let Some((id, item)) = name
                .strip_prefix(DELETED)
                .and_then(|rest| rest.split_once(':'))
                && let Ok(item) = item.parse()
                && *value == Scalar::Bool(true)
            {
                record.entry(id).items.insert(item);
            }
        }
        record
    }

    fn entry(&mut self, id: &str) -> &mut DeletionEntry {
        self.deletions.entry(id.to_owned()).or_default()
    }

    /// The deletions in force: made, and not restored since.
    fn in_force(&self) -> impl Iterator<Item = (&str, &DeletionEntry)> {
        self.deletions
            .iter()
            .filter(|(_, entry)| entry.made.is_some() && !entry.restored)
            .map(|(id, entry)| (id.as_str(), entry))
    }

    /// Whether the record still names items of a deletion a restore undid: data nothing reads, which every read of the
    /// record would pay for, so it is dropped ([`drop_restored`]).
    pub(crate) fn names_restored(&self) -> bool {
        self.deletions
            .values()
            .any(|entry| entry.restored && !entry.items.is_empty())
    }

    /// The deletions a restore undid.
    fn restored(&self) -> BTreeSet<&str> {
        self.deletions
            .iter()
            .filter(|(_, entry)| entry.restored)
            .map(|(id, _)| id.as_str())
            .collect()
    }

    /// The items a deletion in force set aside.
    pub(crate) fn set_aside(&self) -> BTreeSet<ItemId> {
        self.in_force()
            .flat_map(|(_, entry)| entry.items.iter().copied())
            .collect()
    }

    /// The latest deletion in force, by when it was made, then by its name.
    fn latest(&self) -> Option<&str> {
        self.in_force()
            .max_by_key(|(id, entry)| (entry.made, *id))
            .map(|(id, _)| id)
    }

    /// Whether a deletion is in force.
    pub(crate) fn deleted(&self) -> bool {
        self.latest().is_some()
    }

    /// How many items the latest deletion in force set aside that no other in force did: what a restore brings back.
    pub(crate) fn restorable(&self) -> usize {
        let Some(latest) = self.latest() else {
            return 0;
        };
        let others: BTreeSet<ItemId> = self
            .in_force()
            .filter(|(id, _)| *id != latest)
            .flat_map(|(_, entry)| entry.items.iter().copied())
            .collect();
        self.deletions[latest]
            .items
            .iter()
            .filter(|item| !others.contains(item))
            .count()
    }
}

/// Writes to the database's record, as one commit of the store's peer, logged as `source`'s: the record is created the
/// first time. Returns its version after.
pub(crate) fn write_record(
    tx: &dyn StorageTransaction,
    committer: Committer,
    source: ChangeSource,
    message: &str,
    edit: impl FnOnce(&LoroMap) -> Result<()>,
) -> Result<VersionVector> {
    let doc = if let Some(doc) = documents::load_set_aside(tx, ItemId::DATABASE)? {
        doc.set_peer_id(committer.peer)?;
        doc
    } else {
        let doc = LoroDoc::new();
        doc.set_peer_id(committer.peer)?;
        let meta = doc.get_map(ITEM);
        meta.insert("id", ItemId::DATABASE.to_string())?;
        meta.insert("kind", RECORD_KIND)?;
        doc
    };
    edit(&doc.get_map(FIELDS))?;
    committer.prepare(&doc, Some(message));
    doc.commit();
    documents::write_set_aside(tx, ItemId::DATABASE, &doc)?;
    documents::log_record(tx, RECORD_KIND, source, committer.millis)?;
    Ok(doc.oplog_vv())
}

/// Deletes the database: a new deletion in the record, then every item set aside. `None` when a deletion is in force
/// and the database holds no items: it is deleted already. Returns how many items it set aside.
pub(crate) fn delete(tx: &dyn StorageTransaction, committer: Committer) -> Result<Option<usize>> {
    if DeletionRecord::read(tx)?.deleted() && tx.item_count()? == 0 {
        return Ok(None);
    }
    let held = tx.item_count()?;
    let deletion = ItemId::generate().to_string();
    let source = ChangeSource::Write;
    write_record(tx, committer, source, "delete the database", |fields| {
        fields.insert(&format!("{DELETION}{deletion}"), committer.millis)?;
        Ok(())
    })?;
    // Without the application's schema: its items are logged as the database's own reads them
    let schema = super::versions::settle(tx, Schema::stored())?.schema;
    apply(tx, &schema, committer, source)?;
    Ok(Some(held))
}

/// Restores the database: the latest deletion in force is undone, and what it set aside comes back, as far as no other
/// deletion in force set it aside too. `None` when no deletion is in force. Returns how many items come back; the
/// application's store brings them back (into its index) when it next opens, syncs or looks for changes.
pub(crate) fn restore(tx: &dyn StorageTransaction, committer: Committer) -> Result<Option<usize>> {
    let record = DeletionRecord::read(tx)?;
    let Some(latest) = record.latest() else {
        return Ok(None);
    };
    let restorable = record.restorable();
    let mut restored = record.restored();
    restored.insert(latest);
    let source = ChangeSource::Write;
    let version = write_record(tx, committer, source, "restore the database", |fields| {
        fields.insert(&format!("{RESTORE}{latest}"), committer.millis)?;
        drop_items_of(fields, &restored)
    })?;
    trim_record_through(tx, &version)?;
    Ok(Some(restorable))
}

/// Drops what deletions a restore undid set aside from the record, when it still names any: one a replica that
/// learned of a deletion before its restore set aside, its fields merged in after the restore dropped the rest.
pub(crate) fn drop_restored(
    tx: &dyn StorageTransaction,
    committer: Committer,
    source: ChangeSource,
) -> Result<()> {
    let record = DeletionRecord::read(tx)?;
    if !record.names_restored() {
        return Ok(());
    }
    let version = write_record(
        tx,
        committer,
        source,
        "drop what restored deletions set aside",
        |fields| drop_items_of(fields, &record.restored()),
    )?;
    trim_record_through(tx, &version)
}

/// Drops every `deleted:<deletion>:<item>` field of the deletions `restored`: once a restore undid a deletion, nothing
/// reads what it set aside (a set-aside item comes back by being named by no deletion in force), and a replica that
/// learns of the deletion with its restore sets nothing aside for it. Its `deletion:` and `restore:` fields stay.
fn drop_items_of(fields: &LoroMap, restored: &BTreeSet<&str>) -> Result<()> {
    let dropped: Vec<String> = fields
        .keys()
        .filter(|key| {
            key.strip_prefix(DELETED)
                .and_then(|rest| rest.split_once(':'))
                .is_some_and(|(deletion, _)| restored.contains(deletion))
        })
        .map(|key| key.to_string())
        .collect();
    for key in dropped {
        fields.delete(&key)?;
    }
    Ok(())
}

/// The record's version through which a sync trims its history (design §4.2), in `meta`: a line `<peer> <counter>`
/// each. Set when fields were dropped from it, whose history every read would otherwise still load and every replica
/// pull; cleared once a trim reached it.
const TRIM_RECORD: &str = "trim_record_through";

/// Asks the syncs to trim the record's history through `version`.
fn trim_record_through(tx: &dyn StorageTransaction, version: &VersionVector) -> Result<()> {
    let lines: Vec<String> = version
        .iter()
        .map(|(peer, counter)| format!("{peer} {counter}"))
        .collect();
    tx.set_meta(TRIM_RECORD, &lines.join("\n"))
}

/// The record's version a sync is to trim its history through, when one is asked for. A line that doesn't read is
/// left out: the version is then lower, and the trim reaches it sooner, never later.
pub(crate) fn record_trim(view: &dyn StorageView) -> Result<Option<VersionVector>> {
    Ok(view.meta(TRIM_RECORD)?.map(|text| {
        let mut version = VersionVector::new();
        for line in text.lines() {
            if let Some((peer, counter)) = line.split_once(' ')
                && let (Ok(peer), Ok(counter)) = (peer.parse(), counter.parse())
            {
                version.insert(peer, counter);
            }
        }
        version
    }))
}

/// Forgets the record's trim: a sync trimmed it as far.
pub(crate) fn record_trimmed(tx: &dyn StorageTransaction) -> Result<()> {
    tx.delete_meta(TRIM_RECORD)
}

/// The deletions this replica has set its items aside for.
fn applied(view: &dyn StorageView) -> Result<BTreeSet<String>> {
    Ok(view
        .meta(APPLIED)?
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .collect())
}

/// Whether the store is out of line with its record: items of a restored deletion still named, a deletion in force it
/// hasn't applied, an item a deletion in force set aside, or a set-aside item none does, by the store's `record`. Read
/// without the write lock: most passes find nothing to do. Every call makes it, so it reads only what the record names
/// and what is set aside, never every item (SDB-59).
pub(crate) fn due(view: &dyn StorageView, record: &DatabaseRecord) -> Result<bool> {
    if record.deletions.names_restored() {
        return Ok(true);
    }
    let applied = applied(view)?;
    if record
        .deletions
        .in_force()
        .any(|(id, _)| !applied.contains(id))
    {
        return Ok(true);
    }
    if holds_any(view, &record.set_aside)? {
        return Ok(true);
    }
    Ok(view
        .set_aside_ids()?
        .iter()
        .any(|id| *id != ItemId::DATABASE && !record.set_aside.contains(id)))
}

/// Whether the store holds any of the items `ids` among its items, by the fewer of them and what it holds: a deleted
/// database names many and holds none, one in use holds many and none is named.
fn holds_any(view: &dyn StorageView, ids: &BTreeSet<ItemId>) -> Result<bool> {
    if ids.is_empty() {
        return Ok(false);
    }
    let held = view.item_ids(ids.len() + 1)?;
    if held.len() <= ids.len() {
        return Ok(held.iter().any(|id| ids.contains(id)));
    }
    for id in ids {
        if view.holds(*id)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Brings the store in line with its record: for each deletion in force it hasn't applied, the record names every item
/// it holds; every item a deletion in force names is set aside, logged as deleted by `source`, of its kind as `schema`
/// reads it. Returns the set-aside items no deletion in force names: restored, for [`bring_back`].
pub(crate) fn apply(
    tx: &dyn StorageTransaction,
    schema: &Schema,
    committer: Committer,
    source: ChangeSource,
) -> Result<Vec<ItemId>> {
    let mut record = DeletionRecord::read(tx)?;
    let mut applied = applied(tx)?;
    let new: Vec<String> = record
        .in_force()
        .map(|(id, _)| id.to_owned())
        .filter(|id| !applied.contains(id))
        .collect();
    if !new.is_empty() {
        let held: Vec<ItemId> = tx.versions()?.into_iter().map(|(id, _)| id).collect();
        if !held.is_empty() {
            write_record(
                tx,
                committer,
                source,
                "set aside for a deletion",
                |fields| {
                    for deletion in &new {
                        for item in &held {
                            fields.insert(&format!("{DELETED}{deletion}:{item}"), true)?;
                        }
                    }
                    Ok(())
                },
            )?;
            record = DeletionRecord::read(tx)?;
        }
        applied.extend(new);
        let lines: Vec<&str> = applied.iter().map(String::as_str).collect();
        tx.set_meta(APPLIED, &lines.join("\n"))?;
    }
    let set_aside = record.set_aside();
    for (id, _) in tx.versions()? {
        if set_aside.contains(&id)
            && let Some(doc) = documents::load(tx, id)?
        {
            let item = schema.read(id, &doc)?;
            documents::write_set_aside(tx, id, &doc)?;
            documents::remove_item(tx, &item, source, committer.millis)?;
        }
    }
    Ok(tx
        .set_aside_ids()?
        .into_iter()
        .filter(|id| *id != ItemId::DATABASE && !set_aside.contains(id))
        .collect())
}

/// Brings set-aside items back among the items, into the index, logged as `source`'s; then derives again what they and
/// the items they link to derive.
pub(crate) fn bring_back(
    tx: &dyn StorageTransaction,
    schema: &Schema,
    ids: &[ItemId],
    source: ChangeSource,
    time: i64,
) -> Result<()> {
    let mut changed = derive::ChangedItems::default();
    for id in ids {
        if let Some(doc) = documents::load_set_aside(tx, *id)? {
            let item = schema.read(*id, &doc)?;
            let clashes = clash::unsettled(&doc, &item, schema.get(item.kind()))?;
            let row = documents::ItemRow {
                item: &item,
                doc: &doc,
                loaded: None,
                schema: schema.get(item.kind()),
                source,
                time,
                clashes: Some(&clashes),
            };
            changed.alone.extend(documents::write(tx, &row)?);
            tx.remove_set_aside(*id)?;
            // Back among the items: new to the index, so its neighbors see every part of it change
            changed.wrote(*id, None);
        }
    }
    derive::refresh(tx, schema, &changed)
}

/// Merges another replica's copy of the database's record into this one, as [`merge_set_aside`]. A restore new to this
/// replica asks the syncs to trim the record's history: it still holds what the restored deletion set aside. Logged at
/// `time` as a pull.
pub(crate) fn merge_record(
    tx: &dyn StorageTransaction,
    bytes: &[u8],
    time: i64,
) -> Result<Result<(), Refusal>> {
    let restores = DeletionRecord::read(tx)?.restored().len();
    let merged = match merged_set_aside(tx, ItemId::DATABASE, bytes)? {
        Ok(merged) => merged,
        Err(refusal) => return Ok(Err(refusal)),
    };
    if DeletionRecord::of(&merged).restored().len() > restores {
        trim_record_through(tx, &merged.oplog_vv())?;
    }
    documents::log_record(tx, RECORD_KIND, ChangeSource::Pull, time)?;
    Ok(Ok(()))
}

/// Merges another replica's document of a set-aside item, or of the database's record, into the one set aside here,
/// or takes it as new: checked first (design §5), never indexed. `Ok(Err(_))` when it's refused, with nothing written.
pub(crate) fn merge_set_aside(
    tx: &dyn StorageTransaction,
    id: ItemId,
    bytes: &[u8],
) -> Result<Result<(), Refusal>> {
    Ok(merged_set_aside(tx, id, bytes)?.map(|_| ()))
}

/// [`merge_set_aside`], with the document as merged.
fn merged_set_aside(
    tx: &dyn StorageTransaction,
    id: ItemId,
    bytes: &[u8],
) -> Result<Result<LoroDoc, Refusal>> {
    let incoming = match crate::sync::checked_document(id, bytes) {
        Ok((incoming, _)) => incoming,
        Err(refusal) => return Ok(Err(refusal)),
    };
    let ours = documents::load_set_aside(tx, id)?;
    let before = ours.as_ref().map(LoroDoc::oplog_vv);
    let mut doc = ours.unwrap_or_default();
    match doc.import(bytes) {
        Ok(status) if status.pending.is_none() => {}
        Ok(_) | Err(loro::LoroError::ImportUpdatesThatDependsOnOutdatedVersion) => {
            return Ok(Err(Refusal::TooFarBehind));
        }
        Err(_) => return Ok(Err(Refusal::Corrupt)),
    }
    // A trimmed record this replica has nothing to add to replaces its own whole, so its history is trimmed too
    if incoming.is_shallow()
        && before
            .as_ref()
            .is_some_and(|before| incoming.oplog_vv().includes_vv(before))
    {
        doc = incoming;
    }
    documents::write_set_aside(tx, id, &doc)?;
    Ok(Ok(doc))
}

#[cfg(test)]
mod database_tests;
#[cfg(test)]
mod tests;
