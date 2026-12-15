//! What the index answers: lists filtered by indexed fields, links both ways, and full-text search (design §2.4).

use crate::{ItemId, Kind, LinkId, Scalar};

/// A list of items: of one kind or any, matching every condition on indexed fields, in ID order (creation order).
///
/// Items with the tombstone are left out unless [`Query::with_deleted`] asks for them.
///
/// ```
/// use sidedb::{Query, Scalar};
/// let open_in_s3 = Query::kind("task")
///     .is_in("status", [Scalar::from("todo"), Scalar::from("in_progress")])
///     .eq("sprint", "S3");
/// ```
#[derive(Debug, Clone, Default)]
pub struct Query {
    pub(crate) kind: Option<Kind>,
    pub(crate) conditions: Vec<(String, Condition)>,
    pub(crate) with_deleted: bool,
    pub(crate) limit: Option<u32>,
}

#[derive(Debug, Clone)]
pub(crate) enum Condition {
    Eq(Scalar),
    In(Vec<Scalar>),
}

impl Query {
    /// Every item, of any kind.
    #[must_use]
    pub fn all() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn kind(kind: impl Into<Kind>) -> Self {
        Self {
            kind: Some(kind.into()),
            ..Self::default()
        }
    }

    /// Items whose indexed `field` equals `value`. Integers and floats compare by number: `2` matches `2.0`.
    #[must_use]
    pub fn eq(mut self, field: impl Into<String>, value: impl Into<Scalar>) -> Self {
        self.conditions
            .push((field.into(), Condition::Eq(value.into())));
        self
    }

    /// Items whose indexed `field` equals any of `values`; none matches nothing.
    #[must_use]
    pub fn is_in(
        mut self,
        field: impl Into<String>,
        values: impl IntoIterator<Item = Scalar>,
    ) -> Self {
        self.conditions
            .push((field.into(), Condition::In(values.into_iter().collect())));
        self
    }

    #[must_use]
    pub fn with_deleted(mut self) -> Self {
        self.with_deleted = true;
        self
    }

    #[must_use]
    pub fn limit(mut self, limit: u32) -> Self {
        self.limit = Some(limit);
        self
    }
}

/// Which end of its links an item is at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    /// Links the item holds, to their targets.
    Outgoing,
    /// Links other items hold to it.
    Incoming,
}

/// A link as the index has it: from the item that holds it to its target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Edge {
    pub link: LinkId,
    pub rel: String,
    pub from: ItemId,
    pub to: ItemId,
}
