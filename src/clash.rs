//! Clashes (ADR-010): a scalar field two or more replicas wrote apart from each other, with different values. One is
//! read from its item's history, which every replica holds, so each finds the same ones; nothing about it is stored in
//! the document, and any later write of the field, by a replica that held every side, settles it.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::{self, Write as _};
use std::str::FromStr;

use loro::{
    ChangeMeta, ContainerID, ContainerType, Frontiers, ID, JsonMapOp, JsonOpContent, LoroDoc,
    VersionVector,
};

use crate::history::revision_of;
use crate::item::FIELDS;
use crate::{Author, FieldType, Item, ItemId, ItemRevisionId, KindSchema, Result, Scalar, Value};

/// A scalar field written on two or more replicas apart from each other, with different values, that nobody has settled:
/// no later write of it knew them all. The merge keeps one of the values, arbitrarily; a rule
/// ([`KindSchema::resolve`]) or a person ([`Clashes::settle`](crate::Clashes::settle)) decides.
///
/// Every replica that holds the same changes lists the same clash, with the same sides.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
#[non_exhaustive]
pub struct Clash {
    /// What [`Clashes::settle`](crate::Clashes::settle) takes.
    pub id: ClashId,
    pub item: ItemId,
    /// The field, by its name at the database's schema version; by the key the document holds it under when the version
    /// doesn't know it.
    pub field: String,
    /// What the field reads as now; `None` when it's unset.
    pub kept: Option<Scalar>,
    /// The writes that clash, two or more: earliest first by Lamport time, then by peer, the same on every replica. Two
    /// of them can hold one value, when a third differs.
    pub sides: Vec<ClashSide>,
}

/// One of the writes a [`Clash`] is between.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
#[non_exhaustive]
pub struct ClashSide {
    /// `None` for a write that unset the field.
    pub value: Option<Scalar>,
    /// The item's revision that wrote it.
    pub revision: ItemRevisionId,
    /// Who wrote it, as its writer claimed.
    pub author: Option<Author>,
    /// When, in milliseconds since the Unix epoch, by its writer's clock.
    pub time: Option<i64>,
}

/// Names a [`Clash`]: its item, its field and its sides' revisions. A side more, or a settlement, makes it another, so a
/// choice made between two values is never taken for one between three.
///
/// It's written and read as text (`Display`, `FromStr`): `<item>.<field>.<revision>+<revision>`, with every character
/// of the field but ASCII letters, digits, `_` and `-` as `%XX`, so it's one word on a command line.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ClashId {
    pub(crate) item: ItemId,
    pub(crate) field: String,
    revisions: BTreeSet<ItemRevisionId>,
}

impl ClashId {
    pub(crate) fn new(item: ItemId, field: &str, sides: &[ClashSide]) -> Self {
        Self {
            item,
            field: field.to_owned(),
            revisions: sides.iter().map(|side| side.revision).collect(),
        }
    }
}

impl fmt::Display for ClashId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.", self.item, encoded(&self.field))?;
        for (n, revision) in self.revisions.iter().enumerate() {
            if n > 0 {
                f.write_str("+")?;
            }
            write!(f, "{revision}")?;
        }
        Ok(())
    }
}

/// As its text.
impl serde::Serialize for ClashId {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

/// Text that isn't a [`ClashId`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("not a clash: one is the id a list of clashes gave")]
pub struct MalformedClashId;

impl FromStr for ClashId {
    type Err = MalformedClashId;

    fn from_str(text: &str) -> std::result::Result<Self, MalformedClashId> {
        let read = || {
            let (item, rest) = text.split_once('.')?;
            let (field, revisions) = rest.split_once('.')?;
            Some(Self {
                item: item.parse().ok()?,
                field: decoded(field)?,
                revisions: revisions
                    .split('+')
                    .map(|revision| revision.parse().ok())
                    .collect::<Option<_>>()?,
            })
        };
        // One text for each clash: its revisions in order and each once, and no other way to write an ID or a field
        read()
            .filter(|id| id.revisions.len() > 1 && id.to_string() == text)
            .ok_or(MalformedClashId)
    }
}

/// A field's name in the text of an ID or a position: ASCII letters, digits, `_` and `-` as they are, any other byte as
/// `%XX`. So no name holds a separator, and none can drive a terminal it's printed on.
pub(crate) fn encoded(name: &str) -> String {
    let mut text = String::with_capacity(name.len());
    for byte in name.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-') {
            text.push(char::from(byte));
        } else {
            let _ = write!(text, "%{byte:02X}");
        }
    }
    text
}

/// The name [`encoded`] wrote; also of text it writes otherwise, which the caller compares.
pub(crate) fn decoded(text: &str) -> Option<String> {
    let mut bytes = Vec::with_capacity(text.len());
    let mut rest = text.as_bytes();
    while let Some((&byte, after)) = rest.split_first() {
        if byte == b'%' {
            let (digits, after) = after.split_at_checked(2)?;
            bytes.push(u8::from_str_radix(std::str::from_utf8(digits).ok()?, 16).ok()?);
            rest = after;
        } else {
            bytes.push(byte);
            rest = after;
        }
    }
    String::from_utf8(bytes).ok()
}

