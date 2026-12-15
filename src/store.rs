//! The store: items read and written through their documents, every write checked against the schema.
//!
//! The documents are kept in memory for now; S3 keeps them in a SQLite file, with `Store::open(path, schema)`.

use std::collections::{BTreeMap, HashMap};

use loro::{ExportMode, LoroDoc, LoroValue, UpdateOptions};

use crate::change::{ChangeTarget, FieldOp};
use crate::item::{self, COUNTER_PREFIX, FIELDS, ITEM, LINKS, LIST_PREFIX, Link, TEXT_PREFIX};
use crate::{Change, Error, Item, ItemId, Kind, KindSchema, Result, Schema};

/// A replica's items.
///
/// Each store writes as a fresh random Loro peer, drawn when it opens and never stored: two writers sharing a peer
/// would corrupt a document (design §3.4).
#[derive(Debug)]
pub struct Store {
    schema: Schema,
    peer: u64,
    snapshots: HashMap<ItemId, Vec<u8>>,
}

impl Store {
    /// A store that keeps its items in memory, gone when it is dropped.
    #[must_use]
    pub fn in_memory(schema: Schema) -> Self {
        Self {
            schema,
            // Loro draws a new document's peer at random: the store takes that one
            peer: LoroDoc::new().peer_id(),
            snapshots: HashMap::new(),
        }
    }

    /// The item `id`, or `None` when this replica has no such item.
    ///
    /// # Errors
    /// [`Error::MalformedDocument`] when its document doesn't hold an item.
    pub fn get(&self, id: ItemId) -> Result<Option<Item>> {
        self.snapshots
            .get(&id)
            .map(|bytes| Item::read(id, &load(bytes)?))
            .transpose()
    }

    /// Writes `change` as one commit to its item, creating the item for [`Change::create`], and returns its ID.
    ///
    /// Nothing is written when any of its operations is refused.
    ///
    /// # Errors
    /// - [`Error::UnknownKind`] for a kind the schema doesn't have, also an existing item's;
    /// - [`Error::ItemNotFound`] for an update to an item this replica doesn't have;
    /// - [`Error::UnknownField`] or [`Error::FieldTypeMismatch`] for a field the kind doesn't have, or written as
    ///   another type;
    /// - [`Error::TextOutOfRange`] for a text edit past the text's end;
    /// - [`Error::UnknownRelation`] or [`Error::LinkTargetKind`] for a link the kind doesn't allow; a target this
    ///   replica doesn't have yet is allowed, since a sync may bring it;
    /// - [`Error::UnknownLink`] for removing a link the item doesn't have.
    pub fn put(&mut self, change: Change) -> Result<ItemId> {
        let (id, doc, kind) = match &change.target {
            ChangeTarget::Create(kind) => (ItemId::generate(), LoroDoc::new(), kind.clone()),
            ChangeTarget::Update(id) => {
                let bytes = self.snapshots.get(id).ok_or(Error::ItemNotFound(*id))?;
                let doc = load(bytes)?;
                let kind = Item::read(*id, &doc)?.kind().clone();
                (*id, doc, kind)
            }
        };
        let kind_schema = self
            .schema
            .get(&kind)
            .ok_or_else(|| Error::UnknownKind(kind.clone()))?;
        self.check(id, &kind, kind_schema, &doc, &change.ops)?;

        doc.set_peer_id(self.peer)?;
        if matches!(change.target, ChangeTarget::Create(_)) {
            let meta = doc.get_map(ITEM);
            meta.insert("id", id.to_string())?;
            meta.insert("kind", kind.as_str())?;
        }
        for op in change.ops {
            apply(&doc, op)?;
        }
        if let Some(message) = &change.message {
            doc.set_next_commit_message(message);
        }
        doc.commit();
        self.snapshots
            .insert(id, doc.export(ExportMode::snapshot())?);
        Ok(id)
    }

