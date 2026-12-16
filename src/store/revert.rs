//! Setting items back to a past state (design §4.5): a forward change that makes each item what it was, so it merges
//! with every replica's newer changes instead of being overwritten by them.

use std::collections::BTreeSet;

use loro::{ExportMode, Frontiers, LoroDoc};
use rusqlite::Transaction;

use super::{Committer, db, derive, migrate, put_in, sync};
use crate::change::{ChangeTarget, FieldOp};
use crate::{
    Change, CommitId, Error, FieldType, Item, ItemId, KindSchema, PastState, RefusedItem, Result,
    Scalar, Schema, Value,
};

/// The largest product of two lists' lengths, after their common start and end, that a revert diffs entry by entry;
/// past it the middle is replaced whole, which still ends at the past list.
const LIST_DIFF_CELLS: usize = 1 << 20;

/// What [`Store::revert_to`](crate::Store::revert_to) or [`Store::revert_item`](crate::Store::revert_item) did, each list
/// in ID order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct RevertReport {
    /// Items written back to what they were, one commit each.
    pub changed: Vec<ItemId>,
    /// Items created since the past state: given the tombstone, so the revert can itself be undone.
    pub deleted: Vec<ItemId>,
    /// Items already as they were: nothing written.
    pub unchanged: Vec<ItemId>,
    /// Items this store lacked, imported as they were.
    pub imported: Vec<ItemId>,
    /// Items a newer application wrote, which this one may not write (design §2.6): left alone.
    pub newer: Vec<ItemId>,
    /// Items of a kind the schema doesn't have: left alone.
    pub unknown_kind: Vec<ItemId>,
    /// Items with fields or link relations the schema doesn't know (a newer application's) that differed from the past:
    /// left as they are, the rest of the item set back. Also in `changed` or `unchanged`.
    pub unknown_kept: Vec<ItemId>,
    /// Past documents this store lacked that failed an import's checks.
    pub refused: Vec<RefusedItem>,
}

/// One item to set back: its past document, or `None` for an item the past didn't have.
pub(super) type Target<'a> = (ItemId, Option<&'a LoroDoc>);

/// The items of `past` to set back, each with its document, and the store's items it lacked: `ids`, or every one.
/// A refused past item is left out, so it's left as it is, not deleted.
pub(super) fn targets<'a>(
    tx: &Transaction<'_>,
    past: &'a PastState,
    ids: Option<&[ItemId]>,
) -> Result<Vec<Target<'a>>> {
    // A set-aside document, the database's record among them, is left as it is: a deletion's, undone by a restore
    // (design §3.6)
    let refused: BTreeSet<ItemId> = past
        .refused()
        .iter()
        .map(|r| r.item)
        .chain([ItemId::DATABASE])
        .chain(db::set_aside_versions(tx)?.into_iter().map(|(id, _)| id))
        .collect();
    let find = |id: ItemId| {
        past.items
            .binary_search_by_key(&id, |(item, ..)| *item)
            .ok()
            .map(|at| &past.items[at].1)
    };
    let wanted: BTreeSet<ItemId> = match ids {
        Some(ids) => ids.iter().copied().collect(),
        None => past
            .items
            .iter()
            .map(|(id, ..)| *id)
            .chain(db::versions(tx)?.into_iter().map(|(id, _)| id))
            .collect(),
    };
    let mut targets = Vec::new();
    for id in wanted {
        if refused.contains(&id) {
            continue;
        }
        match find(id) {
            Some(doc) => targets.push((id, Some(doc))),
            None if db::kind_of(tx, id)?.is_some() => targets.push((id, None)),
            None => {}
        }
    }
    Ok(targets)
}

/// The item `id` right after `commit`: its document forked at that commit's frontier.
pub(super) fn past_of(doc: &LoroDoc, id: ItemId, commit: CommitId) -> Result<LoroDoc> {
    let unknown = || Error::UnknownCommit { item: id, commit };
    let end = doc.oplog_vv().get(&commit.peer).copied().unwrap_or(0);
    let start = doc
        .shallow_since_vv()
        .get(&commit.peer)
        .copied()
        .unwrap_or(0);
    if commit.counter < start || commit.counter >= end {
        return Err(unknown());
    }
    doc.fork_at(&Frontiers::from(commit.id()))
        .map_err(|_| unknown())
}

