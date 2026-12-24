//! A lens (ADR-004): the declarative change from one schema version to the next, applied to the parent's kinds to
//! give the version's. Every operation runs both ways, so replicas on either version read each other's writes; data is
//! never rewritten.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use super::aggregate::{self, AggregateRule, CountRule, SumRule};
use super::{Aggregate, Conversion, EventRule, FieldSpec, KindSchema, VersionKinds};
use crate::expression::Expression;
use crate::{FieldType, Kind, Scalar, SortKey, Value};

/// The change from one schema version to the next: operations applied in order. Built with its methods, or read from
/// JSON as part of a [`SchemaChange`](crate::SchemaChange). [The schema guide] says what each operation does, when it
/// is refused, and what each reader sees.
///
/// [The schema guide]: https://github.com/solo-swe/sidedb/blob/main/docs/SideDBSchemaGuide.md
///
/// ```
/// use sidedb::{FieldType, Lens, SchemaChange};
///
/// let change = SchemaChange::new(
///     Lens::new().rename_field("task", "title", "name").add_field("task", "due", FieldType::Scalar, None),
/// );
/// ```
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Lens(pub(crate) Vec<LensOp>);

/// How a converted field's value becomes the other type's, one way.
#[derive(Debug, Clone, PartialEq)]
pub enum Mapping {
    /// A scalar becomes a list holding it.
    Wrap,
    /// A list becomes its first entry; an empty list, no value.
    Head,
    /// A scalar becomes the value it's paired with; one the table doesn't list stays as it is.
    Table(Vec<(Scalar, Scalar)>),
}

/// One operation of a lens, as the database keeps it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum LensOp {
    AddKind {
        kind: String,
    },
    DropKind {
        kind: String,
    },
    RenameKind {
        from: String,
        to: String,
    },
    AddField {
        kind: String,
        field: String,
        #[serde(rename = "type")]
        ty: FieldType,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        default: Option<JsonScalar>,
    },
    DropField {
        kind: String,
        field: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        backwards_default: Option<JsonScalar>,
    },
    RenameField {
        kind: String,
        from: String,
        to: String,
    },
    ConvertField {
        kind: String,
        field: String,
        #[serde(rename = "type")]
        ty: FieldType,
        forward: Mapping,
        backward: Mapping,
    },
    AddLink {
        kind: String,
        rel: String,
        #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
        targets: BTreeSet<String>,
    },
    DropLink {
        kind: String,
        rel: String,
    },
    Index {
        kind: String,
        field: String,
    },
    Unindex {
        kind: String,
        field: String,
    },
    /// An index over several fields (ADR-011).
    IndexBy {
        kind: String,
        keys: Vec<SortKey>,
    },
    UnindexBy {
        kind: String,
        keys: Vec<SortKey>,
    },
    Search {
        kind: String,
        field: String,
    },
    SearchEntries {
        kind: String,
        field: String,
        /// Of an entry's text.
        key: String,
    },
    Unsearch {
        kind: String,
        field: String,
    },
    Derive {
        kind: String,
        field: String,
        /// CEL (ADR-005).
        expression: String,
    },
    Underive {
        kind: String,
        field: String,
    },
    Resolve {
        kind: String,
        field: String,
        /// CEL (ADR-006): reads `item` and `values`, gives the value to keep or `null`.
        expression: String,
    },
    Unresolve {
        kind: String,
        field: String,
    },
    AddEvent {
        kind: String,
        event: String,
        when: String,
        time: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        subject: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        group: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        actor: Option<String>,
    },
    DropEvent {
        kind: String,
        event: String,
    },
    /// An aggregate (ADR-008): a `count` or a `sum`, one of the two, as a kind's `aggregates` hold it.
    AddAggregate {
        kind: String,
        aggregate: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        count: Option<CountRule>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sum: Option<SumRule>,
    },
    DropAggregate {
        kind: String,
        aggregate: String,
    },
}

impl Lens {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn with(mut self, op: LensOp) -> Self {
        self.0.push(op);
        self
    }

    /// A new kind, with no fields yet.
    #[must_use]
    pub fn add_kind(self, kind: &str) -> Self {
        self.with(LensOp::AddKind { kind: kind.into() })
    }

