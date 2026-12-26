use super::*;

fn column(column: i64, list: bool) -> FieldColumn {
    FieldColumn {
        table: 3,
        column,
        list,
    }
}

fn key(column: i64, descending: bool) -> KeyColumn {
    KeyColumn { column, descending }
}

fn task_schema() -> KindSchema {
    KindSchema::new()
        .field("body", FieldType::Text)
        .field("labels", FieldType::List)
        .field("rank", FieldType::Scalar)
        .field("status", FieldType::Scalar)
        .field("title", FieldType::Scalar)
        .index("status")
        .index("labels")
        .index("body")
        .derived("ready", "true")
}

fn task_table() -> KindTable {
    let schema = task_schema().index_by([SortKey::descending("ready"), "rank".into()]);
    KindTable::of(3, &schema)
}

#[test]
fn a_table_has_a_column_for_each_indexed_and_derived_field_by_name() {
    let table = task_table();
    let columns: Vec<(&str, FieldColumn)> = table
        .columns
        .iter()
        .map(|(field, place)| (field.as_str(), *place))
        .collect();
    assert_eq!(
        columns,
        [
            ("labels", column(0, true)),
            ("rank", column(1, false)),
            ("ready", column(2, false)),
            ("status", column(3, false)),
        ],
        "a text has none, nor a field that isn't indexed"
    );
    assert_eq!(
        table.indexes,
        [DeclaredIndex {
            number: 0,
            keys: vec![key(2, true), key(1, false)],
        }]
    );
    let nothing_indexed = KindTable::of(0, &KindSchema::new().field("title", FieldType::Scalar));
    assert!(nothing_indexed.columns.is_empty() && nothing_indexed.indexes.is_empty());
}

#[test]
fn an_index_with_a_key_there_is_no_order_by_is_left_out_and_the_others_keep_their_numbers() {
    let schema = task_schema()
        .index_by(["absent"])
        .index_by(["labels"])
        .index_by(["rank"]);
    assert_eq!(
        KindTable::of(3, &schema).indexes,
        [DeclaredIndex {
            number: 2,
            keys: vec![key(1, false)],
        }]
    );
}

#[test]
fn the_keys_of_an_order_are_the_columns_of_its_fields() {
    let table = task_table();
    let task = Kind::new("task");
    let keys = |keys: &[SortKey]| table.keys(&task, keys);
    assert_eq!(keys(&[]).unwrap(), []);
    assert_eq!(
        keys(&[SortKey::descending("status"), "ready".into()]).unwrap(),
        [key(3, true), key(2, false)]
    );
    for (field, why) in [
        ("labels", "a list can't be ordered by labels, a list"),
        (
            "title",
            "a list can't be ordered by title, which isn't an indexed or derived field of task",
        ),
    ] {
        let refused = keys(&["rank".into(), field.into()]).unwrap_err();
        assert!(
            matches!(&refused, Error::InvalidArgument(said) if said == why),
            "{refused}"
        );
    }
}

#[test]
fn an_indexs_keys_are_written_and_read_back() {
    for (keys, text) in [
        (vec![key(0, false)], "0a"),
        (
            vec![key(12, true), key(1, false), key(0, true)],
            "12d 1a 0d",
        ),
    ] {
        assert_eq!(KeyColumn::written(&keys), text);
        assert_eq!(KeyColumn::read(text), Some(keys));
    }
    for text in ["", "a", "1", "1x", "xa", "1a ", "1a  2a"] {
        assert_eq!(KeyColumn::read(text), None, "{text:?}");
    }
}
