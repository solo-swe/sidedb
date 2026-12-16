//! Migrating items to their kinds' versions (design §2.6): when a store opens and when a merge brings an item, a step
//! at a time, each step's writes checked, the whole migration of an item one commit.

use std::collections::BTreeSet;

use loro::{ID, LoroDoc, VersionVector};
use rusqlite::{Connection, Transaction, TransactionBehavior};

use super::{Committer, apply, check, db, derive, index};
use crate::change::{ChangeTarget, FieldOp};
use crate::history::{stamped, unstamped};
use crate::item::{self, SCHEMA};
use crate::{Change, Error, Item, ItemId, KindSchema, LinkId, Result, Schema};

/// How many items an open migrates in one transaction: a crash leaves each batch whole or not begun.
#[cfg(not(test))]
pub(crate) const BATCH: usize = 256;
/// Smaller in the unit tests, which cross a batch's edge: what they check doesn't depend on its size, and 257 items
/// written several times over are among the suite's slowest cases.
#[cfg(test)]
pub(crate) const BATCH: usize = 16;

/// Brings the item in `doc` to its kind's version, `kind_schema`'s: runs the steps after `from` (the item's version,
/// or lower to run again the steps an older writer's edit missed), then records the versions it reached. One commit by
/// `committer`, stamped with the kind's version, when anything was written; whether it was. An item above its kind's
/// version is left as it is.
///
/// # Errors
/// [`Error::MigrationWrite`] or [`Error::MigrationStep`] for a step's change; the caller's transaction is then dropped,
/// so nothing of it is stored.
pub(crate) fn migrate(
    conn: &Connection,
    doc: &LoroDoc,
    id: ItemId,
    (schema, kind_schema): (&Schema, &KindSchema),
    from: u32,
    committer: Committer,
) -> Result<bool> {
    let item = Item::read(id, doc)?;
    let kind = item.kind().clone();
    let target = kind_schema.schema_version();
    if from >= target || item.schema_version() > target {
        return Ok(false);
    }
    doc.set_peer_id(committer.peer)?;
    let (mut wrote, message) = run_steps(conn, doc, id, (schema, kind_schema), from)?;
    let version = item.schema_version();
    if version < target {
        let versions = doc.get_map(SCHEMA);
        for key in version + 1..=target {
            let (key, floor) = item::version_entry(key, kind_schema.floor().min(key));
            versions.insert(&key, floor)?;
        }
        wrote = true;
    }
    if !wrote {
        return Ok(false);
    }
    let message = message.unwrap_or_else(|| format!("migrate {kind} to {target}"));
    doc.set_next_commit_message(&stamped(target, Some(&message)));
    doc.set_record_timestamp(true);
    doc.set_next_commit_timestamp(committer.seconds);
    doc.commit();
    Ok(true)
}

/// Runs the hook's steps after `from` up to the kind's version on the item in `doc`, each checked and applied, without
/// committing: whether any wrote, and the last message a step gave. The caller writes the version keys and commits (a
/// migration, or a revert to a past state at a lower version, design §4.5).
pub(crate) fn run_steps(
    conn: &Connection,
    doc: &LoroDoc,
    id: ItemId,
    (schema, kind_schema): (&Schema, &KindSchema),
    from: u32,
) -> Result<(bool, Option<String>)> {
    let mut wrote = false;
    let mut message = None;
    for step in from + 1..=kind_schema.schema_version() {
        let current = Item::read(id, doc)?;
        let Some(change) = schema
            .derive_hook()
            .and_then(|hook| hook.migrate(&current, step))
        else {
            continue;
        };
        if change.message.is_some() {
            message.clone_from(&change.message);
        }
        let kind = current.kind().clone();
        let ops = step_ops(change, &current, step)?;
        check(conn, id, &kind, kind_schema, doc, &ops).map_err(|cause| Error::MigrationStep {
            item: id,
            kind,
            step,
            cause: Box::new(cause),
        })?;
        for op in ops {
            apply(doc, op)?;
            wrote = true;
        }
    }
    Ok((wrote, message))
}

