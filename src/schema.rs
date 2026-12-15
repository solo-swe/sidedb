//! Kinds and their schemas (design §2.3): what an application registers, and what a write is checked against.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::Arc;

use crate::Hook;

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

/// A kind's fields and link relations, and which fields the index answers queries and searches on.
#[derive(Debug, Clone, Default)]
pub struct KindSchema {
    fields: BTreeMap<String, FieldType>,
    links: BTreeMap<String, BTreeSet<Kind>>,
    indexed: BTreeSet<String>,
    searched: BTreeSet<String>,
    derived: BTreeSet<String>,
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

    /// Makes [`Store::query`](crate::Store::query) able to filter on the field: a scalar or a counter. A scalar's
    /// list or map value isn't indexed.
    #[must_use]
    pub fn index(mut self, field: impl Into<String>) -> Self {
        self.indexed.insert(field.into());
        self
    }

    /// Makes [`Store::search`](crate::Store::search) find words in the field: a text, or a scalar's string.
    #[must_use]
    pub fn search(mut self, field: impl Into<String>) -> Self {
        self.searched.insert(field.into());
        self
    }

    /// A field the schema's [`Hook`] derives: kept in the index, where [`Store::query`](crate::Store::query) filters
    /// on it like an indexed field, and read with [`Store::derived`](crate::Store::derived). A change can't write it,
    /// and a name the kind also has as a field is the field's.
    #[must_use]
    pub fn derived(mut self, field: impl Into<String>) -> Self {
        self.derived.insert(field.into());
        self
    }

    #[must_use]
    pub fn is_derived(&self, field: &str) -> bool {
        self.derived.contains(field) && !self.fields.contains_key(field)
    }

    #[must_use]
    pub fn is_indexed(&self, field: &str) -> bool {
        self.indexed.contains(field)
    }

    #[must_use]
    pub fn is_searched(&self, field: &str) -> bool {
        self.searched.contains(field)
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

/// Every kind an application registers, and its hook.
#[derive(Debug, Clone, Default)]
pub struct Schema {
    kinds: BTreeMap<Kind, KindSchema>,
    hook: Option<Arc<dyn Hook>>,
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

    /// The application's [`Hook`]: what it derives from its items, and what it writes about concurrent writes.
    #[must_use]
    pub fn hook(mut self, hook: impl Hook + 'static) -> Self {
        self.hook = Some(Arc::new(hook));
        self
    }

    pub(crate) fn derive_hook(&self) -> Option<&dyn Hook> {
        self.hook.as_deref()
    }

    /// What the index's contents depend on: the indexed, searched and derived fields of every kind, and the hook's
    /// version. The index is rebuilt when a store is opened with a schema whose signature differs from the one it was
    /// built with.
    pub(crate) fn index_signature(&self) -> String {
        use std::fmt::Write as _;
        let mut signature = String::new();
        for (kind, schema) in &self.kinds {
            // Lengths first, so no name can run into the next
            let _ = write!(signature, "{}:{kind}", kind.as_str().len());
            for (mark, fields) in [
                ("i", &schema.indexed),
                ("s", &schema.searched),
                ("d", &schema.derived),
            ] {
                for field in fields {
                    let _ = write!(signature, ";{mark}{}:{field}", field.len());
                }
            }
            signature.push('\n');
        }
        if let Some(hook) = &self.hook {
            let _ = write!(
                signature,
                "hook {}:{}",
                hook.version().len(),
                hook.version()
            );
        }
        signature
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