    /// The kind's items are no longer seen; their data stays.
    #[must_use]
    pub fn drop_kind(self, kind: &str) -> Self {
        self.with(LensOp::DropKind { kind: kind.into() })
    }

    /// The kind's new name; its items keep the name they were created with, and read under the new one.
    #[must_use]
    pub fn rename_kind(self, from: &str, to: &str) -> Self {
        self.with(LensOp::RenameKind {
            from: from.into(),
            to: to.into(),
        })
    }

    /// A new field; `default`, for a scalar, is what an item without it reads.
    #[must_use]
    pub fn add_field(
        self,
        kind: &str,
        field: &str,
        ty: FieldType,
        default: Option<Scalar>,
    ) -> Self {
        self.with(LensOp::AddField {
            kind: kind.into(),
            field: field.into(),
            ty,
            default: default.map(JsonScalar),
        })
    }

    /// The field is no longer seen; its data stays. `backwards_default`, for a scalar, is what a replica on an older
    /// version reads for an item written without it.
    #[must_use]
    pub fn drop_field(self, kind: &str, field: &str, backwards_default: Option<Scalar>) -> Self {
        self.with(LensOp::DropField {
            kind: kind.into(),
            field: field.into(),
            backwards_default: backwards_default.map(JsonScalar),
        })
    }

    /// The field's new name: the same data, read under it.
    #[must_use]
    pub fn rename_field(self, kind: &str, from: &str, to: &str) -> Self {
        self.with(LensOp::RenameField {
            kind: kind.into(),
            from: from.into(),
            to: to.into(),
        })
    }

    /// The field becomes of type `ty`: `forward` maps an older value to the new type, `backward` a newer one back.
    /// Scalar to list is [`Mapping::Wrap`] and [`Mapping::Head`]; list to scalar, the other way round; scalar to scalar,
    /// a [`Mapping::Table`] each way. A text or a counter field can't be converted.
    #[must_use]
    pub fn convert_field(
        self,
        kind: &str,
        field: &str,
        ty: FieldType,
        forward: Mapping,
        backward: Mapping,
    ) -> Self {
        self.with(LensOp::ConvertField {
            kind: kind.into(),
            field: field.into(),
            ty,
            forward,
            backward,
        })
    }

    /// A new link relation, and the kinds its target may be; none means any kind.
    #[must_use]
    pub fn add_link(self, kind: &str, rel: &str, targets: &[&str]) -> Self {
        self.with(LensOp::AddLink {
            kind: kind.into(),
            rel: rel.into(),
            targets: targets.iter().map(|t| (*t).to_owned()).collect(),
        })
    }

    /// The relation can't be written any more; links of it stay, and read as before.
    #[must_use]
    pub fn drop_link(self, kind: &str, rel: &str) -> Self {
        self.with(LensOp::DropLink {
            kind: kind.into(),
            rel: rel.into(),
        })
    }

    /// As [`KindSchema::index`]: the index's business, no translation.
    #[must_use]
    pub fn index(self, kind: &str, field: &str) -> Self {
        self.with(LensOp::Index {
            kind: kind.into(),
            field: field.into(),
        })
    }

    #[must_use]
    pub fn unindex(self, kind: &str, field: &str) -> Self {
        self.with(LensOp::Unindex {
            kind: kind.into(),
            field: field.into(),
        })
    }

    /// As [`KindSchema::index_by`](crate::KindSchema::index_by): the index's business, no translation.
    #[must_use]
    pub fn index_by<K: Into<SortKey>>(self, kind: &str, keys: impl IntoIterator<Item = K>) -> Self {
        self.with(LensOp::IndexBy {
            kind: kind.into(),
            keys: keys.into_iter().map(Into::into).collect(),
        })
    }

    /// The index with exactly these keys goes.
    #[must_use]
    pub fn unindex_by<K: Into<SortKey>>(
        self,
        kind: &str,
        keys: impl IntoIterator<Item = K>,
    ) -> Self {
        self.with(LensOp::UnindexBy {
            kind: kind.into(),
            keys: keys.into_iter().map(Into::into).collect(),
        })
    }

