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

    /// The scalar as bytes, as the store's change log keeps a concurrent write's values: a tag, then the value's
    /// bytes (little-endian numbers; a string, a list and a map prefixed with their length).
    pub(crate) fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        self.encode_into(&mut out);
        out
    }

    fn encode_into(&self, out: &mut Vec<u8>) {
        let len = |out: &mut Vec<u8>, n: usize| {
            out.extend_from_slice(&u32::try_from(n).unwrap_or(u32::MAX).to_le_bytes());
        };
        match self {
            Self::Null => out.push(0),
            Self::Bool(false) => out.push(1),
            Self::Bool(true) => out.push(2),
            Self::Int(i) => {
                out.push(3);
                out.extend_from_slice(&i.to_le_bytes());
            }
            Self::Float(f) => {
                out.push(4);
                out.extend_from_slice(&f.to_bits().to_le_bytes());
            }
            Self::String(s) => {
                out.push(5);
                len(out, s.len());
                out.extend_from_slice(s.as_bytes());
            }
            Self::List(items) => {
                out.push(6);
                len(out, items.len());
                for item in items {
                    item.encode_into(out);
                }
            }
            Self::Map(entries) => {
                out.push(7);
                len(out, entries.len());
                for (key, value) in entries {
                    len(out, key.len());
                    out.extend_from_slice(key.as_bytes());
                    value.encode_into(out);
                }
            }
        }
    }

    /// The scalar [`Scalar::encode`] wrote; `None` for bytes it didn't write.
    pub(crate) fn decode(bytes: &[u8]) -> Option<Self> {
        let mut at = 0;
        let scalar = Self::decode_at(bytes, &mut at, 0)?;
        (at == bytes.len()).then_some(scalar)
    }

    fn decode_at(bytes: &[u8], at: &mut usize, depth: usize) -> Option<Self> {
        // Deeper than any value a document holds
        const MAX_DEPTH: usize = 64;
        let take = |at: &mut usize, n: usize| -> Option<&[u8]> {
            let slice = bytes.get(*at..at.checked_add(n)?)?;
            *at += n;
            Some(slice)
        };
        let eight = |at: &mut usize| -> Option<[u8; 8]> { take(at, 8)?.try_into().ok() };
        let len = |at: &mut usize| -> Option<usize> {
            Some(u32::from_le_bytes(take(at, 4)?.try_into().ok()?) as usize)
        };
        let string = |at: &mut usize| -> Option<String> {
            let n = len(at)?;
            String::from_utf8(take(at, n)?.to_vec()).ok()
        };
        if depth > MAX_DEPTH {
            return None;
        }
        Some(match take(at, 1)?[0] {
            0 => Self::Null,
            1 => Self::Bool(false),
            2 => Self::Bool(true),
            3 => Self::Int(i64::from_le_bytes(eight(at)?)),
            4 => Self::Float(f64::from_bits(u64::from_le_bytes(eight(at)?))),
            5 => Self::String(string(at)?),
            6 => {
                let n = len(at)?;
                // Each item takes a byte at least: a length past what's left is malformed
                if n > bytes.len() - *at {
                    return None;
                }
                Self::List(
                    (0..n)
                        .map(|_| Self::decode_at(bytes, at, depth + 1))
                        .collect::<Option<_>>()?,
                )
            }
            7 => {
                let n = len(at)?;
                if n > bytes.len() - *at {
                    return None;
                }
                let mut entries = BTreeMap::new();
                for _ in 0..n {
                    let key = string(at)?;
                    entries.insert(key, Self::decode_at(bytes, at, depth + 1)?);
                }
                Self::Map(entries)
            }
            _ => return None,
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
    fn every_scalar_survives_its_encoding_and_other_bytes_decode_to_none() {
        let nested = Scalar::Map(BTreeMap::from([
            ("n".to_owned(), Scalar::Int(-3)),
            (
                "tags".to_owned(),
                Scalar::List(vec!["a".into(), Scalar::Null, Scalar::Float(0.5)]),
            ),
        ]));
        for scalar in [
            Scalar::Null,
            Scalar::Bool(false),
            Scalar::Bool(true),
            Scalar::Int(i64::MIN),
            Scalar::Float(-1.25),
            Scalar::String(String::new()),
            Scalar::String("é ✓".into()),
            Scalar::List(vec![]),
            Scalar::Map(BTreeMap::new()),
            nested,
        ] {
            assert_eq!(Scalar::decode(&scalar.encode()), Some(scalar.clone()));
        }
        let mut too_deep = [6, 1, 0, 0, 0].repeat(70);
        too_deep.push(0);
        let mut at_limit = [6, 1, 0, 0, 0].repeat(64);
        at_limit.push(0);
        assert!(Scalar::decode(&at_limit).is_some());
        for wrong in [
            &[][..],
            &[8],
            &[3, 1, 2],
            &[4, 0],
            &[5, 2, 0, 0, 0, b'a'],
            &[5, 1, 0, 0, 0, 0xff],
            &[5, 0, 0],
            &[6, 2, 0, 0, 0, 0],
            &[6, 0xff, 0xff, 0xff, 0xff],
            &[7, 1, 0, 0, 0, 1, 0, 0, 0, b'k'],
            &[7, 0xff, 0xff, 0xff, 0xff],
            &[0, 0],
            &too_deep,
        ] {
            assert_eq!(Scalar::decode(wrong), None, "{wrong:?}");
        }
    }

    #[test]
    fn binary_is_no_scalar() {
        assert_eq!(Scalar::from_loro(&LoroValue::from(vec![1u8, 2])), None);
        let in_a_list = LoroValue::from(vec![LoroValue::from(vec![1u8])]);
        assert_eq!(Scalar::from_loro(&in_a_list), None);
    }
}
