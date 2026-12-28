//! A change to one item: what [`Store::put`](crate::Store::put) writes, checked against the schema first.

use std::collections::BTreeMap;

use crate::{FieldType, ItemId, ItemVersion, Kind, LinkId, Scalar};

/// A change to one item, written as one revision of it: either every operation in it or none.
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
    Update {
        id: ItemId,
        /// The version the change was made from (ADR-016); `None` for a change that says itself what it replaces, made
        /// from the latest.
        read_at: Option<ItemVersion>,
    },
}

#[derive(Debug, Clone)]
pub(crate) enum FieldOp {
    Set(String, Scalar),
    Unset(String),
    /// Unsets the field, then sets it when there is a value: how a clash is settled (ADR-010). A write also of the value
    /// the field has, which a `Set` leaves out.
    Settle(String, Option<Scalar>),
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
            Self::Set(f, _) | Self::Unset(f) | Self::Settle(f, _) => Some((f, FieldType::Scalar)),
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
            | Self::Settle(f, _)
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
        Self::with_target(ChangeTarget::Update { id, read_at: None })
    }

    /// A change whose item [`Items::create`](crate::Items::create) or [`Items::update`](crate::Items::update)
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

    /// Settles a scalar field's clash with `value`, `None` to unset it.
    pub(crate) fn settle(self, field: impl Into<String>, value: Option<Scalar>) -> Self {
        self.op(FieldOp::Settle(field.into(), value))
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

    /// The revision's message, kept in the item's history.
    #[must_use]
    pub fn message(mut self, message: impl Into<String>) -> Self {
        self.message = Some(message.into());
        self
    }

    /// The change `json` writes: an item to create (`"create"`, its kind) or update (`"update"`, its ID, and
    /// `"read_at"`, the [`ItemVersion`] it was made from), its operations in order as the schema's lens writes its own,
    /// each named by `"op"`, and a message:
    /// ```json
    /// {"create": "task", "ops": [{"op": "set", "field": "title", "value": "Sign-in page"},
    ///                            {"op": "link", "rel": "depends_on", "target": "<an item's ID>"}],
    ///  "message": "plan the sign-in"}
    /// ```
    /// The operations: `set` and `push` (`field`, `value`), `unset` (`field`), `set_text` (`field`, `text`),
    /// `insert_text` (`field`, `at`, `text`), `delete_text` (`field`, `at`, `len`), `increment` (`field`, `by`), `link`
    /// (`rel`, `target`, and `attrs`, a map), `unlink` (`link`, its ID), `delete` and `restore`.
    ///
    /// # Errors
    /// [`Error::MalformedChange`](crate::Error::MalformedChange) for JSON that isn't a change: neither or both of
    /// `create` and `update`, an update without `read_at`, an operation it doesn't know, a malformed ID or version.
    pub fn from_json(json: &str) -> crate::Result<Self> {
        Self::from_json_at(json, None)
    }

    /// [`Change::from_json`] of the JSON at `line` of what an import reads, which a refusal names.
    pub(crate) fn from_json_at(json: &str, line: Option<usize>) -> crate::Result<Self> {
        let malformed = |reason: String| crate::Error::MalformedChange { line, reason };
        let line: json::ChangeJson =
            serde_json::from_str(json).map_err(|e| malformed(e.to_string()))?;
        line.change().map_err(malformed)
    }
}

#[cfg(test)]
mod tests;

/// [`Change::from_json`]'s form.
mod json {
    use std::collections::BTreeMap;

    use serde::Deserialize;

    use super::{Change, ChangeTarget, FieldOp};
    use crate::schema::JsonScalar;
    use crate::{ItemId, Kind, LinkId};

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    pub(super) struct ChangeJson {
        create: Option<String>,
        update: Option<String>,
        read_at: Option<String>,
        #[serde(default)]
        ops: Vec<OpJson>,
        message: Option<String>,
    }

    #[derive(Deserialize)]
    #[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
    enum OpJson {
        Set {
            field: String,
            value: JsonScalar,
        },
        Unset {
            field: String,
        },
        SetText {
            field: String,
            text: String,
        },
        InsertText {
            field: String,
            at: usize,
            text: String,
        },
        DeleteText {
            field: String,
            at: usize,
            len: usize,
        },
        Push {
            field: String,
            value: JsonScalar,
        },
        Increment {
            field: String,
            by: f64,
        },
        Link {
            rel: String,
            target: String,
            #[serde(default)]
            attrs: BTreeMap<String, JsonScalar>,
        },
        Unlink {
            link: String,
        },
        Delete,
        Restore,
    }

    impl ChangeJson {
        pub(super) fn change(self) -> Result<Change, String> {
            let target =
                match (self.create, self.update, self.read_at) {
                    (Some(kind), None, None) => ChangeTarget::Create(Kind::new(kind)),
                    (None, Some(id), Some(version)) => ChangeTarget::Update {
                        id: item_id(&id)?,
                        read_at: Some(version.parse().map_err(
                            |e: crate::MalformedItemVersion| format!("{version} is {e}"),
                        )?),
                    },
                    (None, Some(_), None) => {
                        return Err(
                        "an update names the version of the item it was made from (\"read_at\")"
                            .into(),
                    );
                    }
                    (Some(_), None, Some(_)) => {
                        return Err("a new item was read at no version (\"read_at\")".into());
                    }
                    _ => {
                        return Err(
                            "a change either creates (\"create\") or updates (\"update\")".into(),
                        );
                    }
                };
            let ops = self
                .ops
                .into_iter()
                .map(OpJson::op)
                .collect::<Result<Vec<_>, _>>()?;
            Ok(Change {
                target,
                ops,
                message: self.message,
            })
        }
    }

    impl OpJson {
        fn op(self) -> Result<FieldOp, String> {
            Ok(match self {
                Self::Set { field, value } => FieldOp::Set(field, value.0),
                Self::Unset { field } => FieldOp::Unset(field),
                Self::SetText { field, text } => FieldOp::SetText(field, text),
                Self::InsertText { field, at, text } => FieldOp::InsertText(field, at, text),
                Self::DeleteText { field, at, len } => FieldOp::DeleteText(field, at, len),
                Self::Push { field, value } => FieldOp::Push(field, value.0),
                Self::Increment { field, by } => FieldOp::Increment(field, by),
                Self::Link { rel, target, attrs } => FieldOp::Link {
                    id: LinkId::generate(),
                    rel,
                    target: item_id(&target)?,
                    attrs: attrs.into_iter().map(|(k, v)| (k, v.0)).collect(),
                },
                Self::Unlink { link } => FieldOp::Unlink(
                    link.parse::<LinkId>()
                        .map_err(|_| format!("{link} is not a link's ID"))?,
                ),
                Self::Delete => FieldOp::Delete,
                Self::Restore => FieldOp::Restore,
            })
        }
    }

    fn item_id(text: &str) -> Result<ItemId, String> {
        text.parse()
            .map_err(|_| format!("{text} is not an item's ID"))
    }
}
