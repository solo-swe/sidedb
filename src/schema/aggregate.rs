//! Aggregates (ADR-008): a count or a sum on a kind, over the items of one kind that link to its items by one relation.
//! Each linking item's part is read from it alone and kept in the index; the total is summed from the parts.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::KindSchema;
use crate::Kind;
use crate::expression::Expression;

/// A count or a sum over the items of one kind that link to an item by one relation (ADR-008), declared on the linked
/// kind with [`KindSchema::aggregate`]. Its expressions read the linking item alone (`item`, never `neighbors`), so a
/// write changes only the parts of the item written. Read and queried like a derived field.
///
/// ```
/// use sidedb::{Aggregate, KindSchema};
///
/// let sprint = KindSchema::new()
///     .aggregate("done", Aggregate::count("task", "in").when("item.fields.status == 'done'"))
///     .aggregate("points", Aggregate::sum("task", "in", "item.fields.points"));
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Aggregate(pub(crate) AggregateRule);

/// An aggregate as a schema's JSON holds it: `{"count": {...}}` or `{"sum": {...}}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum AggregateRule {
    Count(CountRule),
    Sum(SumRule),
}

/// A count: each linking item for which `when` holds (or every one, without it) counts 1.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CountRule {
    /// The linking items' kind, by its name at the version.
    pub(crate) kind: String,
    /// The relation of the linking item's links to the item that holds the aggregate.
    pub(crate) rel: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) when: Option<String>,
}

/// A sum: each linking item for which `when` holds adds `value`, when that is a number.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SumRule {
    pub(crate) kind: String,
    pub(crate) rel: String,
    pub(crate) value: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) when: Option<String>,
}

/// How an aggregate combines its parts into the total, each an SQL aggregate over them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Combination {
    Count,
    Sum,
}

impl Aggregate {
    /// The number of items of `kind` linking to the item by `rel`; [`Aggregate::when`] counts only some.
    #[must_use]
    pub fn count(kind: impl Into<String>, rel: impl Into<String>) -> Self {
        Self(AggregateRule::Count(CountRule {
            kind: kind.into(),
            rel: rel.into(),
            when: None,
        }))
    }

    /// The sum of `value`, a CEL expression over each item of `kind` linking to the item by `rel`: a part that isn't a
    /// number adds nothing. An integer when every part is one, a double otherwise.
    #[must_use]
    pub fn sum(kind: impl Into<String>, rel: impl Into<String>, value: impl Into<String>) -> Self {
        Self(AggregateRule::Sum(SumRule {
            kind: kind.into(),
            rel: rel.into(),
            value: value.into(),
            when: None,
        }))
    }

    /// Only the linking items for which `when`, a CEL expression over the linking item, is true count or add.
    #[must_use]
    pub fn when(mut self, when: impl Into<String>) -> Self {
        match &mut self.0 {
            AggregateRule::Count(rule) => rule.when = Some(when.into()),
            AggregateRule::Sum(rule) => rule.when = Some(when.into()),
        }
        self
    }

    /// The linking items' kind.
    pub(crate) fn kind(&self) -> &str {
        match &self.0 {
            AggregateRule::Count(rule) => &rule.kind,
            AggregateRule::Sum(rule) => &rule.kind,
        }
    }

    pub(crate) fn rel(&self) -> &str {
        match &self.0 {
            AggregateRule::Count(rule) => &rule.rel,
            AggregateRule::Sum(rule) => &rule.rel,
        }
    }

    pub(crate) fn when_source(&self) -> Option<&str> {
        match &self.0 {
            AggregateRule::Count(rule) => rule.when.as_deref(),
            AggregateRule::Sum(rule) => rule.when.as_deref(),
        }
    }

    pub(crate) fn value_source(&self) -> Option<&str> {
        match &self.0 {
            AggregateRule::Count(_) => None,
            AggregateRule::Sum(rule) => Some(&rule.value),
        }
    }

    pub(crate) fn combination(&self) -> Combination {
        match &self.0 {
            AggregateRule::Count(_) => Combination::Count,
            AggregateRule::Sum(_) => Combination::Sum,
        }
    }

    /// Renames the linking kind it names, when it's `from`: a kind's rename follows into the aggregates over it.
    pub(crate) fn rename_kind(&mut self, from: &str, to: &str) {
        let kind = match &mut self.0 {
            AggregateRule::Count(rule) => &mut rule.kind,
            AggregateRule::Sum(rule) => &mut rule.kind,
        };
        if kind == from {
            to.clone_into(kind);
        }
    }

    /// Why one of its expressions is refused, by its part: each reads the linking item alone (ADR-008).
    pub(crate) fn check(&self) -> Result<(), String> {
        for (part, source) in [("when", self.when_source()), ("value", self.value_source())] {
            if let Some(source) = source {
                Expression::check_part(source).map_err(|reason| format!("{part}: {reason}"))?;
            }
        }
        Ok(())
    }
}

/// An `add_aggregate`'s aggregate, from its `count` or its `sum`: one of the two.
pub(crate) fn from_parts(
    count: Option<&CountRule>,
    sum: Option<&SumRule>,
) -> Result<Aggregate, String> {
    match (count, sum) {
        (Some(count), None) => Ok(Aggregate(AggregateRule::Count(count.clone()))),
        (None, Some(sum)) => Ok(Aggregate(AggregateRule::Sum(sum.clone()))),
        _ => Err("an aggregate is a count or a sum, one of the two".into()),
    }
}

/// Why an aggregate of `kinds` is refused, by its kind's name and its own, as a schema update checks them: its name is
/// a field's or a derived field's of its kind, its linking kind or relation isn't there, or the relation can't link
/// to its kind.
pub(crate) fn check_all(
    kinds: &BTreeMap<Kind, KindSchema>,
) -> Result<(), (String, String, String)> {
    for (target, schema) in kinds {
        for (name, aggregate) in &schema.aggregates {
            check_one(kinds, target, schema, name, aggregate)
                .map_err(|reason| (target.as_str().to_owned(), name.clone(), reason))?;
        }
    }
    Ok(())
}

fn check_one(
    kinds: &BTreeMap<Kind, KindSchema>,
    target: &Kind,
    schema: &KindSchema,
    name: &str,
    aggregate: &Aggregate,
) -> Result<(), String> {
    if schema.fields.contains_key(name) || schema.expressions.contains_key(name) {
        return Err(format!("{target} has a field or a derived field {name}"));
    }
    let kind = aggregate.kind();
    let linking = kinds
        .get(&Kind::from(kind))
        .ok_or_else(|| format!("there is no kind {kind}"))?;
    let rel = aggregate.rel();
    let targets = linking
        .links
        .get(rel)
        .ok_or_else(|| format!("kind {kind} has no link relation {rel}"))?;
    if !targets.is_empty() && !targets.contains(target) {
        return Err(format!(
            "a link of {kind}'s {rel} can't point to a {target}"
        ));
    }
    Ok(())
}
