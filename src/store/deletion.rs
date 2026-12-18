//! Deleting a database, and restoring it (design §3.6): changes to the database's own record, a document that syncs
//! like an item and that the application never sees.
//!
//! A deletion sets aside every item the database holds where it is made, and every item each replica holds when it
//! first learns of the deletion, its changes no sync pushed yet included: the record names them all. A restore brings
//! back what the latest deletion in force set aside. Nothing is removed: a set-aside document is kept whole, synced
//! like any other, and merges the changes it gets.

use std::collections::{BTreeMap, BTreeSet};

use loro::{LoroDoc, LoroMap};
use rusqlite::{Connection, Transaction};

use super::record::DatabaseRecord;
use super::{Committer, db, derive};
use crate::changes::ChangeSource;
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
    pub(crate) fn read(conn: &Connection) -> Result<Self> {
        Ok(db::load_set_aside(conn, ItemId::DATABASE)?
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

/// Writes to the database's record, as one commit of the store's peer: the record is created the first time.
pub(crate) fn write_record(
    tx: &Transaction<'_>,
    committer: Committer,
    message: &str,
    edit: impl FnOnce(&LoroMap) -> Result<()>,
) -> Result<()> {
    let doc = if let Some(doc) = db::load_set_aside(tx, ItemId::DATABASE)? {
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
    db::write_set_aside(tx, ItemId::DATABASE, &doc)
}

/// Deletes the database: a new deletion in the record, then every item set aside. `None` when a deletion is in force
/// and the database holds no items: it is deleted already. Returns how many items it set aside.
pub(crate) fn delete(tx: &Transaction<'_>, committer: Committer) -> Result<Option<usize>> {
    if DeletionRecord::read(tx)?.deleted() && db::item_count(tx)? == 0 {
        return Ok(None);
    }
    let held = db::item_count(tx)?;
    let deletion = ItemId::generate().to_string();
    write_record(tx, committer, "delete the database", |fields| {
        fields.insert(&format!("{DELETION}{deletion}"), committer.millis)?;
        Ok(())
    })?;
    // Without the application's schema: its items are logged as the database's own reads them
    let schema = super::versions::settle(tx, Schema::stored())?.schema;
    apply(tx, &schema, committer, ChangeSource::Write)?;
    Ok(Some(held))
}

/// Restores the database: the latest deletion in force is undone, and what it set aside comes back, as far as no other
/// deletion in force set it aside too. `None` when no deletion is in force. Returns how many items come back; the
/// application's store brings them back (into its index) when it next opens, syncs or looks for changes.
pub(crate) fn restore(tx: &Transaction<'_>, committer: Committer) -> Result<Option<usize>> {
    let record = DeletionRecord::read(tx)?;
    let Some(latest) = record.latest() else {
        return Ok(None);
    };
    let restored = record.restorable();
    write_record(tx, committer, "restore the database", |fields| {
        fields.insert(&format!("{RESTORE}{latest}"), committer.millis)?;
        Ok(())
    })?;
    Ok(Some(restored))
}

/// The deletions this replica has set its items aside for.
fn applied(conn: &Connection) -> Result<BTreeSet<String>> {
    Ok(db::meta(conn, APPLIED)?
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .collect())
}

/// Whether the store is out of line with its record: a deletion in force it hasn't applied, an item a deletion in
/// force set aside, or a set-aside item none does, by the store's `record`. Read without the write lock: most passes
/// find nothing to do. Every call makes it, so it reads only what the record names and what is set aside, never every
/// item (SDB-59).
pub(crate) fn due(conn: &Connection, record: &DatabaseRecord) -> Result<bool> {
    let applied = applied(conn)?;
    if record
        .deletions
        .in_force()
        .any(|(id, _)| !applied.contains(id))
    {
        return Ok(true);
    }
    if holds_any(conn, &record.set_aside)? {
        return Ok(true);
    }
    Ok(db::set_aside_ids(conn)?
        .iter()
        .any(|id| *id != ItemId::DATABASE && !record.set_aside.contains(id)))
}

/// Whether the store holds any of the items `ids` among its items, by the fewer of them and what it holds: a deleted
/// database names many and holds none, one in use holds many and none is named.
fn holds_any(conn: &Connection, ids: &BTreeSet<ItemId>) -> Result<bool> {
    if ids.is_empty() {
        return Ok(false);
    }
    let held = db::item_ids(conn, ids.len() + 1)?;
    if held.len() <= ids.len() {
        return Ok(held.iter().any(|id| ids.contains(id)));
    }
    for id in ids {
        if db::holds(conn, *id)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Brings the store in line with its record: for each deletion in force it hasn't applied, the record names every item
/// it holds; every item a deletion in force names is set aside, logged as deleted by `source`, of its kind as `schema`
/// reads it. Returns the set-aside items no deletion in force names: restored, for [`bring_back`].
pub(crate) fn apply(
    tx: &Transaction<'_>,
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
        let held: Vec<ItemId> = db::versions(tx)?.into_iter().map(|(id, _)| id).collect();
        if !held.is_empty() {
            write_record(tx, committer, "set aside for a deletion", |fields| {
                for deletion in &new {
                    for item in &held {
                        fields.insert(&format!("{DELETED}{deletion}:{item}"), true)?;
                    }
                }
                Ok(())
            })?;
            record = DeletionRecord::read(tx)?;
        }
        applied.extend(new);
        let lines: Vec<&str> = applied.iter().map(String::as_str).collect();
        db::set_meta(tx, APPLIED, &lines.join("\n"))?;
    }
    let set_aside = record.set_aside();
    for (id, _) in db::versions(tx)? {
        if set_aside.contains(&id)
            && let Some(doc) = db::load(tx, id)?
        {
            let item = schema.read(id, &doc)?;
            db::write_set_aside(tx, id, &doc)?;
            db::remove_item(tx, &item, source, committer.millis)?;
        }
    }
    Ok(db::set_aside_versions(tx)?
        .into_iter()
        .map(|(id, _)| id)
        .filter(|id| *id != ItemId::DATABASE && !set_aside.contains(id))
        .collect())
}

/// Brings set-aside items back among the items, into the index, logged as `source`'s; then derives again what they and
/// the items they link to derive.
pub(crate) fn bring_back(
    tx: &Transaction<'_>,
    schema: &Schema,
    ids: &[ItemId],
    source: ChangeSource,
    time: i64,
) -> Result<()> {
    let mut changed = derive::ChangedItems::default();
    for id in ids {
        if let Some(doc) = db::load_set_aside(tx, *id)? {
            let item = schema.read(*id, &doc)?;
            let row = db::ItemRow {
                item: &item,
                doc: &doc,
                loaded: None,
                schema: schema.get(item.kind()),
                source,
                time,
            };
            changed.alone.extend(db::write(tx, &row)?);
            db::remove_set_aside(tx, *id)?;
            // Back among the items: new to the index, so its neighbors see every part of it change
            changed.wrote(*id, None);
        }
    }
    derive::refresh(tx, schema, &changed)
}

/// Merges another replica's document of a set-aside item, or of the database's record, into the one set aside here,
/// or takes it as new: checked first (design §5), never indexed. `Ok(Err(_))` when it's refused, with nothing written.
pub(crate) fn merge_set_aside(
    tx: &Transaction<'_>,
    id: ItemId,
    bytes: &[u8],
) -> Result<Result<(), Refusal>> {
    if let Err(refusal) = crate::sync::checked_document(id, bytes) {
        return Ok(Err(refusal));
    }
    let doc = db::load_set_aside(tx, id)?.unwrap_or_default();
    match doc.import(bytes) {
        Ok(status) if status.pending.is_none() => {}
        Ok(_) | Err(loro::LoroError::ImportUpdatesThatDependsOnOutdatedVersion) => {
            return Ok(Err(Refusal::TooFarBehind));
        }
        Err(_) => return Ok(Err(Refusal::Corrupt)),
    }
    db::write_set_aside(tx, id, &doc)?;
    Ok(Ok(()))
}

#[cfg(test)]
mod tests;
