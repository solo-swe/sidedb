use std::collections::{BTreeMap, BTreeSet};

use loro::LoroDoc;

use super::chain::MAX_VERSION_BYTES;
use super::*;
use crate::item::{FIELDS, ITEM, LIST_PREFIX};

fn task() -> KindSchema {
    KindSchema::new()
        .field("title", FieldType::Scalar)
        .field("notes", FieldType::Text)
        .field("tags", FieldType::List)
        .field("votes", FieldType::Counter)
        .index("title")
        .search("notes")
        .derived("summary", "'a task'")
        .link("blocks", ["task"])
        .link("mentions", Vec::<Kind>::new())
}

fn first() -> Schema {
    Schema::new().kind("task", task())
}

#[test]
fn an_aggregate_reads_and_writes_as_json() {
    let cases = [
        (
            Aggregate::count("task", "in"),
            r#"{"count":{"kind":"task","rel":"in"}}"#,
        ),
        (
            Aggregate::count("task", "in").when("true"),
            r#"{"count":{"kind":"task","rel":"in","when":"true"}}"#,
        ),
        (
            Aggregate::sum("task", "in", "1").when("true"),
            r#"{"sum":{"kind":"task","rel":"in","value":"1","when":"true"}}"#,
        ),
    ];
    for (aggregate, json) in cases {
        assert_eq!(serde_json::to_string(&aggregate).unwrap(), json);
        assert_eq!(serde_json::from_str::<Aggregate>(json).unwrap(), aggregate);
    }
    for refused in [
        r#"{"count":{"kind":"task","rel":"in","value":"1"}}"#,
        r#"{"sum":{"kind":"task","rel":"in"}}"#,
        r#"{"max":{"kind":"task","rel":"in"}}"#,
    ] {
        assert!(
            serde_json::from_str::<Aggregate>(refused).is_err(),
            "{refused}"
        );
    }
}

fn scalar(s: &str) -> Value {
    Value::Scalar(Scalar::from(s))
}

fn list(entries: &[&str]) -> Value {
    Value::List(entries.iter().map(|e| Scalar::from(*e)).collect())
}

/// The kinds of `schema` after `lens`, or the refusal
fn after(schema: Schema, lens: Lens) -> Result<Schema> {
    let schema = schema.lens(lens);
    schema.entries()?;
    Ok(schema)
}

fn spec<'a>(schema: &'a Schema, kind: &str, field: &str) -> &'a FieldSpec {
    schema.get(&Kind::new(kind)).unwrap().spec(field).unwrap()
}

#[test]
fn a_kind_schema_answers_for_its_fields_and_relations() {
    let schema = task();
    assert_eq!(schema.field_type("title"), Some(FieldType::Scalar));
    assert_eq!(schema.field_type("missing"), None);
    assert!(schema.is_indexed("title") && !schema.is_indexed("notes"));
    assert!(schema.is_searched("notes") && !schema.is_searched("title"));
    assert!(schema.is_derived("summary"));
    // A derived name the kind also has as a field is the field's
    assert!(!task().derived("title", "1").is_derived("title"));
    assert_eq!(
        schema.link_targets("blocks"),
        Some(&BTreeSet::from([Kind::new("task")]))
    );
    assert_eq!(schema.link_targets("mentions"), Some(&BTreeSet::new()));
    assert_eq!(schema.link_targets("missing"), None);
    let fields: Vec<_> = schema.fields().collect();
    assert_eq!(
        fields,
        [
            ("notes", FieldType::Text),
            ("tags", FieldType::List),
            ("title", FieldType::Scalar),
            ("votes", FieldType::Counter)
        ]
    );
    assert_eq!(Kind::from("task").to_string(), "task");
}

#[test]
fn a_schema_is_its_kinds_first_version_whatever_order_they_are_declared_in() {
    let one = Schema::new()
        .kind("task", task())
        .kind("note", KindSchema::new());
    let other = Schema::new()
        .kind("note", KindSchema::new())
        .kind("task", task());
    assert_eq!(one.version(), other.version());
    assert_eq!(one.entries().unwrap().len(), 1);
    assert!(one.get(&Kind::new("note")).is_some());
    assert_eq!(Schema::new().version(), None);
    assert_eq!(Schema::new().entries().unwrap().len(), 0);
    assert!(Schema::stored().is_stored() && !first().is_stored());
    // A different kind is a different version
    assert_ne!(
        first().version(),
        Schema::new().kind("task", KindSchema::new()).version()
    );
}

#[test]
fn each_lens_is_a_version_after_the_last() {
    let lens = Lens::new().add_field("task", "due", FieldType::Scalar, None);
    let next = first().lens(lens.clone());
    let entries = next.entries().unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[1].1.parent.as_ref(), Some(&entries[0].0));
    assert_eq!(next.version(), Some(&entries[1].0));
    // The same lens from the same parent is the same version
    assert_eq!(first().lens(lens.clone()).version(), next.version());
    // An empty lens is still a version
    assert_ne!(first().lens(Lens::new()).version(), first().version());
}

#[test]
fn every_lens_operation_changes_the_kinds_as_it_says() {
    let schema = after(
        first(),
        Lens::new()
            .add_kind("note")
            .add_field("note", "body", FieldType::Text, None)
            .add_field(
                "task",
                "due",
                FieldType::Scalar,
                Some(Scalar::from("never")),
            )
            .rename_field("task", "title", "name")
            .drop_field("task", "votes", None)
            .add_link("note", "about", &["task"])
            .drop_link("task", "mentions")
            .unindex("task", "name")
            .index("task", "due")
            .unsearch("task", "notes")
            .search("note", "body")
            .underive("task", "summary")
            .derive("note", "digest", "size(item.fields.body)"),
    )
    .unwrap();
    let task = schema.get(&Kind::new("task")).unwrap();
    assert_eq!(task.field_type("name"), Some(FieldType::Scalar));
    assert_eq!(task.spec("name").unwrap().key, "title");
    assert_eq!(task.field_type("title"), None);
    assert_eq!(task.field_type("votes"), None);
    assert_eq!(
        task.spec("due").unwrap().default,
        Some(Scalar::from("never"))
    );
    assert!(task.is_indexed("due") && !task.is_indexed("name"));
    assert!(!task.is_searched("notes") && !task.is_derived("summary"));
    assert_eq!(task.link_targets("mentions"), None);
    let note = schema.get(&Kind::new("note")).unwrap();
    assert_eq!(note.field_type("body"), Some(FieldType::Text));
    assert!(note.is_searched("body") && note.is_derived("digest"));
    assert_eq!(
        note.link_targets("about"),
        Some(&BTreeSet::from([Kind::new("task")]))
    );
    assert_eq!(schema.physical_kind(&Kind::new("note")), Kind::new("note"));
}