    /// As [`KindSchema::search`].
    #[must_use]
    pub fn search(self, kind: &str, field: &str) -> Self {
        self.with(LensOp::Search {
            kind: kind.into(),
            field: field.into(),
        })
    }

    /// As [`KindSchema::search_entries`]: to change how a searched field is searched, `unsearch` it first in the same
    /// lens.
    #[must_use]
    pub fn search_entries(self, kind: &str, field: &str, key: &str) -> Self {
        self.with(LensOp::SearchEntries {
            kind: kind.into(),
            field: field.into(),
            key: key.into(),
        })
    }

    /// The field is no longer searched, whichever of the two made it so.
    #[must_use]
    pub fn unsearch(self, kind: &str, field: &str) -> Self {
        self.with(LensOp::Unsearch {
            kind: kind.into(),
            field: field.into(),
        })
    }

    /// As [`KindSchema::derived`]: to change a derived field's expression, `underive` it first in the same lens.
    #[must_use]
    pub fn derive(self, kind: &str, field: &str, expression: &str) -> Self {
        self.with(LensOp::Derive {
            kind: kind.into(),
            field: field.into(),
            expression: expression.into(),
        })
    }

    /// The field is no longer derived; what the index kept of it goes.
    #[must_use]
    pub fn underive(self, kind: &str, field: &str) -> Self {
        self.with(LensOp::Underive {
            kind: kind.into(),
            field: field.into(),
        })
    }

    /// As [`KindSchema::resolve`]: to change a field's rule, `unresolve` it first in the same lens.
    #[must_use]
    pub fn resolve(self, kind: &str, field: &str, expression: &str) -> Self {
        self.with(LensOp::Resolve {
            kind: kind.into(),
            field: field.into(),
            expression: expression.into(),
        })
    }

    /// A concurrent write to the field is no longer settled by a rule: every clash on it is left unsettled.
    #[must_use]
    pub fn unresolve(self, kind: &str, field: &str) -> Self {
        self.with(LensOp::Unresolve {
            kind: kind.into(),
            field: field.into(),
        })
    }

    /// As [`KindSchema::event`]: to change an event's rule, drop it first in the same lens.
    #[must_use]
    pub fn add_event(self, kind: &str, event: &str, rule: EventRule) -> Self {
        self.with(LensOp::AddEvent {
            kind: kind.into(),
            event: event.into(),
            when: rule.when,
            time: rule.time,
            subject: rule.subject,
            group: rule.group,
            actor: rule.actor,
        })
    }

    /// sidedb no longer derives the event; the events of it it derived go from the index.
    #[must_use]
    pub fn drop_event(self, kind: &str, event: &str) -> Self {
        self.with(LensOp::DropEvent {
            kind: kind.into(),
            event: event.into(),
        })
    }

    /// As [`KindSchema::aggregate`](crate::KindSchema::aggregate): to change an aggregate, drop it first in the same
    /// lens.
    #[must_use]
    pub fn add_aggregate(self, kind: &str, name: &str, aggregate: Aggregate) -> Self {
        let (count, sum) = match aggregate.0 {
            AggregateRule::Count(count) => (Some(count), None),
            AggregateRule::Sum(sum) => (None, Some(sum)),
        };
        self.with(LensOp::AddAggregate {
            kind: kind.into(),
            aggregate: name.into(),
            count,
            sum,
        })
    }

    /// sidedb no longer keeps the aggregate; its totals and parts go from the index.
    #[must_use]
    pub fn drop_aggregate(self, kind: &str, name: &str) -> Self {
        self.with(LensOp::DropAggregate {
            kind: kind.into(),
            aggregate: name.into(),
        })
    }