/// The message of a revision a rule settled a clash with (ADR-006): a clash between two such is left to a person, so
/// replicas whose rules differ never settle each other's choice back and forth.
pub(crate) const RESOLUTION: &str = "sidedb: settle a concurrent write";

/// The most changes written apart from others that an item's clashes are looked for in: finding them takes time in the
/// square of that number, on a document a remote gave (design §5). An item with more has none listed, on any replica.
pub(crate) const MAX_APART: usize = 2_000;

/// A clash as the search finds it, before a rule is asked.
pub(crate) struct FoundClash {
    pub(crate) clash: Clash,
    /// Whether a rule wrote every side, each settling an earlier clash ([`RESOLUTION`]).
    pub(crate) between_rules: bool,
}

/// The clashes of `item`, whose document is `doc`, by field. Fields are named as `kind`, its kind's schema, names their
/// keys. An older key of a converted field isn't one of its own (ADR-004), and a key the version doesn't know is hidden
/// by a field of that name, as in the item.
pub(crate) fn find(
    doc: &LoroDoc,
    item: &Item,
    kind: Option<&KindSchema>,
) -> Result<Vec<FoundClash>> {
    let mut found: Vec<FoundClash> = field_clashes(doc)?
        .into_iter()
        .filter_map(|(key, writes)| {
            let field = match kind {
                Some(kind) => match kind.name_of_key(&key) {
                    Some(name) if kind.field_type(name) == Some(FieldType::Scalar) => {
                        name.to_owned()
                    }
                    None if !kind.is_lineage_key(&key) && kind.field_type(&key).is_none() => key,
                    _ => return None,
                },
                None => key,
            };
            let mut between_rules = true;
            let sides: Vec<ClashSide> = writes
                .into_iter()
                .filter_map(|write| {
                    let revision = revision_of(doc, write.op)?;
                    between_rules &= revision.message.as_deref() == Some(RESOLUTION);
                    Some(ClashSide {
                        value: write.value,
                        revision: revision.id,
                        author: revision.author,
                        time: revision.time,
                    })
                })
                .collect();
            let kept = match item.field(&field) {
                Some(Value::Scalar(scalar)) => Some(scalar.clone()),
                _ => None,
            };
            Some(FoundClash {
                clash: Clash {
                    id: ClashId::new(item.id(), &field, &sides),
                    item: item.id(),
                    field,
                    kept,
                    sides,
                },
                between_rules,
            })
        })
        .collect();
    found.sort_by(|a, b| a.clash.field.cmp(&b.clash.field));
    Ok(found)
}

/// The clashes [`find`] finds, whoever wrote their sides.
pub(crate) fn unsettled(
    doc: &LoroDoc,
    item: &Item,
    kind: Option<&KindSchema>,
) -> Result<Vec<Clash>> {
    let found = find(doc, item, kind)?;
    Ok(found.into_iter().map(|found| found.clash).collect())
}

/// Whether both lists, each by field, name the same clashes. By their IDs, which the values follow from: a side that
/// wrote NaN never equals itself.
pub(crate) fn same_clashes(a: &[Clash], b: &[Clash]) -> bool {
    a.iter()
        .map(|clash| &clash.id)
        .eq(b.iter().map(|clash| &clash.id))
}

/// How far a trim of `doc` may go and keep its clashes (ADR-010): the changes every side of each of them knew. `None`
/// when it has none.
pub(crate) fn trim_limit(doc: &LoroDoc) -> Result<Option<VersionVector>> {
    let mut limit: Option<VersionVector> = None;
    for write in field_clashes(doc)?.into_values().flatten() {
        let Some(change) = doc.get_change(write.op) else {
            continue;
        };
        let known = known_through(doc, &written_after(&change));
        limit = Some(match limit {
            Some(limit) => common(&limit, &known),
            None => known,
        });
    }
    Ok(limit)
}

/// The changes both versions hold.
pub(crate) fn common(a: &VersionVector, b: &VersionVector) -> VersionVector {
    let mut common = VersionVector::new();
    for (peer, counter) in a.iter() {
        let held = b.get(peer).copied().unwrap_or(0).min(*counter);
        if held > 0 {
            common.insert(*peer, held);
        }
    }
    common
}

/// A write of a field, by the document's key for it.
struct FieldWrite {
    /// `None`: unset.
    value: Option<Scalar>,
    op: ID,
    lamport: u32,
}

/// One of the document's changes, by its place in its history.
struct ChangeSpan {
    peer: u64,
    lamport: u32,
    first: i32,
    last: i32,
    /// The changes it was written right after, its peer's own included, each by an operation it knew.
    after: BTreeSet<(u64, i32)>,
    /// Whether it was written apart from one before it in this order: it didn't know them all.
    apart: bool,
}