/// Sets every target back, in one transaction, one commit each with `message`, then derives again what changed.
pub(super) fn revert(
    tx: &Transaction<'_>,
    schema: &Schema,
    committer: Committer,
    targets: Vec<Target<'_>>,
    message: &str,
) -> Result<RevertReport> {
    let mut report = RevertReport::default();
    let mut touched = BTreeSet::new();
    for (id, past) in targets {
        let Some(doc) = db::load(tx, id)? else {
            if let Some(past) = past {
                let bytes = past.export(ExportMode::snapshot())?;
                match sync::merge_document(tx, schema, id, &bytes, committer)? {
                    Ok(_) => report.imported.push(id),
                    Err(reason) => report.refused.push(RefusedItem { item: id, reason }),
                }
            }
            continue;
        };
        let current = Item::read(id, &doc)?;
        let Some(kind_schema) = schema.get(current.kind()) else {
            report.unknown_kind.push(id);
            continue;
        };
        if current.writable_from() > kind_schema.schema_version() {
            report.newer.push(id);
            continue;
        }
        let (ops, created_since) = match past {
            None => (tombstone(true, current.is_deleted()), true),
            Some(past) => {
                let past = today_shape(tx, schema, kind_schema, id, past)?;
                if past.kind() != current.kind() {
                    report.refused.push(RefusedItem {
                        item: id,
                        reason: crate::Refusal::WrongItem,
                    });
                    continue;
                }
                let diff = diff(&past, &current, kind_schema);
                if diff.unknown_kept {
                    report.unknown_kept.push(id);
                }
                (diff.ops, false)
            }
        };
        if ops.is_empty() {
            report.unchanged.push(id);
            continue;
        }
        let change = Change {
            target: ChangeTarget::Update(id),
            ops,
            message: Some(message.to_owned()),
        };
        put_in(
            tx,
            schema,
            (committer, crate::ChangeSource::Write),
            change,
            &mut touched,
        )?;
        if created_since {
            report.deleted.push(id);
        } else {
            report.changed.push(id);
        }
    }
    derive::refresh(tx, schema, &touched)?;
    Ok(report)
}

/// The past item in today's shape: read from a fork of its document, never the store's, after the migration's steps
/// from its version (design §2.6), so a field a later version moved is compared where it is now.
fn today_shape(
    tx: &Transaction<'_>,
    schema: &Schema,
    kind_schema: &KindSchema,
    id: ItemId,
    past: &LoroDoc,
) -> Result<Item> {
    let scratch = past.fork();
    let read = Item::read(id, &scratch)?;
    if read.schema_version() < kind_schema.schema_version() {
        migrate::run_steps(
            tx,
            &scratch,
            id,
            (schema, kind_schema),
            read.schema_version(),
        )?;
        scratch.commit();
        return Item::read(id, &scratch);
    }
    Ok(read)
}

/// The operations that make `current` what `past` was, and whether something the schema doesn't know differed.
struct ItemDiff {
    ops: Vec<FieldOp>,
    unknown_kept: bool,
}

fn diff(past: &Item, current: &Item, schema: &KindSchema) -> ItemDiff {
    let mut ops = Vec::new();
    for (field, ty) in schema.fields() {
        let (p, c) = (past.field(field), current.field(field));
        match ty {
            FieldType::Scalar => match (scalar(p), scalar(c)) {
                (Some(p), c) if c != Some(p) => ops.push(FieldOp::Set(field.to_owned(), p.clone())),
                (None, Some(_)) => ops.push(FieldOp::Unset(field.to_owned())),
                _ => {}
            },
            FieldType::Text => {
                let (p, c) = (text(p), text(c));
                if p != c {
                    ops.push(FieldOp::SetText(field.to_owned(), p.to_owned()));
                }
            }
            FieldType::List => list_ops(field, list(p), list(c), &mut ops),
            FieldType::Counter => {
                let by = counter(p) - counter(c);
                if by != 0.0 {
                    ops.push(FieldOp::Increment(field.to_owned(), by));
                }
            }
        }
    }
    let unknown_field = past.fields().chain(current.fields()).any(|(field, _)| {
        schema.field_type(field).is_none() && past.field(field) != current.field(field)
    });

    let mut unknown_link = false;
    for (id, _) in current.links() {
        if !past.links().any(|(past_id, _)| past_id == id) {
            ops.push(FieldOp::Unlink(id));
        }
    }
    for (id, link) in past.links() {
        if current
            .links()
            .any(|(cur, cur_link)| cur == id && cur_link == link)
        {
            continue;
        }
        if schema.link_targets(&link.rel).is_none() {
            unknown_link = true;
            continue;
        }
        ops.push(FieldOp::Link {
            id,
            rel: link.rel.clone(),
            target: link.target,
            attrs: link.attrs.clone(),
        });
    }
    ops.extend(tombstone(past.is_deleted(), current.is_deleted()));
    ItemDiff {
        ops,
        unknown_kept: unknown_field || unknown_link,
    }
}