    /// The first of its expressions refused (ADR-005), by its operation's position, and why: checked where a schema is
    /// set, by a schema update, never when a database's versions are read.
    pub(crate) fn check_expressions(&self) -> Result<(), (usize, String)> {
        for (at, op) in self.0.iter().enumerate() {
            match op {
                LensOp::Derive {
                    field, expression, ..
                } => Expression::check(expression)
                    .map_err(|reason| (at, format!("{field}: {reason}")))?,
                LensOp::Resolve {
                    field, expression, ..
                } => Expression::check_resolve(expression)
                    .map_err(|reason| (at, format!("{field}: {reason}")))?,
                LensOp::AddEvent {
                    event,
                    when,
                    time,
                    subject,
                    group,
                    actor,
                    ..
                } => event_rule(when, time, subject.as_ref(), group.as_ref(), actor.as_ref())
                    .check()
                    .map_err(|reason| (at, format!("{event}: {reason}")))?,
                LensOp::AddAggregate {
                    aggregate,
                    count,
                    sum,
                    ..
                } => aggregate::from_parts(count.as_ref(), sum.as_ref())
                    .and_then(|rule| rule.check())
                    .map_err(|reason| (at, format!("{aggregate}: {reason}")))?,
                _ => {}
            }
        }
        Ok(())
    }

    /// The kinds after this lens, from `parent`'s; `version` names the version it makes, for a new physical key that
    /// a name used before can't have. The first operation refused, by its position, and why.
    pub(crate) fn apply(
        &self,
        parent: &VersionKinds,
        version: &str,
    ) -> Result<VersionKinds, (usize, String)> {
        let mut kinds = parent.clone();
        for (at, op) in self.0.iter().enumerate() {
            kinds.apply(op, version).map_err(|reason| (at, reason))?;
        }
        Ok(kinds)
    }
}

impl Mapping {
    /// `value` mapped the other type's way; `None` for a value of the wrong shape, or an empty list's head.
    pub(crate) fn map(&self, value: &Value) -> Option<Value> {
        match (self, value) {
            (Self::Wrap, Value::Scalar(s)) => Some(Value::List(vec![s.clone()])),
            (Self::Head, Value::List(entries)) => entries.first().cloned().map(Value::Scalar),
            (Self::Table(pairs), Value::Scalar(s)) => Some(Value::Scalar(
                pairs
                    .iter()
                    .find(|(from, _)| from == s)
                    .map_or_else(|| s.clone(), |(_, to)| to.clone()),
            )),
            _ => None,
        }
    }
}

/// Why a field's conversion is refused, `None` when it's one a lens can make.
fn conversion_refused(
    from: FieldType,
    to: FieldType,
    forward: &Mapping,
    backward: &Mapping,
) -> Option<String> {
    if matches!(from, FieldType::Text | FieldType::Counter)
        || matches!(to, FieldType::Text | FieldType::Counter)
    {
        return Some(
            "a text or a counter field can't be converted: no lens keeps how it merges; add a field and drop this one"
                .into(),
        );
    }
    let fits = matches!(
        (from, to, forward, backward),
        (
            FieldType::Scalar,
            FieldType::List,
            Mapping::Wrap,
            Mapping::Head
        ) | (
            FieldType::List,
            FieldType::Scalar,
            Mapping::Head,
            Mapping::Wrap
        ) | (
            FieldType::Scalar,
            FieldType::Scalar,
            Mapping::Table(_),
            Mapping::Table(_)
        )
    );
    (!fits).then(|| {
        format!(
            "{from:?} to {to:?} takes a mapping each way: wrap and head between a scalar and a list, a table each way between scalars"
        )
    })
}

fn key_names(keys: &[SortKey]) -> String {
    let names: Vec<String> = keys.iter().map(ToString::to_string).collect();
    names.join(", ")
}

impl VersionKinds {
    fn kind_mut(&mut self, kind: &str) -> Result<&mut KindSchema, String> {
        self.kinds
            .get_mut(&Kind::from(kind))
            .ok_or_else(|| format!("no kind {kind}"))
    }

    /// A physical name never used before for a kind: the name itself, else the name and the version's.
    fn fresh_kind(&mut self, name: &str, version: &str) -> Result<Kind, String> {
        let key = fresh(&self.used_kinds, name, version)?;
        self.used_kinds.insert(key.clone());
        Ok(Kind::new(key))
    }

    /// A physical key never used before in the kind `physical`: the name itself, else the name and the version's.
    fn fresh_key(&mut self, physical: &Kind, name: &str, version: &str) -> Result<String, String> {
        let used = self
            .used_keys
            .entry(physical.as_str().to_owned())
            .or_default();
        let key = fresh(used, name, version)?;
        used.insert(key.clone());
        Ok(key)
    }

