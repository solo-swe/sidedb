//! Kinds and their schemas (design §2.3): what an application registers, and what a write is checked against.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

/// The application's name for what an item is (atm: `task`, `review`): set when the item is created, never changed.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Kind(String);

impl Kind {
    #[must_use]
    pub fn new(name: impl Into<String>) -> Self {
        Self(name.into())
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for Kind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<&str> for Kind {
    fn from(name: &str) -> Self {
        Self::new(name)
    }
}

/// How a field merges when two replicas change it (design §2.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FieldType {
    /// Kept whole; the last writer wins, and a concurrent write is reported.
    Scalar,
    /// Merged character by character.
    Text,
    /// An ordered list both sides append to; both appends are kept.
    List,
    /// A number both sides increment; both increments count.
    Counter,
}

/// A kind's fields and link relations.
#[derive(Debug, Clone, Default)]
pub struct KindSchema {
    fields: BTreeMap<String, FieldType>,
    links: BTreeMap<String, BTreeSet<Kind>>,
}

impl KindSchema {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn field(mut self, name: impl Into<String>, field_type: FieldType) -> Self {
        self.fields.insert(name.into(), field_type);
        self
    }

    /// A link relation, and the kinds its target may be; no kinds means any kind.
    #[must_use]
    pub fn link<K: Into<Kind>>(
        mut self,
        rel: impl Into<String>,
        targets: impl IntoIterator<Item = K>,
    ) -> Self {
        self.links
            .insert(rel.into(), targets.into_iter().map(Into::into).collect());
        self
    }

    #[must_use]
    pub fn field_type(&self, name: &str) -> Option<FieldType> {
        self.fields.get(name).copied()
    }

    /// The kinds a link of `rel` may point to (empty: any), or `None` when the kind has no such relation.
    #[must_use]
    pub fn link_targets(&self, rel: &str) -> Option<&BTreeSet<Kind>> {
        self.links.get(rel)
    }
}

/// Every kind an application registers.
#[derive(Debug, Clone, Default)]
pub struct Schema {
    kinds: BTreeMap<Kind, KindSchema>,
}

impl Schema {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn kind(mut self, kind: impl Into<Kind>, schema: KindSchema) -> Self {
        self.kinds.insert(kind.into(), schema);
        self
    }

    #[must_use]
    pub fn get(&self, kind: &Kind) -> Option<&KindSchema> {
        self.kinds.get(kind)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_kind_schema_answers_for_its_fields_and_relations() {
        let task = KindSchema::new()
            .field("title", FieldType::Scalar)
            .field("notes", FieldType::List)
            .link("depends_on", ["task"])
            .link("mentions", Vec::<Kind>::new());
        assert_eq!(task.field_type("title"), Some(FieldType::Scalar));
        assert_eq!(task.field_type("notes"), Some(FieldType::List));
        assert_eq!(task.field_type("missing"), None);
        assert_eq!(
            task.link_targets("depends_on"),
            Some(&BTreeSet::from([Kind::from("task")]))
        );
        assert_eq!(task.link_targets("mentions"), Some(&BTreeSet::new()));
        assert_eq!(task.link_targets("blocks"), None);
    }

    #[test]
    fn a_schema_finds_only_registered_kinds() {
        let schema = Schema::new().kind("task", KindSchema::new());
        assert!(schema.get(&Kind::from("task")).is_some());
        assert!(schema.get(&Kind::from("review")).is_none());
    }
}