#[test]
fn a_searched_lists_entry_key_is_in_its_versions_json_and_follows_a_rename() {
    let searched = |schema: &Schema, field: &str| {
        let task = schema.get(&Kind::new("task")).unwrap();
        task.searched.get(field).cloned()
    };
    let text = || Some(Some("text".to_owned()));
    let given = Schema::new().kind("task", task().search_entries("tags", "text"));
    assert_eq!(searched(&given, "tags"), text());
    assert_eq!(searched(&given, "notes"), Some(None));
    let json = given.entries().unwrap()[0].1.json();
    assert!(
        json.contains(r#""search":["notes"],"search_entries":{"tags":"text"}"#),
        "{json}"
    );
    // One without a key is written as before there were any, so it is the same version
    let json = first().entries().unwrap()[0].1.json();
    assert!(!json.contains("search_entries"), "{json}");
    // The last call decides
    let last = task().search_entries("tags", "text").search("tags");
    assert_eq!(last.searched["tags"], None);

    let renamed = after(given, Lens::new().rename_field("task", "tags", "labels")).unwrap();
    assert_eq!(searched(&renamed, "labels"), text());
    assert_eq!(searched(&renamed, "tags"), None);
    let changed = Lens::new()
        .unsearch("task", "labels")
        .search_entries("task", "labels", "name");
    let changed = after(renamed.clone(), changed).unwrap();
    assert_eq!(searched(&changed, "labels"), Some(Some("name".to_owned())));
    let dropped = after(renamed, Lens::new().drop_field("task", "labels", None)).unwrap();
    assert_eq!(searched(&dropped, "labels"), None);
}

#[test]
fn a_renamed_kind_keeps_its_items_name_and_the_links_to_it_follow() {
    let schema = after(first(), Lens::new().rename_kind("task", "todo")).unwrap();
    assert!(schema.get(&Kind::new("task")).is_none());
    let todo = schema.get(&Kind::new("todo")).unwrap();
    assert_eq!(
        todo.link_targets("blocks"),
        Some(&BTreeSet::from([Kind::new("todo")]))
    );
    assert_eq!(schema.physical_kind(&Kind::new("todo")), Kind::new("task"));
    // A kind this version doesn't have is its own name
    assert_eq!(
        schema.physical_kind(&Kind::new("other")),
        Kind::new("other")
    );
    // A new kind of a dropped kind's name gets a name of its own
    let again = after(first(), Lens::new().drop_kind("task").add_kind("task")).unwrap();
    let physical = again.physical_kind(&Kind::new("task"));
    assert!(physical.as_str().starts_with("task~"), "{physical}");
}

#[test]
fn a_field_name_used_before_in_the_kind_gets_a_key_of_its_own() {
    let schema = after(
        first(),
        Lens::new()
            .drop_field("task", "title", None)
            .add_field("task", "title", FieldType::Text, None)
            .rename_field("task", "title", "heading")
            .add_field("task", "title", FieldType::Scalar, None),
    );
    // The second re-use of one name in one version has no key left
    assert!(
        matches!(schema, Err(Error::LensRefused { op: 3, .. })),
        "{schema:?}"
    );
    let schema = after(
        first(),
        Lens::new().drop_field("task", "title", None).add_field(
            "task",
            "title",
            FieldType::Text,
            None,
        ),
    )
    .unwrap();
    let key = spec(&schema, "task", "title").key.clone();
    let version = schema.version().unwrap().as_str();
    assert_eq!(key, format!("title~{}", &version[..8]));
    // And in the version after, the name is used: another key again
    let later = after(
        schema,
        Lens::new().drop_field("task", "title", None).add_field(
            "task",
            "title",
            FieldType::Scalar,
            None,
        ),
    )
    .unwrap();
    let later_key = &spec(&later, "task", "title").key;
    assert_ne!(later_key, &key);
    assert!(later_key.starts_with("title~"));
}

#[test]
fn a_lens_operation_that_doesnt_apply_is_refused_with_its_position() {
    let cases: Vec<(Lens, &str)> = vec![
        (Lens::new().add_kind("task"), "kind task exists"),
        (Lens::new().drop_kind("nowhere"), "no kind nowhere"),
        (Lens::new().rename_kind("nowhere", "x"), "no kind nowhere"),
        (
            Lens::new().add_kind("note").rename_kind("note", "task"),
            "kind task exists",
        ),
        (
            Lens::new().add_field("task", "title", FieldType::Scalar, None),
            "kind task has a field title",
        ),
        (
            Lens::new().add_field("task", "x", FieldType::Text, Some(Scalar::from("d"))),
            "x: a default is for a scalar field",
        ),
        (
            Lens::new().add_field("nowhere", "x", FieldType::Scalar, None),
            "no kind nowhere",
        ),
        (
            Lens::new().drop_field("task", "x", None),
            "kind task has no field x",
        ),
        (
            Lens::new().drop_field("task", "notes", Some(Scalar::from("d"))),
            "notes: a backwards default is for a scalar field",
        ),
        (
            Lens::new().rename_field("task", "x", "y"),
            "kind task has no field x",
        ),
        (
            Lens::new().rename_field("task", "title", "notes"),
            "kind task has a field notes",
        ),
        (
            Lens::new().convert_field("task", "x", FieldType::List, Mapping::Wrap, Mapping::Head),
            "kind task has no field x",
        ),
        (
            Lens::new().add_link("task", "blocks", &[]),
            "kind task has a link relation blocks",
        ),
        (
            Lens::new().drop_link("task", "x"),
            "kind task has no link relation x",
        ),
        (Lens::new().index("task", "x"), "kind task has no field x"),
        (Lens::new().index("task", "title"), "title is so already"),
        (Lens::new().unsearch("task", "title"), "title isn't so"),
        (
            Lens::new().derive("task", "summary", "1"),
            "summary is so already",
        ),
        (Lens::new().underive("task", "x"), "x isn't so"),
        (
            Lens::new().resolve("task", "x", "values[0]"),
            "kind task has no field x",
        ),
        (
            Lens::new().resolve("task", "notes", "values[0]"),
            "notes isn't a scalar field: a rule settles a scalar",
        ),
        (
            Lens::new()
                .resolve("task", "title", "values[0]")
                .resolve("task", "title", "values[1]"),
            "title is so already",
        ),
        (Lens::new().unresolve("task", "title"), "title isn't so"),
        (
            Lens::new().resolve("nowhere", "title", "values[0]"),
            "no kind nowhere",
        ),
    ];
    assert_refused(cases);
}

#[test]
fn an_index_or_search_operation_that_doesnt_apply_is_refused() {
    let no_entries = |field| format!("{field} is a text or a counter field, which has no entries");
    let (notes, votes) = (no_entries("notes"), no_entries("votes"));
    let tags_twice = Lens::new()
        .search("task", "tags")
        .search_entries("task", "tags", "text");
    assert_refused(vec![
        (Lens::new().unindex("task", "notes"), "notes isn't so"),
        (Lens::new().search("task", "x"), "kind task has no field x"),
        (Lens::new().search("task", "notes"), "notes is so already"),
        (
            Lens::new().search_entries("task", "x", "text"),
            "kind task has no field x",
        ),
        (Lens::new().search_entries("task", "notes", "text"), &notes),
        (Lens::new().search_entries("task", "votes", "text"), &votes),
        (tags_twice, "tags is so already"),
    ]);
}

fn keys(names: &[&str]) -> Vec<SortKey> {
    names
        .iter()
        .map(|name| match name.strip_suffix(":desc") {
            Some(field) => SortKey::descending(field),
            None => (*name).into(),
        })
        .collect()
}

#[test]
fn an_index_over_several_fields_is_refused_past_its_limits_or_by_what_has_no_order() {
    let nine = ["a", "b", "c", "d", "e", "f", "g", "h", "i"];
    for (names, why) in [
        (&[][..], "an index by 0 fields: it takes 1 to 8"),
        (&nine, "an index by 9 fields: it takes 1 to 8"),
        (&["title", "title:desc"], "an index by title twice"),
        (&["tags"], "an index by tags, which isn't"),
        (&["notes"], "an index by notes, which isn't"),
        (&["absent"], "an index by absent, which isn't"),
    ] {
        let refused = task().index_by(keys(names)).check_indexes().unwrap_err();
        assert!(refused.starts_with(why), "{names:?}: {refused}");
    }
    let taken = task()
        .index("votes")
        .index_by(keys(&["title:desc", "summary", "votes"]));
    assert_eq!(taken.check_indexes(), Ok(()));

    let with_fields = |count: usize, indexes: usize| {
        (0..count).fold(KindSchema::new(), |kind, n| {
            let field = format!("f{n}");
            let kind = kind.field(&field, FieldType::Scalar).index(&field);
            if n < indexes {
                kind.index_by([field])
            } else {
                kind
            }
        })
    };
    assert_eq!(
        with_fields(MAX_COLUMNS, MAX_INDEXES).check_indexes(),
        Ok(())
    );
    let indexes = with_fields(MAX_INDEXES + 1, MAX_INDEXES + 1).check_indexes();
    assert_eq!(
        indexes.unwrap_err(),
        format!(
            "{} indexes over several fields, over the limit of {MAX_INDEXES}",
            MAX_INDEXES + 1
        )
    );
    let columns = with_fields(MAX_COLUMNS + 1, 0).check_indexes();
    assert_eq!(
        columns.unwrap_err(),
        format!(
            "{} indexed and derived fields, over the limit of {MAX_COLUMNS}",
            MAX_COLUMNS + 1
        )
    );
}

#[test]
fn a_lens_adds_drops_and_renames_an_indexs_keys() {
    let by_title = || Lens::new().index_by("task", keys(&["title:desc", "summary"]));
    let indexes = |lens: Lens| {
        let schema = after(first(), lens).unwrap();
        schema.get(&Kind::new("task")).unwrap().indexes.clone()
    };
    assert_eq!(
        indexes(by_title()),
        BTreeSet::from([keys(&["title:desc", "summary"])])
    );
    assert_eq!(
        indexes(by_title().rename_field("task", "title", "name")),
        BTreeSet::from([keys(&["name:desc", "summary"])])
    );
    let dropped = by_title().unindex_by("task", keys(&["title:desc", "summary"]));
    assert_eq!(indexes(dropped), BTreeSet::new());
    assert_refused(vec![
        (
            by_title().index_by("task", keys(&["title:desc", "summary"])),
            "the index by title:desc, summary is there",
        ),
        (
            Lens::new().unindex_by("task", ["title"]),
            "kind task has no index by title",
        ),
    ]);
}

#[test]
fn the_index_signature_names_each_index_and_a_table_is_a_kinds_with_a_column() {
    let signature = |kind: KindSchema| Schema::new().kind("task", kind).index_signature();
    let indexed = signature(task().index_by(keys(&["title:desc", "summary"])));
    assert!(indexed.contains(";b2,10:title:desc,7:summary"), "{indexed}");
    assert!(!signature(task()).contains(";b"));

    let schema = first().kind("note", KindSchema::new().field("text", FieldType::Scalar));
    let tables: Vec<&str> = schema.tables().map(|(kind, _)| kind.as_str()).collect();
    assert_eq!(tables, ["task"]);
}

/// Each lens is refused at its last operation, for that reason
fn assert_refused(cases: Vec<(Lens, &str)>) {
    for (lens, reason) in cases {
        // The last operation is the one refused
        let last = lens.0.len() - 1;
        let schema = first().lens(lens);
        match schema.entries() {
            Err(Error::LensRefused {
                version,
                op,
                reason: got,
            }) => {
                assert_eq!((op, got.as_str()), (last, reason));
                assert!(version.parse::<VersionId>().is_ok());
            }
            other => panic!("{reason}: {other:?}"),
        }
        // A refused lens leaves the schema at the last version that applied
        assert_eq!(schema.version(), first().version());
    }
}

#[test]
fn a_conversion_is_refused_unless_its_mappings_fit_its_types() {
    let convert = |field: &str, ty, forward, backward| {
        after(
            first(),
            Lens::new().convert_field("task", field, ty, forward, backward),
        )
    };
    let table = || Mapping::Table(vec![]);
    for (field, ty, forward, backward, fits) in [
        ("title", FieldType::List, Mapping::Wrap, Mapping::Head, true),
        (
            "tags",
            FieldType::Scalar,
            Mapping::Head,
            Mapping::Wrap,
            true,
        ),
        ("title", FieldType::Scalar, table(), table(), true),
        (
            "title",
            FieldType::List,
            Mapping::Head,
            Mapping::Wrap,
            false,
        ),
        (
            "title",
            FieldType::Scalar,
            Mapping::Wrap,
            Mapping::Head,
            false,
        ),
        ("tags", FieldType::List, table(), table(), false),
        ("notes", FieldType::Scalar, table(), table(), false),
        ("title", FieldType::Counter, table(), table(), false),
        ("votes", FieldType::Scalar, table(), table(), false),
    ] {
        let result = convert(field, ty, forward.clone(), backward.clone());
        assert_eq!(result.is_ok(), fits, "{field} to {ty:?}: {result:?}");
    }
}

#[test]
fn a_mapping_maps_the_values_of_its_shape_only() {
    let table = Mapping::Table(vec![(Scalar::from("todo"), Scalar::from("open"))]);
    let cases = [
        (Mapping::Wrap, scalar("a"), Some(list(&["a"]))),
        (Mapping::Wrap, list(&["a"]), None),
        (Mapping::Head, list(&["a", "b"]), Some(scalar("a"))),
        (Mapping::Head, list(&[]), None),
        (Mapping::Head, scalar("a"), None),
        (table.clone(), scalar("todo"), Some(scalar("open"))),
        (table.clone(), scalar("done"), Some(scalar("done"))),
        (table, Value::Text("todo".into()), None),
    ];
    for (mapping, value, want) in cases {
        assert_eq!(mapping.map(&value), want, "{mapping:?} {value:?}");
    }
}

fn raw(pairs: &[(&str, Value)]) -> BTreeMap<String, Value> {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), v.clone()))
        .collect()
}