    fn apply(&mut self, op: &LensOp, version: &str) -> Result<(), String> {
        match op {
            LensOp::AddKind { kind } => self.add_kind(kind, version)?,
            LensOp::DropKind { kind } => {
                self.kind_mut(kind)?;
                self.kinds.remove(&Kind::from(kind.as_str()));
            }
            LensOp::RenameKind { from, to } => self.rename_kind(from, to)?,
            LensOp::AddField {
                kind,
                field,
                ty,
                default,
            } => self.add_field(kind, field, *ty, default.as_ref(), version)?,
            LensOp::DropField {
                kind,
                field,
                backwards_default,
            } => self.drop_field(kind, field, backwards_default.as_ref())?,
            LensOp::RenameField { kind, from, to } => self.rename_field(kind, from, to)?,
            LensOp::ConvertField {
                kind,
                field,
                ty,
                forward,
                backward,
            } => self.convert_field(kind, field, *ty, (forward, backward), version)?,
            LensOp::AddLink { kind, rel, targets } => self.add_link(kind, rel, targets)?,
            LensOp::DropLink { kind, rel } => {
                if self.kind_mut(kind)?.links.remove(rel).is_none() {
                    return Err(format!("kind {kind} has no link relation {rel}"));
                }
            }
            LensOp::Index { kind, field } => self.index(kind, field)?,
            LensOp::Unindex { kind, field } => {
                if !self.kind_mut(kind)?.indexed.remove(field) {
                    return Err(format!("{field} isn't so"));
                }
            }
            // Whether its keys are fields to order by is checked on the kinds the whole lens leads to, where it's set
            LensOp::IndexBy { kind, keys } => {
                if !self.kind_mut(kind)?.indexes.insert(keys.clone()) {
                    return Err(format!("the index by {} is there", key_names(keys)));
                }
            }
            LensOp::UnindexBy { kind, keys } => {
                if !self.kind_mut(kind)?.indexes.remove(keys) {
                    return Err(format!("kind {kind} has no index by {}", key_names(keys)));
                }
            }
            LensOp::Search { kind, field } => self.search(kind, field, None)?,
            LensOp::SearchEntries { kind, field, key } => self.search(kind, field, Some(key))?,
            LensOp::Unsearch { kind, field } => {
                if self.kind_mut(kind)?.searched.remove(field).is_none() {
                    return Err(format!("{field} isn't so"));
                }
            }
            LensOp::Derive {
                kind,
                field,
                expression,
            } => insert_new(&mut self.kind_mut(kind)?.expressions, field, expression)?,
            LensOp::Underive { kind, field } => {
                remove_held(&mut self.kind_mut(kind)?.expressions, field)?;
            }
            LensOp::Resolve {
                kind,
                field,
                expression,
            } => self.resolve(kind, field, expression)?,
            LensOp::Unresolve { kind, field } => {
                remove_held(&mut self.kind_mut(kind)?.resolve, field)?;
            }
            LensOp::AddEvent {
                kind,
                event,
                when,
                time,
                subject,
                group,
                actor,
            } => self.add_event(
                kind,
                event,
                event_rule(when, time, subject.as_ref(), group.as_ref(), actor.as_ref()),
            )?,
            LensOp::DropEvent { kind, event } => {
                if self.kind_mut(kind)?.events.remove(event).is_none() {
                    return Err(format!("kind {kind} has no event {event}"));
                }
            }
            LensOp::AddAggregate {
                kind,
                aggregate,
                count,
                sum,
            } => self.add_aggregate(kind, aggregate, count.as_ref(), sum.as_ref())?,
            LensOp::DropAggregate { kind, aggregate } => self.drop_aggregate(kind, aggregate)?,
        }
        Ok(())
    }

    /// The type of a field the kind has to have.
    fn type_of(&mut self, kind: &str, field: &str) -> Result<FieldType, String> {
        self.kind_mut(kind)?
            .field_type(field)
            .ok_or_else(|| format!("kind {kind} has no field {field}"))
    }

