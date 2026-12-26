//! The table the index keeps a kind's items in: a column per indexed or derived field, and the indexes over several.

use std::collections::BTreeMap;

use crate::{Error, FieldType, Kind, KindSchema, Result, SortKey};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FieldColumn {
    pub(crate) table: i64,
    pub(crate) column: i64,
    /// Whether the field is a list, found by its elements alone; a scalar holding one isn't.
    pub(crate) list: bool,
}

/// A key of an order or an index.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct KeyColumn {
    pub(crate) column: i64,
    pub(crate) descending: bool,
}

impl KeyColumn {
    /// As the index keeps the keys of a declared index: `2d 1a 0a`.
    pub(crate) fn written(keys: &[Self]) -> String {
        let keys: Vec<String> = keys
            .iter()
            .map(|key| format!("{}{}", key.column, if key.descending { 'd' } else { 'a' }))
            .collect();
        keys.join(" ")
    }

    pub(crate) fn read(text: &str) -> Option<Vec<Self>> {
        text.split(' ')
            .map(|key| {
                let descending = key.ends_with('d');
                let column = key.strip_suffix(['a', 'd'])?.parse().ok()?;
                Some(Self { column, descending })
            })
            .collect()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DeclaredIndex {
    pub(crate) number: i64,
    pub(crate) keys: Vec<KeyColumn>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct KindTable {
    pub(crate) number: i64,
    pub(crate) columns: BTreeMap<String, FieldColumn>,
    pub(crate) indexes: Vec<DeclaredIndex>,
}

impl KindTable {
    pub(crate) fn of(number: i64, schema: &KindSchema) -> Self {
        let columns: BTreeMap<String, FieldColumn> = (0..)
            .zip(schema.columns())
            .map(|(column, field)| {
                let place = FieldColumn {
                    table: number,
                    column,
                    list: schema.field_type(field) == Some(FieldType::List),
                };
                (field.to_owned(), place)
            })
            .collect();
        let sortable = |key: &SortKey| {
            let place = columns.get(&key.field).filter(|place| !place.list)?;
            Some(KeyColumn {
                column: place.column,
                descending: key.descending,
            })
        };
        // A key there's no order by is refused where a schema is set: an index with one, forged, is left out
        let indexes = (0..)
            .zip(&schema.indexes)
            .filter_map(|(number, keys)| {
                let keys = keys.iter().map(sortable).collect::<Option<_>>()?;
                Some(DeclaredIndex { number, keys })
            })
            .collect();
        Self {
            number,
            columns,
            indexes,
        }
    }

    /// The column of each key.
    ///
    /// # Errors
    /// [`Error::InvalidArgument`] for a field there's no order by.
    pub(crate) fn keys(&self, kind: &Kind, keys: &[SortKey]) -> Result<Vec<KeyColumn>> {
        keys.iter()
            .map(|key| match self.columns.get(&key.field) {
                Some(place) if !place.list => Ok(KeyColumn {
                    column: place.column,
                    descending: key.descending,
                }),
                Some(_) => Err(refused_order(&format!("by {}, a list", key.field))),
                None => Err(not_a_column(kind, &key.field)),
            })
            .collect()
    }
}

pub(crate) fn refused_order(what: &str) -> Error {
    Error::InvalidArgument(format!("a list can't be ordered {what}"))
}

pub(crate) fn not_a_column(kind: &Kind, field: &str) -> Error {
    refused_order(&format!(
        "by {field}, which isn't an indexed or derived field of {kind}"
    ))
}

#[cfg(test)]
mod tests;