#[test]
fn a_converted_field_reads_its_latest_write_along_its_keys() {
    // title: a scalar, then a list, then a scalar again
    let schema = after(
        first(),
        Lens::new().convert_field(
            "task",
            "title",
            FieldType::List,
            Mapping::Wrap,
            Mapping::Head,
        ),
    )
    .and_then(|s| {
        after(
            s,
            Lens::new().convert_field(
                "task",
                "title",
                FieldType::Scalar,
                Mapping::Head,
                Mapping::Wrap,
            ),
        )
    })
    .unwrap();
    let spec = spec(&schema, "task", "title").clone();
    let keys: Vec<&str> = spec
        .lineage
        .iter()
        .map(|c| c.key.as_str())
        .chain([spec.key.as_str()])
        .collect();
    assert_eq!(keys.len(), 3);
    assert_eq!(keys[0], "title");
    let (k0, k1, k2) = (keys[0], keys[1], keys[2]);
    let cases = [
        // Nothing written
        (raw(&[]), None),
        // Only the oldest key: mapped forward twice
        (raw(&[(k0, scalar("a"))]), Some(scalar("a"))),
        // Every key in step: the newest
        (
            raw(&[
                (k0, scalar("a")),
                (k1, list(&["a", "b"])),
                (k2, scalar("a")),
            ]),
            Some(scalar("a")),
        ),
        // The oldest written after the middle one: the middle one is stale
        (
            raw(&[
                (k0, scalar("c")),
                (k1, list(&["a", "b"])),
                (k2, scalar("a")),
            ]),
            Some(scalar("c")),
        ),
        // The middle one written after the newest
        (
            raw(&[(k0, scalar("b")), (k1, list(&["b"])), (k2, scalar("a"))]),
            Some(scalar("b")),
        ),
        // A key of the wrong type reads as not written
        (
            raw(&[(k0, scalar("a")), (k1, scalar("x"))]),
            Some(scalar("a")),
        ),
    ];
    for (raw, want) in cases {
        assert_eq!(spec.read(&raw), want, "{raw:?}");
    }
    // What a write of the newest key writes under the older ones
    let older: Vec<(String, Option<Value>)> = spec
        .older_values(Some(scalar("z")))
        .into_iter()
        .map(|(step, value)| (step.key.clone(), value))
        .collect();
    assert_eq!(
        older,
        [
            (k1.to_owned(), Some(list(&["z"]))),
            (k0.to_owned(), Some(scalar("z")))
        ]
    );
    assert_eq!(
        spec.older_values(None)
            .into_iter()
            .map(|(_, v)| v)
            .collect::<Vec<_>>(),
        [None, None]
    );
    let task = schema.get(&Kind::new("task")).unwrap();
    assert!(task.is_lineage_key(k0) && task.is_lineage_key(k1) && !task.is_lineage_key(k2));
    assert_eq!(task.name_of_key(k2), Some("title"));
    assert_eq!(task.name_of_key(k0), None);
}

