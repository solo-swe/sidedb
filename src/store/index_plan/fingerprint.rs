//! What the index holds of an item, as values that compare: how a health check tells an index from one made again of the
//! same documents (ADR-017).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::hash::{DefaultHasher, Hash, Hasher};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum IndexPart {
    /// Its kind, deletion, document's version, authors and times.
    Record,
    Fields,
    Links,
    Search,
    DerivedFields,
    Aggregates,
    Events,
    Clashes,
}

impl fmt::Display for IndexPart {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Record => "kind, version or times",
            Self::Fields => "fields",
            Self::Links => "links",
            Self::Search => "search",
            Self::DerivedFields => "derived fields",
            Self::Aggregates => "aggregates",
            Self::Events => "events",
            Self::Clashes => "clashes",
        })
    }
}

/// A sum of the hashes of an item's rows for each part, so the order they are read in doesn't count: a row whose place
/// matters holds it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct IndexFingerprint(BTreeMap<IndexPart, u64>);

impl IndexFingerprint {
    pub(crate) fn add(&mut self, part: IndexPart, row: &impl Hash) {
        let mut hasher = DefaultHasher::new();
        row.hash(&mut hasher);
        let sum = self.0.entry(part).or_default();
        *sum = sum.wrapping_add(hasher.finish());
    }

    pub(crate) fn parts_unlike(&self, other: &Self) -> BTreeSet<IndexPart> {
        let parts = self.0.keys().chain(other.0.keys());
        parts
            .filter(|part| self.0.get(part) != other.0.get(part))
            .copied()
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fingerprint(rows: &[(IndexPart, &str)]) -> IndexFingerprint {
        let mut fingerprint = IndexFingerprint::default();
        for (part, row) in rows {
            fingerprint.add(*part, row);
        }
        fingerprint
    }

    #[test]
    fn each_part_has_a_name_of_its_own() {
        use IndexPart::{Aggregates, Clashes, DerivedFields, Events, Fields, Links, Search};
        let parts = [
            (IndexPart::Record, "kind, version or times"),
            (Fields, "fields"),
            (Links, "links"),
            (Search, "search"),
            (DerivedFields, "derived fields"),
            (Aggregates, "aggregates"),
            (Events, "events"),
            (Clashes, "clashes"),
        ];
        for (part, name) in parts {
            assert_eq!(part.to_string(), name);
        }
    }

    #[test]
    fn it_tells_the_parts_whose_rows_differ_whatever_their_order() {
        use IndexPart::{Events, Fields, Links};
        let one = fingerprint(&[(Fields, "a"), (Fields, "b"), (Links, "c")]);
        for (other, unlike) in [
            (vec![(Links, "c"), (Fields, "b"), (Fields, "a")], vec![]),
            (vec![(Fields, "a"), (Links, "c")], vec![Fields]),
            (
                vec![(Fields, "a"), (Fields, "b"), (Fields, "b"), (Links, "c")],
                vec![Fields],
            ),
            (vec![(Fields, "a"), (Fields, "b")], vec![Links]),
            (
                vec![(Fields, "a"), (Fields, "b"), (Links, "d"), (Events, "e")],
                vec![Links, Events],
            ),
        ] {
            let other = fingerprint(&other);
            let unlike: BTreeSet<IndexPart> = unlike.into_iter().collect();
            assert_eq!(one.parts_unlike(&other), unlike);
            assert_eq!(other.parts_unlike(&one), unlike);
        }
    }
}