    fn check(
        &self,
        id: ItemId,
        kind: &Kind,
        schema: &KindSchema,
        doc: &LoroDoc,
        ops: &[FieldOp],
    ) -> Result<()> {
        let mut text_lens: BTreeMap<&str, usize> = BTreeMap::new();
        let mut links_added = Vec::new();
        for op in ops {
            if let Some((field, written)) = op.field() {
                let actual = schema
                    .field_type(field)
                    .ok_or_else(|| Error::UnknownField {
                        kind: kind.clone(),
                        field: field.to_owned(),
                    })?;
                if actual != written {
                    return Err(Error::FieldTypeMismatch {
                        field: field.to_owned(),
                        actual,
                        written,
                    });
                }
            }
            match op {
                FieldOp::SetText(field, text) => {
                    text_lens.insert(field, text.chars().count());
                }
                FieldOp::InsertText(field, position, text) => {
                    let len = text_lens
                        .entry(field)
                        .or_insert_with(|| doc.get_text(text_container(field)).len_unicode());
                    if *position > *len {
                        return Err(out_of_range(field, *position, *len));
                    }
                    *len += text.chars().count();
                }
                FieldOp::DeleteText(field, position, count) => {
                    let len = text_lens
                        .entry(field)
                        .or_insert_with(|| doc.get_text(text_container(field)).len_unicode());
                    let end = position.saturating_add(*count);
                    if end > *len {
                        return Err(out_of_range(field, end, *len));
                    }
                    *len -= count;
                }
                FieldOp::Link {
                    id: link,
                    rel,
                    target,
                    ..
                } => {
                    let targets =
                        schema
                            .link_targets(rel)
                            .ok_or_else(|| Error::UnknownRelation {
                                kind: kind.clone(),
                                rel: rel.clone(),
                            })?;
                    if !targets.is_empty()
                        && let Some(target_item) = self.get(*target)?
                        && !targets.contains(target_item.kind())
                    {
                        return Err(Error::LinkTargetKind {
                            rel: rel.clone(),
                            target: *target,
                            target_kind: target_item.kind().clone(),
                        });
                    }
                    links_added.push(*link);
                }
                FieldOp::Unlink(link) => {
                    let present = doc.get_map(LINKS).get(&link.to_string()).is_some()
                        || links_added.contains(link);
                    if !present {
                        return Err(Error::UnknownLink {
                            item: id,
                            link: *link,
                        });
                    }
                }
                FieldOp::Set(..)
                | FieldOp::Unset(_)
                | FieldOp::Push(..)
                | FieldOp::Increment(..)
                | FieldOp::Delete
                | FieldOp::Restore => {}
            }
        }
        Ok(())
    }

    /// The item's whole document, as a sync would send it.
    #[cfg(test)]
    pub(crate) fn snapshot(&self, id: ItemId) -> Vec<u8> {
        self.snapshots[&id].clone()
    }

    /// Merges a document another replica sent into this one's copy of the item, or takes it as a new item.
    #[cfg(test)]
    pub(crate) fn merge(&mut self, id: ItemId, bytes: &[u8]) -> Result<()> {
        // Checked alone first: merged into ours, another item's `id` could lose to ours and go unseen
        Item::read(id, &load(bytes)?)?;
        let doc = match self.snapshots.get(&id) {
            Some(ours) => load(ours)?,
            None => LoroDoc::new(),
        };
        doc.import(bytes)?;
        self.snapshots
            .insert(id, doc.export(ExportMode::snapshot())?);
        Ok(())
    }
}

fn load(bytes: &[u8]) -> Result<LoroDoc> {
    let doc = LoroDoc::new();
    doc.import(bytes)?;
    Ok(doc)
}

fn apply(doc: &LoroDoc, op: FieldOp) -> Result<()> {
    match op {
        FieldOp::Set(field, value) => doc.get_map(FIELDS).insert(&field, LoroValue::from(value))?,
        FieldOp::Unset(field) => doc.get_map(FIELDS).delete(&field)?,
        FieldOp::SetText(field, text) => doc
            .get_text(text_container(&field))
            .update(&text, UpdateOptions::default())
            .expect("an update without a timeout can't time out"),
        FieldOp::InsertText(field, position, text) => doc
            .get_text(text_container(&field))
            .insert(position, &text)?,
        FieldOp::DeleteText(field, position, len) => {
            doc.get_text(text_container(&field)).delete(position, len)?;
        }
        FieldOp::Push(field, value) => doc
            .get_list(format!("{LIST_PREFIX}{field}"))
            .push(LoroValue::from(value))?,
        FieldOp::Increment(field, by) => doc
            .get_counter(format!("{COUNTER_PREFIX}{field}"))
            .increment(by)?,
        FieldOp::Link {
            id,
            rel,
            target,
            attrs,
        } => doc.get_map(LINKS).insert(
            &id.to_string(),
            item::link_value(&Link { rel, target, attrs }),
        )?,
        FieldOp::Unlink(id) => doc.get_map(LINKS).delete(&id.to_string())?,
        FieldOp::Delete => doc.get_map(ITEM).insert("deleted", true)?,
        FieldOp::Restore => doc.get_map(ITEM).insert("deleted", false)?,
    }
    Ok(())
}

fn text_container(field: &str) -> String {
    format!("{TEXT_PREFIX}{field}")
}

fn out_of_range(field: &str, position: usize, len: usize) -> Error {
    Error::TextOutOfRange {
        field: field.to_owned(),
        position,
        len,
    }
}

#[cfg(test)]
mod tests;