    fn index(&mut self, kind: &str, field: &str) -> Result<(), String> {
        self.type_of(kind, field)?;
        if !self.kind_mut(kind)?.indexed.insert(field.to_owned()) {
            return Err(format!("{field} is so already"));
        }
        Ok(())
    }

    /// A `search`, or a `search_entries` with the key of an entry's text.
    fn search(&mut self, kind: &str, field: &str, key: Option<&String>) -> Result<(), String> {
        let ty = self.type_of(kind, field)?;
        if key.is_some() && matches!(ty, FieldType::Text | FieldType::Counter) {
            return Err(format!(
                "{field} is a text or a counter field, which has no entries"
            ));
        }
        let searched = &mut self.kind_mut(kind)?.searched;
        if searched.contains_key(field) {
            return Err(format!("{field} is so already"));
        }
        searched.insert(field.to_owned(), key.cloned());
        Ok(())
    }

    fn add_kind(&mut self, kind: &str, version: &str) -> Result<(), String> {
        if self.kinds.contains_key(&Kind::from(kind)) {
            return Err(format!("kind {kind} exists"));
        }
        let physical = self.fresh_kind(kind, version)?;
        let mut schema = KindSchema::new();
        schema.key = Some(physical);
        self.kinds.insert(Kind::from(kind), schema);
        Ok(())
    }

    fn add_link(
        &mut self,
        kind: &str,
        rel: &str,
        targets: &BTreeSet<String>,
    ) -> Result<(), String> {
        let schema = self.kind_mut(kind)?;
        if schema.links.contains_key(rel) {
            return Err(format!("kind {kind} has a link relation {rel}"));
        }
        schema.links.insert(
            rel.to_owned(),
            targets.iter().map(|t| Kind::from(t.as_str())).collect(),
        );
        Ok(())
    }

    /// An `add_aggregate` (ADR-008): its `count` or its `sum`, one of the two.
    fn add_aggregate(
        &mut self,
        kind: &str,
        name: &str,
        count: Option<&CountRule>,
        sum: Option<&SumRule>,
    ) -> Result<(), String> {
        let rule = aggregate::from_parts(count, sum)?;
        let schema = self.kind_mut(kind)?;
        if schema.aggregates.contains_key(name) {
            return Err(format!("kind {kind} has an aggregate {name}"));
        }
        schema.aggregates.insert(name.to_owned(), rule);
        Ok(())
    }

    fn drop_aggregate(&mut self, kind: &str, name: &str) -> Result<(), String> {
        if self.kind_mut(kind)?.aggregates.remove(name).is_none() {
            return Err(format!("kind {kind} has no aggregate {name}"));
        }
        Ok(())
    }

    fn add_event(&mut self, kind: &str, event: &str, rule: EventRule) -> Result<(), String> {
        let schema = self.kind_mut(kind)?;
        if schema.events.contains_key(event) {
            return Err(format!("kind {kind} has an event {event}"));
        }
        schema.events.insert(event.to_owned(), rule);
        Ok(())
    }

    fn rename_field(&mut self, kind: &str, from: &str, to: &str) -> Result<(), String> {
        let schema = self.kind_mut(kind)?;
        if schema.fields.contains_key(to) {
            return Err(format!("kind {kind} has a field {to}"));
        }
        let spec = schema
            .fields
            .remove(from)
            .ok_or_else(|| format!("kind {kind} has no field {from}"))?;
        schema.fields.insert(to.to_owned(), spec);
        if schema.indexed.remove(from) {
            schema.indexed.insert(to.to_owned());
        }
        schema.indexes = std::mem::take(&mut schema.indexes)
            .into_iter()
            .map(|mut keys| {
                for key in keys.iter_mut().filter(|key| key.field == from) {
                    to.clone_into(&mut key.field);
                }
                keys
            })
            .collect();
        if let Some(key) = schema.searched.remove(from) {
            schema.searched.insert(to.to_owned(), key);
        }
        // Its rule follows it; an expression isn't rewritten (the schema guide)
        if let Some(rule) = schema.resolve.remove(from) {
            schema.resolve.insert(to.to_owned(), rule);
        }
        Ok(())
    }

