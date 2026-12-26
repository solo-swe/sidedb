use std::collections::BTreeMap;

use super::*;
use crate::store::document_of;
use crate::{Aggregate, Change, FieldType, ItemId};

fn text(text: &str) -> IndexValue {
    IndexValue::Text(text.to_owned())
}

fn real(n: f64) -> IndexValue {
    IndexValue::Real(n.to_bits())
}

fn map(entries: &[(&str, Scalar)]) -> Scalar {
    let entries = entries
        .iter()
        .map(|(key, v)| ((*key).to_owned(), v.clone()));
    Scalar::Map(entries.collect())
}

fn item(change: Change) -> Item {
    let id = ItemId::generate();
    Item::read(id, &document_of(id, change)).unwrap()
}

fn task(change: impl FnOnce(Change) -> Change) -> Item {
    item(change(Change::create("task")))
}

#[test]
fn a_scalars_column_holds_its_value_and_a_list_or_a_map_is_told_from_nothing() {
    for (scalar, column) in [
        (Scalar::Null, IndexValue::Nothing),
        (Scalar::Bool(false), IndexValue::Integer(0)),
        (Scalar::Bool(true), IndexValue::Integer(1)),
        (Scalar::Int(i64::MIN), IndexValue::Integer(i64::MIN)),
        (Scalar::Int(i64::MAX), IndexValue::Integer(i64::MAX)),
        (Scalar::Float(-0.5), real(-0.5)),
        (Scalar::Float(f64::INFINITY), real(f64::INFINITY)),
        (Scalar::from(""), text("")),
        (Scalar::from("todo"), text("todo")),
        (Scalar::List(vec![]), IndexValue::Nothing),
        (Scalar::List(vec![Scalar::Null]), IndexValue::Compound),
        (map(&[]), IndexValue::Compound),
    ] {
        let value = Value::Scalar(scalar);
        assert_eq!(column_value(&value), column, "{value:?}");
    }
    for (value, column) in [
        (Value::Counter(3.0), real(3.0)),
        (Value::List(vec![]), IndexValue::Nothing),
        (Value::List(vec!["ui".into()]), IndexValue::Compound),
        (Value::Text(String::new()), IndexValue::Compound),
    ] {
        assert_eq!(column_value(&value), column, "{value:?}");
    }
}

#[test]
fn a_list_is_found_by_its_strings_numbers_and_booleans() {
    let entries = vec![
        Scalar::from("ui"),
        Scalar::Null,
        Scalar::Int(2),
        Scalar::Bool(true),
        Scalar::Float(0.5),
        Scalar::Float(f64::NAN),
        Scalar::List(vec!["nested".into()]),
        map(&[("text", "inner".into())]),
        Scalar::from("ui"),
    ];
    let found_by = [
        text("ui"),
        IndexValue::Integer(2),
        IndexValue::Integer(1),
        real(0.5),
        text("ui"),
    ];
    for list in [
        Value::List(entries.clone()),
        Value::Scalar(Scalar::List(entries)),
    ] {
        assert_eq!(elements(&list), found_by);
    }
    for other in [
        Value::List(vec![]),
        Value::Text("ui".into()),
        Value::Counter(1.0),
        Value::Scalar("ui".into()),
        Value::Scalar(map(&[("ui", "ui".into())])),
    ] {
        assert_eq!(elements(&other), [], "{other:?}");
    }
}

#[test]
fn a_fields_entry_is_what_the_item_has_in_it_and_nothing_until_a_derived_one_is_derived() {
    let schema = KindSchema::new()
        .field("labels", FieldType::List)
        .index("labels")
        .derived("ready", "true");
    let labeled = task(|task| task.push("labels", "ui").set("ready", "forged"));
    assert_eq!(
        FieldEntry::of(&labeled, &schema, "labels"),
        FieldEntry {
            column: IndexValue::Compound,
            elements: vec![text("ui")],
        }
    );
    for (item, field) in [
        (&labeled, "ready"),
        (&labeled, "absent"),
        (&task(|task| task), "labels"),
    ] {
        assert_eq!(
            FieldEntry::of(item, &schema, field),
            FieldEntry {
                column: IndexValue::Nothing,
                elements: vec![],
            },
            "{field}"
        );
    }
}

#[test]
fn every_field_an_item_derives_itself_is_written_those_without_a_value_as_nothing() {
    let schema = KindSchema::new()
        .field("status", FieldType::Scalar)
        .index("status")
        .derived("ready", "true")
        .derived("late", "null")
        .derived("parts", "[1]")
        .derived("status", "'a field of the kind'")
        .aggregate("subtasks", Aggregate::count("task", "parent"));
    let derived = DerivedData {
        fields: BTreeMap::from([
            ("ready".to_owned(), Scalar::Bool(true)),
            ("parts".to_owned(), Scalar::List(vec![1.into()])),
            ("status".to_owned(), "derived".into()),
        ]),
        events: Vec::new(),
    };
    for (field, value) in [
        ("ready", Some(IndexValue::Integer(1))),
        ("late", Some(IndexValue::Nothing)),
        ("parts", Some(IndexValue::Nothing)),
        ("status", None),
        ("subtasks", None),
        ("absent", None),
    ] {
        assert_eq!(derived_value(&schema, &derived, field), value, "{field}");
    }
}

#[test]
fn a_search_finds_texts_strings_and_a_lists_strings_as_one() {
    let notes = Value::List(vec![
        map(&[("text", "looks good".into()), ("author", "ada".into())]),
        map(&[("author", "grace".into())]),
        map(&[("text", 99.into())]),
        "a plain one".into(),
        "".into(),
        Scalar::Null,
        Scalar::List(vec!["nested".into()]),
    ]);
    for (value, key, found_by) in [
        (Value::Text("words".into()), None, Some("words")),
        (Value::Text(String::new()), None, Some("")),
        (Value::Scalar("title".into()), None, Some("title")),
        (Value::Scalar(42.into()), None, None),
        (
            Value::Scalar(map(&[("text", "x".into())])),
            Some("text"),
            None,
        ),
        (Value::Counter(3.0), None, None),
        (Value::List(vec![]), None, Some("")),
        (
            Value::Scalar(Scalar::List(vec!["bug".into(), 7.into(), "urgent".into()])),
            None,
            Some("bug \u{E000} urgent"),
        ),
        (notes.clone(), None, Some("a plain one")),
        (notes, Some("text"), Some("looks good \u{E000} a plain one")),
    ] {
        assert_eq!(searched_text(&value, key).as_deref(), found_by, "{value:?}");
    }
}

#[test]
fn only_the_searched_fields_with_a_text_are_searched() {
    let schema = KindSchema::new()
        .field("title", FieldType::Scalar)
        .field("notes", FieldType::List)
        .field("labels", FieldType::List)
        .field("secret", FieldType::Scalar)
        .search("title")
        .search("labels")
        .search_entries("notes", "text");
    let item = task(|task| {
        task.set("title", "Sign-in page")
            .set("secret", "hidden")
            .push("labels", 7)
            .push("notes", map(&[("text", "ship it".into())]))
    });
    let texts: Vec<_> = searched_texts(&item, &schema).collect();
    assert_eq!(
        texts,
        [
            ("notes", Cow::from("ship it")),
            ("title", Cow::from("Sign-in page"))
        ]
    );
}
