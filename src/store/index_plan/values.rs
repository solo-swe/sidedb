//! What the index holds of an item's fields: a value in the field's column, a list's elements, and a text to search.

use std::borrow::Cow;

use crate::page::IndexValue;
use crate::{DerivedData, Item, KindSchema, Scalar, Value};

/// What is written of one field.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FieldEntry {
    pub(crate) column: IndexValue,
    pub(crate) elements: Vec<IndexValue>,
}

impl FieldEntry {
    /// Nothing for a derived field, until it's derived again.
    pub(crate) fn of(item: &Item, schema: &KindSchema, field: &str) -> Self {
        let value = item.field(field).filter(|_| !schema.is_derived(field));
        Self {
            column: value.map_or(IndexValue::Nothing, column_value),
            elements: value.map_or_else(Vec::new, elements),
        }
    }
}

/// A list or a map is told from nothing, so that only a field with nothing in it is found as empty: missing, null, or
/// an empty list.
fn column_value(value: &Value) -> IndexValue {
    match value {
        Value::Scalar(Scalar::List(entries)) | Value::List(entries) if entries.is_empty() => {
            IndexValue::Nothing
        }
        Value::Scalar(scalar) => IndexValue::of_scalar(scalar).unwrap_or(IndexValue::Compound),
        Value::Counter(n) => IndexValue::Real(n.to_bits()),
        Value::Text(_) | Value::List(_) => IndexValue::Compound,
    }
}

/// The elements a list is found by: its strings, numbers and booleans.
fn elements(value: &Value) -> Vec<IndexValue> {
    let entries = match value {
        Value::List(entries) | Value::Scalar(Scalar::List(entries)) => entries.as_slice(),
        _ => &[],
    };
    entries
        .iter()
        .filter_map(IndexValue::of_scalar)
        .filter(|value| match value {
            IndexValue::Nothing => false,
            // SQLite has no NaN: it would store null
            IndexValue::Real(bits) => !f64::from_bits(*bits).is_nan(),
            _ => true,
        })
        .collect()
}

/// What a derived field's column holds once derived: `None` for a field the item doesn't derive itself, an aggregate
/// among them.
pub(crate) fn derived_value(
    schema: &KindSchema,
    derived: &DerivedData,
    field: &str,
) -> Option<IndexValue> {
    let own = schema.is_derived(field) && !schema.aggregates.contains_key(field);
    own.then(|| {
        let value = derived.fields.get(field);
        value
            .and_then(IndexValue::of_scalar)
            .unwrap_or(IndexValue::Nothing)
    })
}

/// Each searched field with the text a search finds it by, those without one left out.
pub(crate) fn searched_texts<'a>(
    item: &'a Item,
    schema: &'a KindSchema,
) -> impl Iterator<Item = (&'a str, Cow<'a, str>)> {
    item.fields().filter_map(|(field, value)| {
        let entry_key = schema.searched.get(field)?;
        let text = searched_text(value, entry_key.as_deref())?;
        (!text.is_empty()).then_some((field, text))
    })
}

/// Between two entries of a searched list: a private-use character, which FTS5 takes for a word of its own, so a phrase
/// can't begin in one entry and end in the next.
const ENTRY_BREAK: &str = " \u{E000} ";

/// For a list, its strings and its maps' strings under `key`, as one, so that words from several entries match together
/// as those of a text do.
fn searched_text<'a>(value: &'a Value, key: Option<&str>) -> Option<Cow<'a, str>> {
    let entries = match value {
        Value::Text(text) | Value::Scalar(Scalar::String(text)) => return Some(text.into()),
        Value::List(entries) | Value::Scalar(Scalar::List(entries)) => entries,
        _ => return None,
    };
    let texts: Vec<&str> = entries
        .iter()
        .filter_map(|entry| match entry {
            Scalar::Map(values) => values.get(key?),
            entry => Some(entry),
        })
        .filter_map(|text| match text {
            Scalar::String(text) if !text.is_empty() => Some(text.as_str()),
            _ => None,
        })
        .collect();
    Some(texts.join(ENTRY_BREAK).into())
}

#[cfg(test)]
mod tests;