    fn rename_kind(&mut self, from: &str, to: &str) -> Result<(), String> {
        let (from, to) = (Kind::from(from), Kind::from(to));
        if self.kinds.contains_key(&to) {
            return Err(format!("kind {to} exists"));
        }
        let schema = self
            .kinds
            .remove(&from)
            .ok_or_else(|| format!("no kind {from}"))?;
        self.kinds.insert(to.clone(), schema);
        // Links name their targets' kinds by name, and aggregates the kinds linking to theirs
        for schema in self.kinds.values_mut() {
            for targets in schema.links.values_mut() {
                if targets.remove(&from) {
                    targets.insert(to.clone());
                }
            }
            for aggregate in schema.aggregates.values_mut() {
                aggregate.rename_kind(from.as_str(), to.as_str());
            }
        }
        Ok(())
    }

    fn add_field(
        &mut self,
        kind: &str,
        field: &str,
        ty: FieldType,
        default: Option<&JsonScalar>,
        version: &str,
    ) -> Result<(), String> {
        if default.is_some() && ty != FieldType::Scalar {
            return Err(format!("{field}: a default is for a scalar field"));
        }
        let schema = self.kind_mut(kind)?;
        if schema.fields.contains_key(field) {
            return Err(format!("kind {kind} has a field {field}"));
        }
        let physical = schema.physical(&Kind::from(kind));
        let key = self.fresh_key(&physical, field, version)?;
        self.kind_mut(kind)?.fields.insert(
            field.to_owned(),
            FieldSpec {
                ty,
                key,
                default: default.map(|d| d.0.clone()),
                lineage: Vec::new(),
            },
        );
        Ok(())
    }

    fn drop_field(
        &mut self,
        kind: &str,
        field: &str,
        backwards_default: Option<&JsonScalar>,
    ) -> Result<(), String> {
        let schema = self.kind_mut(kind)?;
        let spec = schema
            .fields
            .remove(field)
            .ok_or_else(|| format!("kind {kind} has no field {field}"))?;
        if backwards_default.is_some() && spec.ty != FieldType::Scalar {
            return Err(format!(
                "{field}: a backwards default is for a scalar field"
            ));
        }
        schema.indexed.remove(field);
        schema
            .indexes
            .retain(|keys| keys.iter().all(|key| key.field != field));
        schema.searched.remove(field);
        schema.resolve.remove(field);
        let physical = schema.physical(&Kind::from(kind));
        if let Some(default) = backwards_default {
            self.dropped.insert((physical, spec.key), default.0.clone());
        }
        Ok(())
    }

    fn convert_field(
        &mut self,
        kind: &str,
        field: &str,
        ty: FieldType,
        (forward, backward): (&Mapping, &Mapping),
        version: &str,
    ) -> Result<(), String> {
        let schema = self.kind_mut(kind)?;
        let spec = schema
            .fields
            .get(field)
            .ok_or_else(|| format!("kind {kind} has no field {field}"))?;
        if let Some(reason) = conversion_refused(spec.ty, ty, forward, backward) {
            return Err(format!("{field}: {reason}"));
        }
        let physical = schema.physical(&Kind::from(kind));
        let key = self.fresh_key(&physical, field, version)?;
        let schema = self.kind_mut(kind)?;
        let spec = schema.fields.get_mut(field).expect("found above");
        spec.lineage.push(Conversion {
            key: std::mem::replace(&mut spec.key, key),
            ty: spec.ty,
            forward: forward.clone(),
            backward: backward.clone(),
        });
        spec.ty = ty;
        if ty != FieldType::Scalar {
            // A default and a rule are for a scalar
            spec.default = None;
            schema.resolve.remove(field);
        }
        Ok(())
    }

    fn resolve(&mut self, kind: &str, field: &str, expression: &str) -> Result<(), String> {
        let schema = self.kind_mut(kind)?;
        match schema.field_type(field) {
            None => return Err(format!("kind {kind} has no field {field}")),
            Some(FieldType::Scalar) => {}
            Some(_) => {
                return Err(format!(
                    "{field} isn't a scalar field: a rule settles a scalar"
                ));
            }
        }
        insert_new(&mut schema.resolve, field, expression)
    }
}

