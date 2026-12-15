//! The values a field holds (design §2.1), and their conversion to and from Loro's.

use std::collections::BTreeMap;

use loro::LoroValue;

/// A value kept whole: the last writer wins when two replicas write it concurrently (Loro's map).
///
/// `List` and `Map` are a JSON array or object stored as one value, not merged element by element: a field both sides
/// append to is a [`FieldType::List`](crate::FieldType::List) instead.
#[derive(Debug, Clone, PartialEq)]
pub enum Scalar {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    String(String),
    List(Vec<Scalar>),
    Map(BTreeMap<String, Scalar>),
}

/// A field's value, as read from an item: its shape follows the field's [`FieldType`](crate::FieldType).
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Scalar(Scalar),
    Text(String),
    List(Vec<Scalar>),
    Counter(f64),
}

impl From<&str> for Scalar {
    fn from(value: &str) -> Self {
        Self::String(value.to_owned())
    }
}

impl From<String> for Scalar {
    fn from(value: String) -> Self {
        Self::String(value)
    }
}

impl From<bool> for Scalar {
    fn from(value: bool) -> Self {
        Self::Bool(value)
    }
}

impl From<i64> for Scalar {
    fn from(value: i64) -> Self {
        Self::Int(value)
    }
}

impl From<f64> for Scalar {
    fn from(value: f64) -> Self {
        Self::Float(value)
    }
}

impl From<Scalar> for LoroValue {
    fn from(value: Scalar) -> Self {
        match value {
            Scalar::Null => LoroValue::Null,
            Scalar::Bool(b) => LoroValue::from(b),
            Scalar::Int(i) => LoroValue::from(i),
            Scalar::Float(f) => LoroValue::from(f),
            Scalar::String(s) => LoroValue::from(s),
            Scalar::List(items) => {
                LoroValue::from(items.into_iter().map(LoroValue::from).collect::<Vec<_>>())
            }
            Scalar::Map(entries) => LoroValue::from(
                entries
                    .into_iter()
                    .map(|(k, v)| (k, LoroValue::from(v)))
                    .collect::<std::collections::HashMap<_, _>>(),
            ),
        }
    }
}

impl Scalar {
    /// `None` for what a scalar can't hold: binary data or a container, which only a document written outside
    /// sidedb has in a scalar's place.
    pub(crate) fn from_loro(value: &LoroValue) -> Option<Self> {
        Some(match value {
            LoroValue::Null => Self::Null,
            LoroValue::Bool(b) => Self::Bool(*b),
            LoroValue::I64(i) => Self::Int(*i),
            LoroValue::Double(f) => Self::Float(*f),
            LoroValue::String(s) => Self::String(s.to_string()),
            LoroValue::List(items) => {
                Self::List(items.iter().map(Self::from_loro).collect::<Option<_>>()?)
            }
            LoroValue::Map(entries) => Self::Map(
                entries
                    .iter()
                    .map(|(k, v)| Some((k.clone(), Self::from_loro(v)?)))
                    .collect::<Option<_>>()?,
            ),
            LoroValue::Binary(_) | LoroValue::Container(_) => return None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_scalar_survives_the_round_trip_through_loro() {
        let nested = Scalar::Map(BTreeMap::from([
            ("n".to_owned(), Scalar::Int(-3)),
            (
                "tags".to_owned(),
                Scalar::List(vec!["a".into(), Scalar::Null, Scalar::Float(0.5)]),
            ),
        ]));
        for scalar in [
            Scalar::Null,
            Scalar::Bool(true),
            Scalar::Int(i64::MAX),
            Scalar::Float(-1.25),
            Scalar::String(String::new()),
            Scalar::String("é ✓".into()),
            Scalar::List(vec![]),
            Scalar::Map(BTreeMap::new()),
            nested,
        ] {
            let loro = LoroValue::from(scalar.clone());
            assert_eq!(Scalar::from_loro(&loro), Some(scalar));
        }
    }

    #[test]
    fn binary_is_no_scalar() {
        assert_eq!(Scalar::from_loro(&LoroValue::from(vec![1u8, 2])), None);
        let in_a_list = LoroValue::from(vec![LoroValue::from(vec![1u8])]);
        assert_eq!(Scalar::from_loro(&in_a_list), None);
    }
}