/// Each scalar field's writes no later write of it knew, by its key: only of the fields where those hold different
/// values. None for a document with more than [`MAX_APART`] changes written apart.
fn field_clashes(doc: &LoroDoc) -> Result<BTreeMap<String, Vec<FieldWrite>>> {
    let changes = changes_of(doc);
    let apart = changes.iter().filter(|change| change.apart).count();
    // With none, each change knew every one before it. Most documents end here, their operations never read
    if apart == 0 || apart > MAX_APART {
        return Ok(BTreeMap::new());
    }
    let mut writes = writes_of(doc)?;
    let mut last: BTreeMap<String, Vec<FieldWrite>> = BTreeMap::new();
    for change in &changes {
        let (peer, first) = (change.peer, change.first);
        let mut known = None;
        for counter in first..=change.last {
            let Some((key, value)) = writes.remove(&(peer, counter)) else {
                continue;
            };
            let standing = last.entry(key).or_default();
            if change.apart {
                let known = known.get_or_insert_with(|| known_through(doc, &change.after));
                standing.retain(|write| write.op.peer != peer && !known.includes_id(write.op));
            } else {
                standing.clear();
            }
            standing.push(FieldWrite {
                value,
                op: ID::new(peer, counter),
                lamport: change.lamport.saturating_add(counter.abs_diff(first)),
            });
        }
    }
    last.retain(|_, writes| {
        let first = writes[0].value.as_ref();
        writes
            .iter()
            .any(|write| !same(write.value.as_ref(), first))
    });
    for writes in last.values_mut() {
        writes.sort_by_key(|write| (write.lamport, write.op.peer));
    }
    Ok(last)
}

/// Whether two writes agree: one value, or both unset. Two NaNs do, though they don't compare equal.
fn same(a: Option<&Scalar>, b: Option<&Scalar>) -> bool {
    a == b || matches!((a, b), (Some(a), Some(b)) if a.order(b) == std::cmp::Ordering::Equal)
}

/// The document's changes since its trim, each after every change it knew, from their metadata alone.
fn changes_of(doc: &LoroDoc) -> Vec<ChangeSpan> {
    let since = doc.shallow_since_vv();
    let mut changes = Vec::new();
    for (peer, end) in doc.oplog_vv().iter() {
        let mut counter = since.get(peer).copied().unwrap_or(0);
        while counter < *end {
            let Some(change) = doc.get_change(ID::new(*peer, counter)) else {
                break;
            };
            let first = change.id.counter;
            let len = i32::try_from(change.len).unwrap_or(i32::MAX);
            let last = first.saturating_add(len.saturating_sub(1)).max(counter);
            changes.push(ChangeSpan {
                peer: *peer,
                lamport: change.lamport,
                first,
                last,
                after: written_after(&change),
                apart: false,
            });
            counter = last.saturating_add(1);
        }
    }
    changes.sort_by_key(|change| (change.lamport, change.peer));
    // The last operations of the changes no later one was written after
    let mut latest: BTreeSet<(u64, i32)> = BTreeSet::new();
    let mut apart = 0;
    for change in &mut changes {
        change.apart = !latest.is_subset(&change.after);
        apart += usize::from(change.apart);
        if apart > MAX_APART {
            break;
        }
        for known in &change.after {
            latest.remove(known);
        }
        latest.insert((change.peer, change.last));
    }
    changes
}

/// The operations `change` was written right after: those it depends on, and its peer's own before it.
fn written_after(change: &ChangeMeta) -> BTreeSet<(u64, i32)> {
    let mut after: BTreeSet<(u64, i32)> =
        change.deps.iter().map(|id| (id.peer, id.counter)).collect();
    if change.id.counter > 0 {
        after.insert((change.id.peer, change.id.counter - 1));
    }
    after
}

/// Writes by their operation, its peer and counter: each a key and its value, `None` when it unset it.
type WritesByOperation = BTreeMap<(u64, i32), (String, Option<Scalar>)>;

/// Every scalar field write the document holds since its trim.
fn writes_of(doc: &LoroDoc) -> Result<WritesByOperation> {
    let fields = ContainerID::new_root(FIELDS, ContainerType::Map);
    let json = doc.export_json_updates_without_peer_compression(
        &doc.shallow_since_vv().to_vv(),
        &doc.oplog_vv(),
    )?;
    let mut writes = BTreeMap::new();
    for change in json.changes {
        for op in change.ops {
            if op.container != fields {
                continue;
            }
            if let JsonOpContent::Map(map_op) = op.content {
                let write = match map_op {
                    JsonMapOp::Insert { key, value } => (key, Scalar::from_loro(&value)),
                    JsonMapOp::Delete { key } => (key, None),
                };
                writes.insert((change.id.peer, op.counter), write);
            }
        }
    }
    Ok(writes)
}

/// Every change known to one that was written right after `after`, those included.
fn known_through(doc: &LoroDoc, after: &BTreeSet<(u64, i32)>) -> VersionVector {
    let mut known = VersionVector::new();
    for (peer, counter) in after {
        // `None` for one a trim dropped: nothing it knew is in the document either
        if let Some(version) = doc.frontiers_to_vv(&Frontiers::from(ID::new(*peer, *counter))) {
            known.merge(&version);
        }
    }
    known
}

#[cfg(test)]
mod tests;