/// Adds a field's expression to `map`, refused when it has one.
fn insert_new(
    map: &mut BTreeMap<String, String>,
    field: &str,
    expression: &str,
) -> Result<(), String> {
    if map.contains_key(field) {
        return Err(format!("{field} is so already"));
    }
    map.insert(field.to_owned(), expression.to_owned());
    Ok(())
}

/// Takes a field's expression from `map`, refused when it has none.
fn remove_held(map: &mut BTreeMap<String, String>, field: &str) -> Result<(), String> {
    map.remove(field)
        .map(drop)
        .ok_or_else(|| format!("{field} isn't so"))
}

/// An `add_event`'s rule, from its parts.
fn event_rule(
    when: &str,
    time: &str,
    subject: Option<&String>,
    group: Option<&String>,
    actor: Option<&String>,
) -> EventRule {
    EventRule {
        when: when.to_owned(),
        time: time.to_owned(),
        subject: subject.cloned(),
        group: group.cloned(),
        actor: actor.cloned(),
    }
}

fn fresh(used: &BTreeSet<String>, name: &str, version: &str) -> Result<String, String> {
    if !used.contains(name) {
        return Ok(name.to_owned());
    }
    let key = format!("{name}~{}", version.get(..8).unwrap_or(version));
    if used.contains(&key) {
        return Err(format!("{name} has no free physical key in this version"));
    }
    Ok(key)
}

/// A [`Scalar`] in JSON: a number with a fraction or an exponent is a float, any other an integer; an object, a map.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct JsonScalar(pub(crate) Scalar);

impl Serialize for JsonScalar {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        to_json(&self.0).serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for JsonScalar {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = serde_json::Value::deserialize(deserializer)?;
        from_json(&value)
            .map(JsonScalar)
            .ok_or_else(|| serde::de::Error::custom("a number past what a scalar holds"))
    }
}

fn to_json(scalar: &Scalar) -> serde_json::Value {
    use serde_json::Value as J;
    match scalar {
        Scalar::Null => J::Null,
        Scalar::Bool(b) => J::Bool(*b),
        Scalar::Int(i) => J::from(*i),
        Scalar::Float(f) => serde_json::Number::from_f64(*f).map_or(J::Null, J::Number),
        Scalar::String(s) => J::String(s.clone()),
        Scalar::List(entries) => J::Array(entries.iter().map(to_json).collect()),
        Scalar::Map(entries) => J::Object(
            entries
                .iter()
                .map(|(k, v)| (k.clone(), to_json(v)))
                .collect(),
        ),
    }
}

fn from_json(value: &serde_json::Value) -> Option<Scalar> {
    use serde_json::Value as J;
    Some(match value {
        J::Null => Scalar::Null,
        J::Bool(b) => Scalar::Bool(*b),
        J::Number(n) => match n.as_i64() {
            Some(i) => Scalar::Int(i),
            None => Scalar::Float(n.as_f64()?),
        },
        J::String(s) => Scalar::String(s.clone()),
        J::Array(entries) => Scalar::List(entries.iter().map(from_json).collect::<Option<_>>()?),
        J::Object(entries) => Scalar::Map(
            entries
                .iter()
                .map(|(k, v)| Some((k.clone(), from_json(v)?)))
                .collect::<Option<BTreeMap<_, _>>>()?,
        ),
    })
}

/// A [`Mapping`] in JSON: `"wrap"`, `"head"`, or `{"table": [[from, to], …]}`.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
enum MappingJson {
    Wrap,
    Head,
    Table(Vec<(JsonScalar, JsonScalar)>),
}

impl Serialize for Mapping {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Wrap => MappingJson::Wrap,
            Self::Head => MappingJson::Head,
            Self::Table(pairs) => MappingJson::Table(
                pairs
                    .iter()
                    .map(|(a, b)| (JsonScalar(a.clone()), JsonScalar(b.clone())))
                    .collect(),
            ),
        }
        .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for Mapping {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Ok(match MappingJson::deserialize(deserializer)? {
            MappingJson::Wrap => Self::Wrap,
            MappingJson::Head => Self::Head,
            MappingJson::Table(pairs) => {
                Self::Table(pairs.into_iter().map(|(a, b)| (a.0, b.0)).collect())
            }
        })
    }
}