fn document(kind: &str, fields: &[(&str, &str)]) -> (ItemId, LoroDoc) {
    let id = ItemId::generate();
    let doc = LoroDoc::new();
    let meta = doc.get_map(ITEM);
    meta.insert("id", id.to_string()).unwrap();
    meta.insert("kind", kind).unwrap();
    for (key, value) in fields {
        doc.get_map(FIELDS).insert(key, *value).unwrap();
    }
    doc.commit();
    (id, doc)
}

#[test]
fn an_item_reads_by_its_versions_names_with_defaults_and_what_the_schema_doesnt_know() {
    let schema = after(
        first(),
        Lens::new()
            .rename_kind("task", "todo")
            .rename_field("todo", "title", "name")
            .add_field(
                "todo",
                "due",
                FieldType::Scalar,
                Some(Scalar::from("never")),
            ),
    )
    .unwrap();
    let (id, doc) = document("task", &[("title", "T"), ("extra", "kept")]);
    let item = schema.read(id, &doc).unwrap();
    assert_eq!(item.kind().as_str(), "todo");
    assert_eq!(item.field("name"), Some(&scalar("T")));
    assert_eq!(item.field("title"), None);
    assert_eq!(item.field("due"), Some(&scalar("never")));
    assert_eq!(item.field("extra"), Some(&scalar("kept")));
    // A kind the version doesn't have reads as the document holds it
    let (id, doc) = document("note", &[("title", "N")]);
    let item = schema.read(id, &doc).unwrap();
    assert_eq!(item.kind().as_str(), "note");
    assert_eq!(item.field("title"), Some(&scalar("N")));
    // A list key an older version wrote reads under the field's name
    let (id, doc) = document("task", &[]);
    doc.get_list(format!("{LIST_PREFIX}tags"))
        .push("a")
        .unwrap();
    doc.commit();
    assert_eq!(
        schema.read(id, &doc).unwrap().field("tags"),
        Some(&list(&["a"]))
    );
}

#[test]
fn a_dropped_fields_backwards_default_reads_for_an_older_version_only_where_unwritten() {
    let mut old = first();
    let mut dropped = BTreeMap::new();
    dropped.insert(
        (Kind::new("task"), "title".to_owned()),
        Scalar::from("untitled"),
    );
    old.add_dropped(dropped);
    let (id, doc) = document("task", &[]);
    assert_eq!(
        old.read(id, &doc).unwrap().field("title"),
        Some(&scalar("untitled"))
    );
    let (id, doc) = document("task", &[("title", "T")]);
    assert_eq!(
        old.read(id, &doc).unwrap().field("title"),
        Some(&scalar("T"))
    );
    // The version that dropped it names it too
    let new = after(
        first(),
        Lens::new().drop_field("task", "title", Some(Scalar::from("untitled"))),
    )
    .unwrap();
    assert_eq!(new.dropped, old.dropped);
}

#[test]
fn the_index_signature_follows_the_version() {
    let next = first().lens(Lens::new());
    assert_ne!(first().index_signature(), next.index_signature());
    assert!(first().index_signature().starts_with("version "));
    assert!(!Schema::new().index_signature().starts_with("version "));
}

#[test]
fn a_version_id_is_32_lower_case_hex_digits_and_the_hash_of_its_json() {
    let id = VersionId::of(b"{}");
    assert_eq!(id.as_str().len(), 32);
    assert_eq!(id.to_string().parse::<VersionId>(), Ok(id.clone()));
    assert_eq!(String::from(id.clone()), id.as_str());
    assert_eq!(VersionId::try_from(id.to_string()), Ok(id.clone()));
    assert_ne!(VersionId::of(b"{} "), id);
    for wrong in [
        "",
        "0123456789abcdef0123456789abcde",
        "0123456789abcdef0123456789abcdef0",
        "0123456789ABCDEF0123456789abcdef",
        "0123456789abcdeg0123456789abcdef",
    ] {
        assert_eq!(
            wrong.parse::<VersionId>(),
            Err(MalformedVersionId),
            "{wrong}"
        );
    }
    assert_eq!(
        MalformedVersionId.to_string(),
        "not a schema version: expected 32 lower-case hex digits"
    );
    let json: Result<VersionId, _> = serde_json::from_str("\"nope\"");
    assert!(json.is_err());
}

#[test]
fn a_version_reads_from_its_json_only_in_one_of_its_two_shapes() {
    let entries = first()
        .lens(Lens::new().index("task", "notes"))
        .entries()
        .unwrap()
        .to_vec();
    for (id, entry) in &entries {
        let parsed = VersionEntry::parse(&entry.json()).unwrap();
        assert_eq!(&parsed, entry);
        assert_eq!(&parsed.id(), id);
    }
    let wrong = [
        "",
        "[]",
        "{}",
        r#"{"kinds":{},"lens":[]}"#,
        r#"{"parent":"0123456789abcdef0123456789abcdef"}"#,
        r#"{"lens":[]}"#,
        r#"{"parent":"0123456789abcdef0123456789abcdef","lens":[{"op":"split_field"}]}"#,
        r#"{"kinds":{"task":{"fields":{"title":"string"}}}}"#,
        r#"{"kinds":{},"other":1}"#,
    ];
    for json in wrong {
        assert!(
            matches!(VersionEntry::parse(json), Err(Error::MalformedSchema(_))),
            "{json}"
        );
    }
    let large = format!(
        r#"{{"kinds":{{"{}":{{}}}}}}"#,
        "k".repeat(MAX_VERSION_BYTES)
    );
    assert!(matches!(
        VersionEntry::parse(&large),
        Err(Error::MalformedSchema(_))
    ));
}