fn tombstone(past: bool, current: bool) -> Vec<FieldOp> {
    match (past, current) {
        (true, false) => vec![FieldOp::Delete],
        (false, true) => vec![FieldOp::Restore],
        _ => Vec::new(),
    }
}

fn scalar(value: Option<&Value>) -> Option<&Scalar> {
    match value {
        Some(Value::Scalar(s)) => Some(s),
        _ => None,
    }
}

fn text(value: Option<&Value>) -> &str {
    match value {
        Some(Value::Text(t)) => t,
        _ => "",
    }
}

fn list(value: Option<&Value>) -> &[Scalar] {
    match value {
        Some(Value::List(l)) => l,
        _ => &[],
    }
}

fn counter(value: Option<&Value>) -> f64 {
    match value {
        Some(Value::Counter(n)) => *n,
        _ => 0.0,
    }
}

/// The deletes and inserts that turn `current` into `past`, each index as the list reads when it's applied: entries
/// both keep stay, so a concurrent insert next to one merges.
fn list_ops(field: &str, past: &[Scalar], current: &[Scalar], ops: &mut Vec<FieldOp>) {
    let start = past.iter().zip(current).take_while(|(p, c)| p == c).count();
    let end = past[start..]
        .iter()
        .rev()
        .zip(current[start..].iter().rev())
        .take_while(|(p, c)| p == c)
        .count();
    let (p, c) = (
        &past[start..past.len() - end],
        &current[start..current.len() - end],
    );
    let mut at = start;
    for step in align(p, c) {
        match step {
            Step::Keep => at += 1,
            Step::Delete => ops.push(FieldOp::ListDelete(field.to_owned(), at)),
            Step::Insert(value) => {
                ops.push(FieldOp::ListInsert(field.to_owned(), at, value.clone()));
                at += 1;
            }
        }
    }
}

#[derive(Debug, PartialEq)]
enum Step<'a> {
    Keep,
    /// The current list's next entry goes.
    Delete,
    /// The past list's next entry comes back.
    Insert(&'a Scalar),
}

/// The steps from `current` to `past`, keeping a longest common subsequence; all deletes then all inserts when the
/// table would be larger than [`LIST_DIFF_CELLS`].
fn align<'a>(past: &'a [Scalar], current: &[Scalar]) -> Vec<Step<'a>> {
    let (n, m) = (past.len(), current.len());
    if n.saturating_mul(m) > LIST_DIFF_CELLS {
        let mut steps: Vec<Step> = current.iter().map(|_| Step::Delete).collect();
        steps.extend(past.iter().map(Step::Insert));
        return steps;
    }
    // lcs[i][j]: the longest common subsequence of past[i..] and current[j..]
    let mut lcs = vec![vec![0u32; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            lcs[i][j] = if past[i] == current[j] {
                lcs[i + 1][j + 1] + 1
            } else {
                lcs[i + 1][j].max(lcs[i][j + 1])
            };
        }
    }
    let (mut i, mut j) = (0, 0);
    let mut steps = Vec::with_capacity(n + m);
    while i < n || j < m {
        if i < n && j < m && past[i] == current[j] {
            steps.push(Step::Keep);
            i += 1;
            j += 1;
        } else if j < m && (i == n || lcs[i][j + 1] >= lcs[i + 1][j]) {
            steps.push(Step::Delete);
            j += 1;
        } else {
            steps.push(Step::Insert(&past[i]));
            i += 1;
        }
    }
    steps
}

#[cfg(test)]
mod tests;
