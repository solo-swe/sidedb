//! A change to one item: what [`Store::put`](crate::Store::put) writes, checked against the schema first.

use std::collections::BTreeMap;

use crate::{FieldType, ItemId, Kind, LinkId, Scalar};

/// A change to one item, written as one Loro commit: either every operation in it or none.
///
/// ```
/// use sidedb::{Change, Scalar};
/// let change = Change::create("task")
///     .set("title", "Sign-in page")
///     .set_text("description", "The page signs people in.")
///     .message("create a task");
/// ```
#[derive(Debug, Clone)]
pub struct Change {
    pub(crate) target: ChangeTarget,
    pub(crate) ops: Vec<FieldOp>,
    pub(crate) message: Option<String>,
}

#[derive(Debug, Clone)]
pub(crate) enum ChangeTarget {
    Create(Kind),
    Update(ItemId),
}

#[derive(Debug, Clone)]
pub(crate) enum FieldOp {
    Set(String, Scalar),
    Unset(String),
    SetText(String, String),
    InsertText(String, usize, String),
    DeleteText(String, usize, usize),
    Push(String, Scalar),
    /// Inserts a list entry at an index: only a revert writes it (design §4.5), from a diff of the list's values
    ListInsert(String, usize, Scalar),
    /// Deletes the list entry at an index: only a revert writes it
    ListDelete(String, usize),
    Increment(String, f64),
    Link {
        id: LinkId,
        rel: String,
        target: ItemId,
        attrs: BTreeMap<String, Scalar>,
    },
    Unlink(LinkId),
    Delete,
    Restore,
}

impl FieldOp {
    /// The field this operation writes, and the type it writes it as; `None` for what isn't a field.
    pub(crate) fn field(&self) -> Option<(&str, FieldType)> {
        match self {
            Self::Set(f, _) | Self::Unset(f) => Some((f, FieldType::Scalar)),
            Self::SetText(f, _) | Self::InsertText(f, ..) | Self::DeleteText(f, ..) => {
                Some((f, FieldType::Text))
            }
            Self::Push(f, _) | Self::ListInsert(f, ..) | Self::ListDelete(f, _) => {
                Some((f, FieldType::List))
            }
            Self::Increment(f, _) => Some((f, FieldType::Counter)),
            Self::Link { .. } | Self::Unlink(_) | Self::Delete | Self::Restore => None,
        }
    }

    /// The operation on the field's physical key instead of its name (ADR-004): what the document holds.
    pub(crate) fn on_key(mut self, key: &str) -> Self {
        match &mut self {
            Self::Set(f, _)
            | Self::Unset(f)
            | Self::SetText(f, _)
            | Self::InsertText(f, ..)
            | Self::DeleteText(f, ..)
            | Self::Push(f, _)
            | Self::ListInsert(f, ..)
            | Self::ListDelete(f, _)
            | Self::Increment(f, _) => key.clone_into(f),
            Self::Link { .. } | Self::Unlink(_) | Self::Delete | Self::Restore => {}
        }
        self
    }
}

impl Default for Change {
    fn default() -> Self {
        Self::new()
    }
}

impl Change {
    /// A change that creates an item of `kind`, with a new ID.
    #[must_use]
    pub fn create(kind: impl Into<Kind>) -> Self {
        Self::with_target(ChangeTarget::Create(kind.into()))
    }

    /// A change to the item `id`, which must exist.
    #[must_use]
    pub fn update(id: ItemId) -> Self {
        Self::with_target(ChangeTarget::Update(id))
    }

    /// A change whose item [`Items::create`](crate::api::Items::create) or [`Items::update`](crate::api::Items::update)
    /// gives.
    #[must_use]
    pub fn new() -> Self {
        Self::with_target(ChangeTarget::Create(Kind::new("")))
    }

    fn with_target(target: ChangeTarget) -> Self {
        Self {
            target,
            ops: Vec::new(),
            message: None,
        }
    }

    /// The change's operations and message, for `target`.
    pub(crate) fn targeting(&self, target: ChangeTarget) -> Self {
        Self {
            target,
            ops: self.ops.clone(),
            message: self.message.clone(),
        }
    }

    fn op(mut self, op: FieldOp) -> Self {
        self.ops.push(op);
        self
    }

    /// Writes a scalar field.
    #[must_use]
    pub fn set(self, field: impl Into<String>, value: impl Into<Scalar>) -> Self {
        self.op(FieldOp::Set(field.into(), value.into()))
    }

    /// Removes a scalar field's value.
    #[must_use]
    pub fn unset(self, field: impl Into<String>) -> Self {
        self.op(FieldOp::Unset(field.into()))
    }

    /// Makes a text field read `text`, written as the smallest edit from what it reads now, so a concurrent edit
    /// elsewhere in the text merges with it.
    #[must_use]
    pub fn set_text(self, field: impl Into<String>, text: impl Into<String>) -> Self {
        self.op(FieldOp::SetText(field.into(), text.into()))
    }

    /// Inserts `text` at `position`, counted in Unicode scalar values.
    #[must_use]
    pub fn insert_text(
        self,
        field: impl Into<String>,
        position: usize,
        text: impl Into<String>,
    ) -> Self {
        self.op(FieldOp::InsertText(field.into(), position, text.into()))
    }

    /// Deletes `len` characters from `position`, both counted in Unicode scalar values.
    #[must_use]
    pub fn delete_text(self, field: impl Into<String>, position: usize, len: usize) -> Self {
        self.op(FieldOp::DeleteText(field.into(), position, len))
    }

    /// Appends to a list field.
    #[must_use]
    pub fn push(self, field: impl Into<String>, value: impl Into<Scalar>) -> Self {
        self.op(FieldOp::Push(field.into(), value.into()))
    }

    /// Adds `by` (negative to subtract) to a counter field.
    #[must_use]
    pub fn increment(self, field: impl Into<String>, by: f64) -> Self {
        self.op(FieldOp::Increment(field.into(), by))
    }

    /// Adds a link of relation `rel` to `target`, with a new [`LinkId`].
    #[must_use]
    pub fn link(self, rel: impl Into<String>, target: ItemId) -> Self {
        self.link_with(rel, target, BTreeMap::new())
    }

    /// Adds a link with attributes, kept whole with the link.
    #[must_use]
    pub fn link_with(
        self,
        rel: impl Into<String>,
        target: ItemId,
        attrs: BTreeMap<String, Scalar>,
    ) -> Self {
        self.op(FieldOp::Link {
            id: LinkId::generate(),
            rel: rel.into(),
            target,
            attrs,
        })
    }

    /// Removes the link `id`.
    #[must_use]
    pub fn unlink(self, id: LinkId) -> Self {
        self.op(FieldOp::Unlink(id))
    }

    /// Puts the tombstone on the item: it stays, with its history, and merges like any other change.
    #[must_use]
    pub fn delete(self) -> Self {
        self.op(FieldOp::Delete)
    }

    /// Takes the tombstone off.
    #[must_use]
    pub fn restore(self) -> Self {
        self.op(FieldOp::Restore)
    }

    /// The commit message, kept in the item's history.
    #[must_use]
    pub fn message(mut self, message: impl Into<String>) -> Self {
        self.message = Some(message.into());
        self
    }
}