/// A step's operations, once checked to be what a step may write: scalars, links and the tombstone, of its own item. A
/// link gets the ID derived from the item, its relation, its target and the step, so replicas migrating the same item
/// add the same link.
fn step_ops(change: Change, item: &Item, step: u32) -> Result<Vec<FieldOp>> {
    let refuse = |write: String| Error::MigrationWrite {
        item: item.id(),
        kind: item.kind().clone(),
        step,
        write,
    };
    match change.target {
        ChangeTarget::Update(id) if id == item.id() => {}
        ChangeTarget::Update(other) => return Err(refuse(format!("another item, {other}"))),
        ChangeTarget::Create(kind) => return Err(refuse(format!("a new {kind}"))),
    }
    change
        .ops
        .into_iter()
        .map(|op| match op {
            FieldOp::Set(..)
            | FieldOp::Unset(_)
            | FieldOp::Unlink(_)
            | FieldOp::Delete
            | FieldOp::Restore => Ok(op),
            FieldOp::Link {
                rel, target, attrs, ..
            } => Ok(FieldOp::Link {
                id: LinkId::of_migration(item.id(), &rel, target, step),
                rel,
                target,
                attrs,
            }),
            FieldOp::SetText(field, ..)
            | FieldOp::InsertText(field, ..)
            | FieldOp::DeleteText(field, ..) => Err(refuse(format!("text field {field}"))),
            FieldOp::Push(field, _)
            | FieldOp::ListInsert(field, ..)
            | FieldOp::ListDelete(field, _) => Err(refuse(format!("list field {field}"))),
            FieldOp::Increment(field, _) => Err(refuse(format!("counter field {field}"))),
        })
        .collect()
}

/// The lowest version among the commits `doc` holds beyond `before` (every commit it holds for `None`): the commits
/// an import brought. `None` when it brought none. A commit trimmed away isn't read.
pub(crate) fn lowest_stamp(doc: &LoroDoc, before: Option<&VersionVector>) -> Option<u32> {
    let since = doc.shallow_since_vv();
    let mut lowest: Option<u32> = None;
    for (peer, end) in doc.oplog_vv().iter() {
        let had = before
            .and_then(|before| before.get(peer).copied())
            .unwrap_or(0);
        let mut counter = had.max(since.get(peer).copied().unwrap_or(0));
        while counter < *end {
            let Some(change) = doc.get_change(ID::new(*peer, counter)) else {
                break;
            };
            let (version, _) = unstamped(change.message.as_deref());
            lowest = Some(lowest.map_or(version, |lowest| lowest.min(version)));
            let next = change
                .id
                .counter
                .saturating_add(i32::try_from(change.len).unwrap_or(i32::MAX));
            if next <= counter {
                break;
            }
            counter = next;
        }
    }
    lowest
}

/// Migrates every item below its kind's version (design §2.6), found through the index, then every item an older
/// application wrote in this file since its migration, from the version that wrote it; [`BATCH`] items a transaction,
/// each written with its index rows and derived again. A store already migrated reads two empty pages per kind at a
/// version.
///
/// # Errors
/// A step's error fails it: the batches before it stay migrated, its own is rolled back.
pub(crate) fn migrate_all(conn: &Connection, schema: &Schema, committer: Committer) -> Result<()> {
    for (kind, kind_schema) in schema.kinds() {
        let version = kind_schema.schema_version();
        if version == 0 {
            continue;
        }
        let mut after = None;
        loop {
            let due = index::below_version(conn, kind, version, after, BATCH)?;
            let Some(last) = due.last() else {
                break;
            };
            after = Some(*last);
            // From each item's own version
            let due = due.into_iter().map(|id| (id, None)).collect();
            migrate_batch(conn, (schema, kind_schema), due, committer)?;
        }
        let mut after = None;
        loop {
            let marked = db::written_below(conn, kind, version, after, BATCH)?;
            let Some((last, _)) = marked.last() else {
                break;
            };
            after = Some(*last);
            let due = marked
                .into_iter()
                .map(|(id, from)| (id, Some(from)))
                .collect();
            migrate_batch(conn, (schema, kind_schema), due, committer)?;
        }
    }
    Ok(())
}

/// Migrates the items in one transaction, each from the version given or else its own, written with its index rows
/// and derived again. A marked item at or below the kind's version has its mark cleared; one above it keeps the mark
/// for a newer application still.
fn migrate_batch(
    conn: &Connection,
    (schema, kind_schema): (&Schema, &KindSchema),
    due: Vec<(ItemId, Option<u32>)>,
    committer: Committer,
) -> Result<()> {
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
    let mut changed = BTreeSet::new();
    for (id, from) in due {
        // The index and the marks list only items whose document is stored
        let doc = db::load(&tx, id)?.ok_or(Error::ItemNotFound(id))?;
        let loaded = doc.oplog_vv();
        let own = Item::read(id, &doc)?.schema_version();
        if from.is_some() {
            if own > kind_schema.schema_version() {
                continue;
            }
            db::clear_written_below(&tx, id)?;
        }
        let from = from.map_or(own, |from| from.min(own));
        if !migrate(&tx, &doc, id, (schema, kind_schema), from, committer)? {
            continue;
        }
        let item = Item::read(id, &doc)?;
        changed.extend(db::write(
            &tx,
            &db::ItemRow {
                item: &item,
                doc: &doc,
                loaded: Some(&loaded),
                schema: Some(kind_schema),
                source: crate::ChangeSource::Migration,
                time: committer.millis,
            },
        )?);
        changed.insert(id);
    }
    derive::refresh(&tx, schema, &changed)?;
    tx.commit()?;
    Ok(())
}

#[cfg(test)]
mod tests;
