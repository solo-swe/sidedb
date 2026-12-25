use super::DeriveScope;
use crate::schema::Schema;
use crate::{EventRule, FieldType, KindSchema};

#[test]
fn what_deriving_a_kind_reads_follows_its_expressions() {
    let by_neighbors = "size(neighbors)";
    let by_item = "size(item.fields)";
    let cases = [
        // (the kind's rules, what deriving it reads)
        (KindSchema::new(), DeriveScope::Nothing),
        // A rule that settles concurrent writes derives nothing
        (
            KindSchema::new()
                .field("s", FieldType::Scalar)
                .resolve("s", "values[0]"),
            DeriveScope::Nothing,
        ),
        (KindSchema::new().derived("n", by_item), DeriveScope::Item),
        (
            KindSchema::new().event("e", EventRule::new("true", "1")),
            DeriveScope::Item,
        ),
        (
            KindSchema::new().derived("n", by_neighbors),
            DeriveScope::Neighbors,
        ),
        (
            KindSchema::new()
                .derived("n", by_item)
                .event("e", EventRule::new("size(neighbors) > 0", "1")),
            DeriveScope::Neighbors,
        ),
        // An expression that doesn't compile derives nothing
        (KindSchema::new().derived("n", "("), DeriveScope::Nothing),
    ];
    for (i, (kind, scope)) in cases.into_iter().enumerate() {
        let schema = Schema::new().kind("sprint", kind);
        assert_eq!(
            DeriveScope::of(&schema, &"sprint".into()),
            scope,
            "case {i}"
        );
    }
}
