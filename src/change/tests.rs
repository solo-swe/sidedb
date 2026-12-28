use super::*;
use crate::Error;

#[test]
fn a_change_in_json_creates_or_updates_with_each_operation_in_order() {
    let (target, link) = (ItemId::generate(), LinkId::generate());
    let json = format!(
        r#"{{"create": "task", "message": "plan it", "ops": [
            {{"op": "set", "field": "title", "value": "Sign-in page"}},
            {{"op": "unset", "field": "status"}},
            {{"op": "set_text", "field": "notes", "text": "draft"}},
            {{"op": "insert_text", "field": "notes", "at": 5, "text": "!"}},
            {{"op": "delete_text", "field": "notes", "at": 0, "len": 1}},
            {{"op": "push", "field": "tags", "value": 3}},
            {{"op": "increment", "field": "votes", "by": -1.5}},
            {{"op": "link", "rel": "depends_on", "target": "{target}", "attrs": {{"weight": 2}}}},
            {{"op": "unlink", "link": "{link}"}},
            {{"op": "delete"}},
            {{"op": "restore"}}]}}"#
    );
    let change = Change::from_json(&json).unwrap();
    assert!(matches!(&change.target, ChangeTarget::Create(kind) if kind.as_str() == "task"));
    assert_eq!(change.message.as_deref(), Some("plan it"));
    let ops = &change.ops;
    assert_eq!(ops.len(), 11);
    assert!(
        matches!(&ops[0], FieldOp::Set(f, Scalar::String(v)) if f == "title" && v == "Sign-in page")
    );
    assert!(matches!(&ops[1], FieldOp::Unset(f) if f == "status"));
    assert!(matches!(&ops[2], FieldOp::SetText(f, t) if f == "notes" && t == "draft"));
    assert!(matches!(&ops[3], FieldOp::InsertText(f, 5, t) if f == "notes" && t == "!"));
    assert!(matches!(&ops[4], FieldOp::DeleteText(f, 0, 1) if f == "notes"));
    assert!(matches!(&ops[5], FieldOp::Push(f, Scalar::Int(3)) if f == "tags"));
    assert!(
        matches!(&ops[6], FieldOp::Increment(f, by) if f == "votes" && (*by + 1.5).abs() < f64::EPSILON)
    );
    assert!(matches!(
        &ops[7],
        FieldOp::Link { rel, target: t, attrs, .. }
            if rel == "depends_on" && *t == target && attrs.get("weight") == Some(&Scalar::Int(2))
    ));
    assert!(matches!(&ops[8], FieldOp::Unlink(l) if *l == link));
    assert!(matches!(&ops[9], FieldOp::Delete));
    assert!(matches!(&ops[10], FieldOp::Restore));

    // An update, with no operation and no message
    let json = format!(r#"{{"update": "{target}", "read_at": "3:4+7:12"}}"#);
    let update = Change::from_json(&json).unwrap();
    assert!(matches!(
        update.target,
        ChangeTarget::Update { id, read_at: Some(version) }
            if id == target && version.to_string() == "3:4+7:12"
    ));
    assert!(update.ops.is_empty() && update.message.is_none());
}

#[test]
fn json_that_isnt_a_change_is_refused_with_why() {
    let id = ItemId::generate();
    let cases = [
        ("not json", "expected"),
        ("{}", "either creates"),
        (
            &*format!(r#"{{"create": "task", "update": "{id}"}}"#),
            "either creates",
        ),
        (
            r#"{"update": "nobody", "read_at": "1:2"}"#,
            "nobody is not an item's ID",
        ),
        (
            &*format!(r#"{{"update": "{id}"}}"#),
            "an update names the version",
        ),
        (
            &*format!(r#"{{"update": "{id}", "read_at": "latest"}}"#),
            "latest is not an item's version",
        ),
        (
            r#"{"create": "task", "read_at": "1:2"}"#,
            "a new item was read at no version",
        ),
        (r#"{"create": "task", "color": "red"}"#, "unknown field"),
        (
            r#"{"create": "task", "ops": [{"op": "paint", "field": "title"}]}"#,
            "unknown variant",
        ),
        (
            r#"{"create": "task", "ops": [{"op": "set", "field": "title"}]}"#,
            "missing field",
        ),
        (
            r#"{"create": "task", "ops": [{"op": "link", "rel": "r", "target": "x"}]}"#,
            "x is not an item's ID",
        ),
        (
            r#"{"create": "task", "ops": [{"op": "unlink", "link": "y"}]}"#,
            "y is not a link's ID",
        ),
    ];
    for (json, why) in cases {
        match Change::from_json(json) {
            Err(Error::MalformedChange { line: None, reason }) => {
                assert!(reason.contains(why), "{json}: {reason}");
            }
            other => panic!("{json}: {other:?}"),
        }
    }
    // Named by its line in an import
    let error = Change::from_json_at("{}", Some(3)).unwrap_err();
    assert!(matches!(
        error,
        Error::MalformedChange { line: Some(3), .. }
    ));
    assert!(
        error.to_string().starts_with("not a change at line 3: "),
        "{error}"
    );
    assert!(
        !Change::from_json("{}")
            .unwrap_err()
            .to_string()
            .contains("line")
    );
}