#[test]
fn every_lens_operation_reads_back_from_its_json() {
    let lens = Lens::new()
        .add_kind("note")
        .drop_kind("note")
        .rename_kind("task", "todo")
        .add_field("todo", "due", FieldType::Scalar, Some(Scalar::Float(1.5)))
        .add_field("todo", "n", FieldType::Scalar, Some(Scalar::Int(-2)))
        .add_field(
            "todo",
            "m",
            FieldType::Scalar,
            Some(Scalar::List(vec![Scalar::Null, Scalar::Bool(true)])),
        )
        .drop_field("todo", "votes", None)
        .rename_field("todo", "title", "name")
        .convert_field(
            "todo",
            "name",
            FieldType::Scalar,
            Mapping::Table(vec![(Scalar::from("a"), Scalar::from("b"))]),
            Mapping::Table(vec![]),
        )
        .convert_field(
            "todo",
            "tags",
            FieldType::Scalar,
            Mapping::Head,
            Mapping::Wrap,
        )
        .add_link("todo", "rel", &["todo"])
        .drop_link("todo", "rel")
        .index("todo", "due")
        .unindex("todo", "due")
        .search("todo", "due")
        .unsearch("todo", "due")
        .search_entries("todo", "due", "text")
        .derive("todo", "x", "1")
        .underive("todo", "x")
        .resolve("todo", "name", "values[0]")
        .unresolve("todo", "name");
    let json = serde_json::to_string(&lens).unwrap();
    let read: Lens = serde_json::from_str(&json).unwrap();
    assert_eq!(read, lens);
    assert!(after(first(), lens).is_ok());
    // A map scalar too
    let map = Scalar::Map(BTreeMap::from([("k".to_owned(), Scalar::from("v"))]));
    let json = serde_json::to_string(&Lens::new().add_field(
        "t",
        "f",
        FieldType::Scalar,
        Some(map.clone()),
    ))
    .unwrap();
    assert!(json.contains(r#"{"k":"v"}"#), "{json}");
    let read: Lens = serde_json::from_str(&json).unwrap();
    assert_eq!(
        read,
        Lens::new().add_field("t", "f", FieldType::Scalar, Some(map))
    );
    // A float that isn't finite has no JSON: it is written as null
    let json = serde_json::to_string(&Lens::new().add_field(
        "t",
        "f",
        FieldType::Scalar,
        Some(Scalar::Float(f64::NAN)),
    ))
    .unwrap();
    assert!(json.contains(r#""default":null"#), "{json}");
    // A number past what a scalar holds isn't one
    let huge = r#"[{"op":"add_field","kind":"t","field":"f","type":"scalar","default":1e999}]"#;
    assert!(serde_json::from_str::<Lens>(huge).is_err());
    let wrong_mapping = r#"[{"op":"convert_field","kind":"t","field":"f","type":"list","forward":"zip","backward":"head"}]"#;
    assert!(serde_json::from_str::<Lens>(wrong_mapping).is_err());
}

/// The schema guide (`docs/SideDBSchemaGuide.md`): what it shows a reader to write must be what sidedb reads
const GUIDE: &str = include_str!("../../docs/SideDBSchemaGuide.md");

/// The guide's JSON code blocks, in order
fn guide_json_blocks() -> Vec<&'static str> {
    GUIDE
        .split("```json\n")
        .skip(1)
        .map(|block| block.split("```").next().unwrap())
        .collect()
}

#[test]
fn every_schema_file_in_the_derived_data_guide_reads_and_its_lenses_apply_in_turn() {
    let guide = include_str!("../../docs/SideDBDerivedDataGuide.md");
    let blocks: Vec<&str> = guide
        .split("```json\n")
        .skip(1)
        .map(|block| block.split("```").next().unwrap())
        .collect();
    assert_eq!(
        blocks.len(),
        5,
        "the first version, three lenses, and the aggregates' first version"
    );
    // The kinds its lenses start from; each lens applies to the schema the ones before it made, as the guide tells them
    let mut schema = Schema::new().kind(
        "task",
        KindSchema::new()
            .field("title", FieldType::Scalar)
            .field("done", FieldType::Scalar)
            .field("completed_at", FieldType::Scalar)
            .field("started_at", FieldType::Scalar)
            .field("owner", FieldType::Scalar)
            .field("estimate", FieldType::Scalar),
    );
    for block in blocks {
        let change = SchemaChange::from_json(block).unwrap_or_else(|e| panic!("{block}: {e}"));
        for decl in change.kinds.iter().flat_map(BTreeMap::values) {
            decl.check_expressions()
                .unwrap_or_else(|e| panic!("{block}: {e:?}"));
        }
        if let Some(kinds) = &change.kinds {
            check_aggregates(&first_kinds(kinds).kinds)
                .unwrap_or_else(|e| panic!("{block}: {e:?}"));
        }
        if let Some(lens) = change.lens {
            lens.check_expressions()
                .unwrap_or_else(|e| panic!("{block}: {e:?}"));
            schema = after(schema, lens).unwrap_or_else(|e| panic!("{block}: {e}"));
        }
    }
}

#[test]
fn the_aggregates_lens_lines_in_the_derived_data_guide_apply_to_its_schema() {
    let guide = include_str!("../../docs/SideDBDerivedDataGuide.md");
    let section = guide.split("## Aggregates").nth(1).unwrap();
    let first = section
        .split("```json\n")
        .nth(1)
        .unwrap()
        .split("```")
        .next()
        .unwrap();
    let ops: Vec<&str> = section
        .split("```text\n")
        .nth(1)
        .unwrap()
        .split("```")
        .next()
        .unwrap()
        .lines()
        .collect();
    assert_eq!(ops.len(), 2, "add_aggregate, then drop_aggregate");
    let kinds = SchemaChange::from_json(first).unwrap().kinds.unwrap();
    let mut kinds = first_kinds(&kinds);
    for op in ops {
        let lens = SchemaChange::from_json(&format!(r#"{{"lens":[{op}]}}"#))
            .unwrap()
            .lens
            .unwrap();
        lens.check_expressions()
            .unwrap_or_else(|e| panic!("{op}: {e:?}"));
        kinds = lens
            .apply(&kinds, "v")
            .unwrap_or_else(|e| panic!("{op}: {e:?}"));
        check_aggregates(&kinds.kinds).unwrap_or_else(|e| panic!("{op}: {e:?}"));
    }
}

#[test]
fn every_schema_file_in_the_guide_reads_and_its_lenses_apply() {
    let blocks = guide_json_blocks();
    assert!(blocks.len() >= 10, "{} blocks", blocks.len());
    // The kinds the guide's lenses start from: its first version, and the fields its examples change
    let base = || {
        Schema::new()
            .kind(
                "task",
                KindSchema::new()
                    .field("title", FieldType::Text)
                    .field("status", FieldType::Scalar)
                    .field("owner", FieldType::Scalar)
                    .field("estimate", FieldType::Scalar),
            )
            .kind("project", KindSchema::new())
    };
    for block in blocks {
        let change = SchemaChange::from_json(block).unwrap_or_else(|e| panic!("{block}: {e}"));
        for decl in change.kinds.iter().flat_map(BTreeMap::values) {
            decl.check_expressions()
                .unwrap_or_else(|e| panic!("{block}: {e:?}"));
        }
        if let Some(lens) = change.lens {
            after(base(), lens).unwrap_or_else(|e| panic!("{block}: {e}"));
        }
    }
}

#[test]
fn every_operation_in_the_guides_table_reads_as_its_rust_builds_it() {
    // Each row: | what | `rust` | `json` |
    let rows: Vec<(&str, &str)> = GUIDE
        .lines()
        .filter(|line| line.starts_with("| ") && line.contains("`{\"op\""))
        .map(|line| {
            let cells: Vec<&str> = line.split(" | ").collect();
            (
                cells[1].trim_matches('`'),
                cells[2].trim_end_matches(" |").trim_matches('`'),
            )
        })
        .collect();
    assert_eq!(rows.len(), 24);
    let ready = || [SortKey::descending("ready"), "rank".into()];
    let built = [
        Lens::new().add_kind("note"),
        Lens::new().drop_kind("note"),
        Lens::new().rename_kind("task", "todo"),
        Lens::new().add_field("task", "due", FieldType::Scalar, None),
        Lens::new().add_field("task", "priority", FieldType::Scalar, Some(Scalar::Int(4))),
        Lens::new().drop_field("task", "estimate", None),
        Lens::new().drop_field("task", "estimate", Some(Scalar::Int(0))),
        Lens::new().rename_field("task", "owner", "assignee"),
        Lens::new().convert_field(
            "task",
            "owner",
            FieldType::List,
            Mapping::Wrap,
            Mapping::Head,
        ),
        Lens::new().add_link("task", "blocks", &["task"]),
        Lens::new().drop_link("task", "blocks"),
        Lens::new().index("task", "due"),
        Lens::new().unindex("task", "due"),
        Lens::new().index_by("task", ready()),
        Lens::new().unindex_by("task", ready()),
        Lens::new().search("task", "notes"),
        Lens::new().search_entries("task", "comments", "text"),
        Lens::new().unsearch("task", "notes"),
        Lens::new().derive("task", "late", "item.fields.status == 'late'"),
        Lens::new().underive("task", "late"),
        Lens::new().resolve("task", "status", "values[0]"),
        Lens::new().unresolve("task", "status"),
        Lens::new().add_event(
            "task",
            "estimated",
            EventRule::new("has(item.fields.estimate)", "0")
                .subject("item.fields.title")
                .group("item.fields.sprint"),
        ),
        Lens::new().drop_event("task", "estimated"),
    ];
    for ((rust, json), lens) in rows.into_iter().zip(built) {
        let read = SchemaChange::from_json(&format!(r#"{{"lens": [{json}]}}"#))
            .unwrap_or_else(|e| panic!("{json}: {e}"));
        assert_eq!(read.lens, Some(lens), "{rust} and {json}");
    }
}

#[test]
fn the_guides_first_version_in_json_is_the_one_its_rust_declares() {
    let declared = Schema::new()
        .kind(
            "task",
            KindSchema::new()
                .field("title", FieldType::Text)
                .field("status", FieldType::Scalar)
                .field("labels", FieldType::List)
                .index("status")
                .index("labels")
                .search("title")
                .link("project", ["project"]),
        )
        .kind(
            "project",
            KindSchema::new()
                .field("name", FieldType::Scalar)
                .index("name"),
        );
    let json = SchemaChange::from_json(guide_json_blocks()[0]).unwrap();
    assert_eq!(json.kinds, declared.entries().unwrap()[0].1.kinds);
}

#[test]
fn a_schema_change_reads_from_json_as_first_kinds_or_a_lens() {
    // The example in the command's README
    let readme = SchemaChange::from_json(
        r#"{"lens": [{"op": "rename_field", "kind": "task", "from": "owner", "to": "assignee"},
            {"op": "add_field", "kind": "task", "field": "priority", "type": "scalar", "default": 4}]}"#,
    )
    .unwrap();
    assert_eq!(
        readme,
        SchemaChange::new(
            Lens::new()
                .rename_field("task", "owner", "assignee")
                .add_field("task", "priority", FieldType::Scalar, Some(Scalar::Int(4)))
        )
    );
    let kinds = SchemaChange::from_json(
        r#"{"kinds":{"task":{"fields":{"title":"scalar"},"index":["title"]}}}"#,
    )
    .unwrap();
    assert!(kinds.lens.is_none() && kinds.kinds.is_some());
    let lens = SchemaChange::from_json(
        r#"{"parent":"0123456789abcdef0123456789abcdef","lens":[{"op":"add_kind","kind":"note"}]}"#,
    )
    .unwrap();
    assert_eq!(
        lens,
        SchemaChange::new(Lens::new().add_kind("note"))
            .parent("0123456789abcdef0123456789abcdef".parse().unwrap())
    );
    for wrong in [
        "{}",
        r#"{"parent":"0123456789abcdef0123456789abcdef","kinds":{}}"#,
        r#"{"lens":[],"other":1}"#,
        r#"{"parent":"nope","lens":[]}"#,
        "not json",
    ] {
        assert!(
            matches!(
                SchemaChange::from_json(wrong),
                Err(Error::MalformedSchema(_))
            ),
            "{wrong}"
        );
    }
    let large = format!(r#"{{"lens":[],"x":"{}"}}"#, "x".repeat(MAX_VERSION_BYTES));
    assert!(matches!(
        SchemaChange::from_json(&large),
        Err(Error::MalformedSchema(_))
    ));
}

/// The chain of `schema`'s versions, as a database's record holds them
fn stored(schema: &Schema) -> Vec<(String, String)> {
    schema
        .entries()
        .unwrap()
        .iter()
        .map(|(id, entry)| (id.to_string(), entry.json()))
        .collect()
}

fn chain_of(versions: &[(String, String)]) -> SchemaChain {
    SchemaChain::of(versions.iter().map(|(n, j)| (n.as_str(), j.as_str())))
}

#[test]
fn a_chain_keeps_the_versions_that_read_and_counts_the_others() {
    let two = first().lens(Lens::new().add_kind("note"));
    let mut versions = stored(&two);
    // A version under another's name, one that doesn't read, a name that isn't one
    let (first_json, second_json) = (versions[0].1.clone(), versions[1].1.clone());
    versions.push(("0123456789abcdef0123456789abcdef".into(), second_json));
    versions.push((VersionId::of(b"x").to_string(), "x".into()));
    versions.push(("nope".into(), first_json));
    let chain = chain_of(&versions);
    assert_eq!(chain.entries.len(), 2);
    assert_eq!(chain.unreadable, 3);
    assert_eq!(chain.heads(), [two.version().unwrap().clone()]);
    let kinds = chain.kinds_at(two.version().unwrap()).unwrap();
    assert!(kinds.kinds.contains_key(&Kind::new("note")));
    assert_eq!(chain.lineage(two.version().unwrap()).len(), 2);
    // A version the chain lacks
    assert!(chain.kinds_at(&VersionId::of(b"y")).is_none());
}

#[test]
fn concurrent_changes_make_several_heads_in_name_order() {
    let a = first().lens(Lens::new().add_kind("a"));
    let b = first().lens(Lens::new().add_kind("b"));
    let mut versions = stored(&a);
    versions.extend(stored(&b));
    let chain = chain_of(&versions);
    let mut heads = vec![a.version().unwrap().clone(), b.version().unwrap().clone()];
    heads.sort();
    assert_eq!(chain.entries.len(), 3);
    assert_eq!(chain.heads(), heads);
    assert_eq!(SchemaChain::default().heads(), Vec::<VersionId>::new());
}

fn lens_after(parent: &VersionId, lens: Lens) -> VersionEntry {
    VersionEntry {
        parent: Some(parent.clone()),
        kinds: None,
        lens: Some(lens),
    }
}

fn named(entries: &[&VersionEntry]) -> Vec<(String, String)> {
    entries
        .iter()
        .map(|entry| (entry.id().to_string(), entry.json()))
        .collect()
}

#[test]
fn a_version_whose_kinds_cant_be_reached_is_unreadable_and_so_is_every_one_after_it() {
    let (root_id, root) = first().entries().unwrap()[0].clone();
    let good = lens_after(&root_id, Lens::new().add_kind("note"));
    // A lens that doesn't apply to its parent's kinds, and a version after it
    let bad = lens_after(&root_id, Lens::new().drop_kind("nowhere"));
    let after_bad = lens_after(&bad.id(), Lens::new());
    // A parent the chain lacks, and a version after it
    let orphan = lens_after(&VersionId::of(b"gone"), Lens::new());
    let after_orphan = lens_after(&orphan.id(), Lens::new());
    let chain = chain_of(&named(&[
        &root,
        &good,
        &bad,
        &after_bad,
        &orphan,
        &after_orphan,
    ]));
    assert_eq!(chain.unreadable, 4);
    assert_eq!(
        chain.entries.keys().cloned().collect::<BTreeSet<_>>(),
        BTreeSet::from([root_id.clone(), good.id()])
    );
    assert_eq!(chain.heads(), [good.id()]);
    assert!(chain.kinds_at(&root_id).is_some() && chain.kinds_at(&bad.id()).is_none());
    // The same, met from the version after first: its ancestors are resolved and failed once
    let chain = chain_of(&named(&[&after_bad, &bad, &root]));
    assert_eq!((chain.entries.len(), chain.unreadable), (1, 2));
}

#[test]
fn a_first_version_without_kinds_and_versions_whose_parents_loop_are_unreadable() {
    // What only a forged name can make: `of` takes an entry under its hash alone
    let (x, y) = (VersionId::of(b"x"), VersionId::of(b"y"));
    let empty = VersionEntry {
        parent: None,
        kinds: None,
        lens: None,
    };
    let chain = SchemaChain::of_entries(BTreeMap::from([
        (x.clone(), lens_after(&y, Lens::new())),
        (y.clone(), lens_after(&x, Lens::new())),
        (VersionId::of(b"z"), empty),
    ]));
    assert!(chain.entries.is_empty());
    assert_eq!(chain.unreadable, 3);
    assert_eq!(chain.heads(), Vec::<VersionId>::new());
    assert!(chain.kinds_at(&x).is_none());
}

#[test]
fn a_store_at_the_databases_own_schema_opens_at_the_head_that_resolves() {
    // A forged head names a parent the chain lacks: left out, the store opens at the real head
    let real = first().lens(Lens::new().add_kind("note"));
    let forged = lens_after(&VersionId::of(b"gone"), Lens::new());
    let mut versions = stored(&real);
    versions.extend(named(&[&forged]));
    let chain = chain_of(&versions);
    assert_eq!(chain.heads(), [real.version().unwrap().clone()]);
    assert_eq!(chain.unreadable, 1);
}

#[test]
fn a_version_an_earlier_sidedb_wrote_with_an_events_what_doesnt_read() {
    // Before 0.2, `subject` was `what` (SDB-47): such a version, under its own name, is unreadable, in a first
    // version's kinds and in a lens, and so is every version after it
    let base = first();
    let mut versions = stored(&base);
    let parent = base.version().unwrap().to_string();
    for json in [
        r#"{"kinds":{"task":{"events":{"e":{"when":"true","time":"1","what":"'w'"}}}}}"#.to_owned(),
        format!(
            r#"{{"parent":"{parent}","lens":[{{"op":"add_event","kind":"task","event":"e","when":"true","time":"1","what":"'w'"}}]}}"#
        ),
    ] {
        versions.push((VersionId::of(json.as_bytes()).to_string(), json));
    }
    let chain = chain_of(&versions);
    assert_eq!((chain.entries.len(), chain.unreadable), (1, 2));
    assert_eq!(chain.heads(), [base.version().unwrap().clone()]);
}

#[test]
fn derived_fields_events_and_rules_change_by_lens() {
    let with = with_rules();
    let kind = with.get(&Kind::new("task")).unwrap();
    assert!(kind.is_derived("tagged") && !kind.is_derived("title"));
    assert_eq!(
        kind.expressions,
        BTreeMap::from([
            ("summary".to_owned(), "'a task'".to_owned()),
            ("tagged".to_owned(), "size(item.fields.tags) > 0".to_owned())
        ])
    );
    assert_eq!(
        kind.resolve,
        BTreeMap::from([("title".to_owned(), "values[0]".to_owned())])
    );
    assert_eq!(
        kind.events["seen"],
        EventRule::new("true", "1").actor("'ann'")
    );
    assert!(with.derives() && with.rules(&Kind::new("task")).is_some());
    assert!(!Schema::new().kind("task", KindSchema::new()).derives());

    // Changing an expression is underive, then derive again; changing an event, drop it and add it; a rule, unresolve
    // and resolve
    let changed = after(
        with.clone(),
        Lens::new()
            .underive("task", "tagged")
            .derive("task", "tagged", "true")
            .drop_event("task", "seen")
            .add_event("task", "seen", EventRule::new("false", "2"))
            .unresolve("task", "title")
            .resolve("task", "title", "values[1]"),
    )
    .unwrap();
    let kind = changed.get(&Kind::new("task")).unwrap();
    assert_eq!(kind.expressions["tagged"], "true");
    assert_eq!(kind.events["seen"], EventRule::new("false", "2"));
    assert_eq!(kind.resolve["title"], "values[1]");
    let gone = after(
        with.clone(),
        Lens::new()
            .underive("task", "tagged")
            .underive("task", "summary")
            .drop_event("task", "seen")
            .unresolve("task", "title"),
    )
    .unwrap();
    let kind = gone.get(&Kind::new("task")).unwrap();
    assert!(kind.expressions.is_empty() && kind.events.is_empty() && !kind.is_derived("tagged"));
    assert!(kind.resolve.is_empty());
    assert!(gone.rules(&Kind::new("task")).is_none());
}

/// The first version with a derived field, an event and a rule, as a lens adds them.
fn with_rules() -> Schema {
    first().lens(
        Lens::new()
            .derive("task", "tagged", "size(item.fields.tags) > 0")
            .add_event("task", "seen", EventRule::new("true", "1").actor("'ann'"))
            .resolve("task", "title", "values[0]"),
    )
}

#[test]
fn a_kind_that_only_settles_derives_nothing_and_has_rules() {
    let settles = after(
        with_rules(),
        Lens::new()
            .underive("task", "tagged")
            .underive("task", "summary")
            .drop_event("task", "seen"),
    )
    .unwrap();
    assert!(!settles.derives() && settles.rules(&Kind::new("task")).is_some());
}

#[test]
fn a_rule_follows_its_field_through_a_rename_and_goes_with_a_drop_or_a_conversion() {
    let rule = |lens: Lens| {
        let schema = after(with_rules(), lens).unwrap();
        schema.get(&Kind::new("task")).unwrap().resolve.clone()
    };
    let renamed = rule(Lens::new().rename_field("task", "title", "name"));
    assert_eq!(
        renamed,
        BTreeMap::from([("name".to_owned(), "values[0]".to_owned())])
    );
    assert_eq!(
        rule(Lens::new().drop_field("task", "title", None)),
        BTreeMap::new()
    );
    assert_eq!(
        rule(Lens::new().convert_field(
            "task",
            "title",
            FieldType::List,
            Mapping::Wrap,
            Mapping::Head
        )),
        BTreeMap::new()
    );
    // Another field's change leaves it
    let other = rule(Lens::new().drop_field("task", "votes", None));
    assert_eq!(other.len(), 1);
}

#[test]
fn a_lens_of_derived_fields_events_and_rules_is_refused_for_what_it_cant_be() {
    let with = with_rules();
    for (lens, reason) in [
        (
            Lens::new().derive("task", "tagged", "1"),
            "tagged is so already",
        ),
        (Lens::new().derive("nowhere", "x", "1"), "no kind nowhere"),
        (Lens::new().resolve("task", "title", "values["), "title: "),
        (
            Lens::new().resolve("task", "title", "values[0]"),
            "title is so already",
        ),
        (
            Lens::new().add_event("task", "seen", EventRule::new("true", "1")),
            "kind task has an event seen",
        ),
        (
            Lens::new().drop_event("task", "unseen"),
            "kind task has no event unseen",
        ),
        (Lens::new().drop_event("nowhere", "seen"), "no kind nowhere"),
        (
            Lens::new().underive("task", "untagged"),
            "untagged isn't so",
        ),
        (Lens::new().derive("task", "bad", "("), "bad: "),
        (
            Lens::new().add_event("task", "e", EventRule::new("true", "1").actor("who")),
            "e: actor: who isn't known",
        ),
        (
            Lens::new().add_event("task", "e", EventRule::new("true", "1").subject("(")),
            "e: subject: ",
        ),
        (
            Lens::new().add_event("task", "e", EventRule::new("true", "1").group("sprint")),
            "e: group: sprint isn't known",
        ),
    ] {
        let refused = after(with.clone(), lens).unwrap_err();
        assert!(
            matches!(&refused, Error::LensRefused { op: 0, reason: r, .. } if r.starts_with(reason)),
            "{refused}"
        );
    }
}

#[test]
fn a_kinds_expressions_go_into_its_versions_json_and_back() {
    let declared = Schema::new().kind(
        "task",
        task()
            .derived("tagged", "size(item.fields.tags)")
            .event(
                "seen",
                EventRule::new("true", "1")
                    .subject("'w'")
                    .group("'g'")
                    .actor("'a'"),
            )
            .event("bare", EventRule::new("false", "2"))
            .resolve("title", "values[0]"),
    );
    let (_, entry) = &declared.entries().unwrap()[0];
    let json = entry.json();
    // A part not set isn't written
    assert!(
        json.contains(r#""derive":{"summary":"'a task'","tagged":"size(item.fields.tags)"}"#)
            && json.contains(
                r#""events":{"bare":{"when":"false","time":"2"},"seen":{"when":"true","time":"1","subject":"'w'","group":"'g'","actor":"'a'"}}"#
            )
            && json.contains(r#""resolve":{"title":"values[0]"}"#)
            && !json.contains(r#""derived""#),
        "{json}"
    );
    let chain = chain_of(&stored(&declared));
    let kinds = chain.kinds_at(declared.version().unwrap()).unwrap();
    let task = &kinds.kinds[&Kind::new("task")];
    assert_eq!(
        task.expressions,
        declared.get(&Kind::new("task")).unwrap().expressions
    );
    assert_eq!(
        task.events,
        declared.get(&Kind::new("task")).unwrap().events
    );
    assert_eq!(
        task.resolve,
        declared.get(&Kind::new("task")).unwrap().resolve
    );
    assert!(task.is_derived("tagged") && task.is_derived("summary"));
    // A version with none of them has none of their keys
    let plain = Schema::new().kind("task", KindSchema::new().field("t", FieldType::Scalar));
    let json = plain.entries().unwrap()[0].1.json();
    assert!(
        !json.contains(r#""derive""#)
            && !json.contains(r#""events""#)
            && !json.contains(r#""resolve""#),
        "{json}"
    );
    // A kind with `derived`, the key for a hook's fields before 0.2, is refused: no alias
    assert!(matches!(
        SchemaChange::from_json(r#"{"kinds":{"task":{"derived":["n"]}}}"#),
        Err(Error::MalformedSchema(_))
    ));
    // A part an event doesn't know is refused: `what` too, `subject`'s name before 0.2, with no alias
    for part in ["why", "what"] {
        assert!(
            matches!(
                SchemaChange::from_json(&format!(
                    r#"{{"kinds":{{"task":{{"events":{{"e":{{"when":"true","time":"1","{part}":"x"}}}}}}}}}}"#
                )),
                Err(Error::MalformedSchema(_))
            ),
            "{part}"
        );
    }
    // An expression a forged version holds that doesn't compile derives nothing: the rest of the kind's do
    let forged = KindDecl::of(
        &KindSchema::new()
            .derived("bad", "(")
            .derived("good", "1")
            .event("bad", EventRule::new("(", "1"))
            .event("bad_actor", EventRule::new("true", "1").actor("(")),
    );
    assert!(forged.check_expressions().is_err());
    let rules = KindRules::compile(
        &chain::first_kinds(&BTreeMap::from([("task".to_owned(), forged)])).kinds
            [&Kind::new("task")],
    );
    assert!(!rules.is_empty());
}

#[test]
fn a_lens_with_expressions_is_written_as_the_fuzz_target_forges_it() {
    // fuzz/fuzz_targets/schema_record.rs writes this shape by hand, under the name it hashes to
    let quoted = |s: &str| serde_json::to_string(s).unwrap();
    let parent = "0123456789abcdef0123456789abcdef";
    let field = "a \"quoted\"\n\u{7f} é ✓ </script>\\";
    let json = format!(
        r#"{{"parent":"{parent}","lens":[{{"op":"derive","kind":"task","field":"x","expression":{}}},{{"op":"add_event","kind":"task","event":"e","when":{},"time":{}}}]}}"#,
        quoted(field),
        quoted("true"),
        quoted("1"),
    );
    let entry = VersionEntry::parse(&json).unwrap();
    assert_eq!(entry.json(), json);
    assert_eq!(entry.id(), VersionId::of(json.as_bytes()));
}

#[test]
fn the_index_signature_names_the_expressions_engine_only_with_expressions() {
    let with = Schema::new().kind("task", task().derived("n", "1"));
    assert!(
        with.index_signature()
            .ends_with(&format!("expressions {}", expression::ENGINE))
    );
    let plain = Schema::new().kind("task", KindSchema::new().field("t", FieldType::Scalar));
    assert!(!plain.index_signature().contains("expressions"));
    // A rule that only settles doesn't change the index
    let settles = Schema::new().kind(
        "task",
        KindSchema::new()
            .field("t", FieldType::Scalar)
            .resolve("t", "values[0]"),
    );
    // The same but for the version, the first line
    let kept = |schema: &Schema| {
        let signature = schema.index_signature();
        signature.split_once('\n').unwrap().1.to_owned()
    };
    assert_eq!(kept(&settles), kept(&plain));
}

#[test]
fn a_chain_collects_every_drops_backwards_default() {
    let dropped =
        first().lens(Lens::new().drop_field("task", "title", Some(Scalar::from("untitled"))));
    let chain = chain_of(&stored(&dropped));
    assert_eq!(
        chain.dropped(),
        BTreeMap::from([(
            (Kind::new("task"), "title".to_owned()),
            Scalar::from("untitled")
        )])
    );
}
