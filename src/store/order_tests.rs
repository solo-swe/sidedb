//! Lists in the order of a kind's fields (ADR-011), against a sort of the items made here: every direction, page and
//! filter, with the indexes the schema declares and without.

use std::cmp::Ordering;

use super::*;
use crate::{FieldType, KindSchema, Lens, Order, Scalar, SchemaChange, SortKey};

/// `ready` is derived from the tasks it depends on: a write of one of them moves it.
const READY: &str = "!neighbors.exists(n, n.edge.rel == 'after' && n.edge.from == item.id && n.item.fields.status != 'done')";

fn task_kind() -> KindSchema {
    KindSchema::new()
        .field("status", FieldType::Scalar)
        .field("rank", FieldType::Scalar)
        .field("number", FieldType::Scalar)
        .field("labels", FieldType::List)
        .field("title", FieldType::Text)
        .field("votes", FieldType::Counter)
        .derived("ready", READY)
        .link("after", ["task"])
        .index("status")
        .index("labels")
        .index("title")
        .index("votes")
}

fn keys(names: &[&str]) -> Vec<SortKey> {
    names.iter().map(|name| SortKey::read(name)).collect()
}

pub(super) fn declared() -> Schema {
    let kind = [
        &["ready:desc", "rank", "number"][..],
        &["rank", "number:desc"],
        &["rank:desc"],
        &["status", "rank", "number"],
        &["status", "ready", "rank:desc"],
    ]
    .into_iter()
    .fold(task_kind(), |kind, names| kind.index_by(keys(names)));
    Schema::new().kind("task", kind)
}

/// The same fields with a column, and no index over several.
fn undeclared() -> Schema {
    Schema::new().kind("task", task_kind().index("rank").index("number"))
}

/// Twenty tasks: ranks and numbers with ties, of every type, null and never set; one deleted.
pub(super) fn store_of(schema: Schema) -> (Store, Vec<ItemId>) {
    let mut store = Store::in_memory(schema).unwrap();
    let ranks = [
        Some(Scalar::Int(2)),
        Some(Scalar::Int(0)),
        None,
        Some(Scalar::Float(1.5)),
        Some(Scalar::from("P1")),
        Some(Scalar::Null),
        Some(Scalar::Int(0)),
        Some(Scalar::Bool(true)),
        Some(Scalar::List(vec!["P1".into()])),
    ];
    let mut ids: Vec<ItemId> = Vec::new();
    for n in 0..20_usize {
        let mut change = Change::create("task").set("status", ["todo", "done", "doing"][n % 3]);
        if let Some(rank) = &ranks[n % ranks.len()] {
            change = change.set("rank", rank.clone());
        }
        if n % 5 != 0 {
            change = change.set("number", i64::try_from(n % 7).unwrap());
        }
        if n % 4 == 0 {
            change = change.push("labels", "ui");
        }
        if n % 6 == 5 {
            change = change.link("after", ids[n - 5]);
        }
        ids.push(store.put(change).unwrap());
    }
    store.put(Change::update(ids[7]).delete()).unwrap();
    (store, ids)
}

pub(super) fn value(store: &Store, id: ItemId, field: &str) -> Option<Scalar> {
    let item = store.get(id).unwrap().unwrap();
    let value = match item.field(field) {
        Some(Value::Scalar(scalar)) => Some(scalar.clone()),
        Some(Value::Counter(n)) => Some(Scalar::Float(*n)),
        _ => store.derived(id).unwrap().remove(field),
    };
    value.filter(|value| *value != Scalar::Null)
}

pub(super) fn compared(a: &Scalar, b: &Scalar) -> Ordering {
    #[allow(clippy::cast_precision_loss, reason = "the tests' numbers are small")]
    let number = |value: &Scalar| match value {
        Scalar::Int(n) => Some(*n as f64),
        Scalar::Float(n) => Some(*n),
        Scalar::Bool(b) => Some(f64::from(u8::from(*b))),
        _ => None,
    };
    let class = |value: &Scalar| match value {
        Scalar::String(_) => 1,
        Scalar::List(_) | Scalar::Map(_) => 2,
        _ => 0,
    };
    class(a).cmp(&class(b)).then_with(|| match (a, b) {
        (Scalar::String(a), Scalar::String(b)) => a.cmp(b),
        _ => number(a).partial_cmp(&number(b)).unwrap(),
    })
}

fn sorted(store: &Store, ids: &[ItemId], keys: &[SortKey]) -> Vec<ItemId> {
    let mut rows: Vec<(Vec<Option<Scalar>>, ItemId)> = ids
        .iter()
        .map(|id| {
            let values = keys.iter().map(|key| value(store, *id, &key.field));
            (values.collect(), *id)
        })
        .collect();
    rows.sort_by(|(a, a_id), (b, b_id)| {
        for (key, pair) in keys.iter().zip(a.iter().zip(b)) {
            let order = match pair {
                (Some(a), Some(b)) if key.descending => compared(b, a),
                (Some(a), Some(b)) => compared(a, b),
                (a, b) => a.is_none().cmp(&b.is_none()),
            };
            if order != Ordering::Equal {
                return order;
            }
        }
        a_id.cmp(b_id)
    });
    rows.into_iter().map(|(_, id)| id).collect()
}

const ORDERS: [&[&str]; 8] = [
    &["ready:desc", "rank", "number"],
    &["rank", "number:desc"],
    &["rank:desc", "number"],
    &["rank"],
    &["rank:desc"],
    &["number"],
    &["ready", "rank:desc"],
    &["votes"],
];

#[test]
fn every_order_filter_and_page_is_the_items_sorted() {
    for schema in [declared(), undeclared()] {
        let (store, _) = store_of(schema);
        let queries = [
            Query::kind("task"),
            Query::kind("task").with_deleted(),
            // The first key of an index, and one with no value
            Query::kind("task").eq("status", "todo"),
            Query::kind("task").eq("rank", 0),
            Query::kind("task").empty("rank"),
            Query::kind("task").eq("status", "todo").eq("labels", "ui"),
            Query::kind("task").is_in("status", ["todo".into(), "done".into()]),
            // In a scalar, and in a scalar's list
            Query::kind("task").eq("rank", "P1"),
            Query::kind("task").is_in("rank", [Scalar::Null, "P1".into(), 2.into()]),
            Query::kind("task").created_between(0, i64::MAX),
            Query::kind("task").eq("status", "nothing"),
        ];
        for query in queries {
            let ids = store.query(&query).unwrap();
            for names in ORDERS {
                let keys = keys(names);
                let query = query.clone().order(Order::By(keys.clone()));
                let want = sorted(&store, &ids, &keys);
                assert_eq!(store.query(&query).unwrap(), want, "{query:?}");
                assert_eq!(store.count(&query).unwrap(), want.len(), "{query:?}");
                // From every place in the list, looking one item past the page: across each step to the next
                let mut read = Vec::new();
                let mut page = store.list(&query.clone().limit(1)).unwrap();
                loop {
                    read.extend(page.entries);
                    let Some(next) = page.next else { break };
                    // As text, as a web page's link has it
                    let next: Position = next.to_string().parse().unwrap();
                    let rest = query.clone().after(next);
                    assert_eq!(store.count(&rest).unwrap(), want.len() - read.len());
                    page = store.list(&rest.limit(1)).unwrap();
                }
                assert_eq!(read, want, "{query:?}");
            }
        }
    }
}

#[test]
fn a_filter_with_many_matches_gives_the_same_from_the_orders_index() {
    let store = Store::in_memory(declared()).unwrap();
    // Over the number read from the filter: half of them match it. Rows alone, as documents take a second to write
    store
        .conn
        .execute_batch(
            "CREATE TEMP TABLE n AS WITH RECURSIVE s (n) AS (SELECT 0 UNION ALL SELECT n + 1 FROM s WHERE n < 2099)
                 SELECT n, printf('01a2a762-0000-7000-8000-%012x', n) AS id FROM s;
             INSERT INTO items SELECT id, 'task', x'', x'' FROM n;
             INSERT INTO fields_0 (item, deleted, c1, c2) SELECT id, 0, n, n % 3 FROM n;
             INSERT INTO element_index SELECT 0, 0, 0, 'ui', id FROM n WHERE n % 2 = 0;",
        )
        .unwrap();
    let ids: Vec<ItemId> = (0..2_100)
        .map(|n| format!("01a2a762-0000-7000-8000-{n:012x}").parse().unwrap())
        .collect();
    let query = Query::kind("task").eq("labels", "ui").order(Order::by([
        SortKey::ascending("rank"),
        SortKey::descending("number"),
    ]));
    let mut want: Vec<usize> = (0..2_100).step_by(2).collect();
    want.sort_by_key(|n| (n % 3, std::cmp::Reverse(*n)));
    let want: Vec<ItemId> = want.into_iter().map(|n| ids[n]).collect();
    assert_eq!(store.query(&query).unwrap(), want);
    let page = store.list(&query.clone().limit(500)).unwrap();
    assert_eq!(page.entries, want[..500]);
    let rest = store.query(&query.after(page.next.unwrap())).unwrap();
    assert_eq!(rest, want[500..]);
}

#[test]
fn a_write_moves_the_items_whose_derived_key_it_changes_also_between_two_pages() {
    let mut store = Store::in_memory(declared()).unwrap();
    let mut task = |number: i64, after: Option<ItemId>| {
        let change = Change::create("task")
            .set("status", "todo")
            .set("rank", 1)
            .set("number", number);
        let change = after.into_iter().fold(change, |c, id| c.link("after", id));
        store.put(change).unwrap()
    };
    let first = task(1, None);
    let blocked = task(2, Some(first));
    let last = task(3, None);
    let query = Query::kind("task").order(Order::By(keys(&["ready:desc", "rank", "number"])));
    assert_eq!(store.query(&query).unwrap(), [first, last, blocked]);

    // After the page that has the first task, the one it blocked is ready: it comes next
    let page = store.list(&query.clone().limit(1)).unwrap();
    assert_eq!(page.entries, [first]);
    store
        .put(Change::update(first).set("status", "done"))
        .unwrap();
    let rest = query.clone().after(page.next.unwrap());
    assert_eq!(store.query(&rest).unwrap(), [blocked, last]);
    assert_eq!(store.query(&query).unwrap(), [first, blocked, last]);
}

#[test]
fn an_order_there_cant_be_is_refused_by_a_list_and_a_count() {
    let (store, _) = store_of(declared());
    let task = || Query::kind("task");
    let by = |names: &[&str]| Order::By(keys(names));
    let cases = [
        (task().order(by(&[])), "by no field"),
        (task().order(by(&["rank", "rank:desc"])), "by rank twice"),
        (task().order(by(&["labels"])), "by labels, a list"),
        (
            task().order(by(&["rank", "title"])),
            "by title, which isn't an indexed or derived field of task",
        ),
        (task().order(by(&["nope"])), "by nope, which"),
        // Before a filter that matches nothing
        (task().eq("nope", 1).order(by(&["nope"])), "by nope, which"),
        (
            Query::kind("review").order(by(&["rank"])),
            "field of review",
        ),
        (Query::all().order(by(&["rank"])), "without a kind"),
    ];
    for (query, why) in cases {
        for refused in [store.list(&query).map(drop), store.count(&query).map(drop)] {
            assert!(
                matches!(&refused, Err(Error::InvalidArgument(reason)) if reason.contains(why)),
                "{query:?}: {refused:?}"
            );
        }
    }
    // A position of another order, by ID or by other keys
    let next = |order: Order| store.list(&task().order(order).limit(1)).unwrap().next;
    for (from, to) in [
        (Order::Id, by(&["rank"])),
        (by(&["rank"]), by(&["rank:desc"])),
        (by(&["rank"]), Order::Creation),
        (by(&["rank"]), Order::Id),
    ] {
        let query = task().order(to).after(next(from).unwrap());
        for query in [query.clone(), query.eq("status", "todo")] {
            assert!(
                matches!(store.list(&query), Err(Error::InvalidArgument(_))),
                "{query:?}"
            );
        }
    }
}

#[test]
fn a_field_only_in_an_index_over_several_can_be_filtered_on() {
    let (store, ids) = store_of(declared());
    let zero = Query::kind("task").eq("rank", 0).eq("number", 1);
    assert_eq!(store.query(&zero).unwrap(), [ids[1]]);
}

fn refused(change: &SchemaChange) -> String {
    let mut store = Store::in_memory(Schema::stored()).unwrap();
    match store.set_schema(change) {
        Err(Error::SchemaChangeRefused(why)) => why,
        other => panic!("{other:?}"),
    }
}

#[test]
fn an_index_the_store_cant_keep_is_refused_where_the_schema_is_set() {
    let with =
        |names: &[&str]| SchemaChange::first().kind("task", task_kind().index_by(keys(names)));
    let nine = ["a", "b", "c", "d", "e", "f", "g", "h", "i"];
    for (names, why) in [
        (&[][..], "kind task has an index by 0 fields"),
        (&nine, "an index by 9 fields: it takes 1 to 8"),
        (&["rank", "rank:desc"], "an index by rank twice"),
        (&["labels"], "an index by labels, which isn't"),
        (&["title"], "an index by title, which isn't"),
        (&["nope"], "an index by nope, which isn't"),
    ] {
        let reason = refused(&with(names));
        assert!(reason.contains(why), "{names:?}: {reason}");
    }
    let many = |count: usize| {
        let kind = (0..count).fold(KindSchema::new(), |kind, n| {
            let field = format!("f{n}");
            kind.field(&field, FieldType::Scalar).index_by([field])
        });
        SchemaChange::first().kind("task", kind)
    };
    assert!(refused(&many(33)).contains("33 indexes over several fields, over the limit of 32"));
    let mut store = Store::in_memory(Schema::stored()).unwrap();
    store.set_schema(&many(32)).unwrap();
    // An aggregate is a key as a derived field is
    let sprint = KindSchema::new()
        .aggregate("tasks", crate::Aggregate::count("task", "after"))
        .index_by([SortKey::descending("tasks")]);
    let kinds = SchemaChange::first().kind("task", task_kind().link("after", ["sprint"]));
    let mut store = Store::in_memory(Schema::stored()).unwrap();
    store.set_schema(&kinds.kind("sprint", sprint)).unwrap();
    let empty = store.put(Change::create("sprint")).unwrap();
    let full = store.put(Change::create("sprint")).unwrap();
    store
        .put(Change::create("task").link("after", full))
        .unwrap();
    let most_first = Query::kind("sprint").order(Order::by([SortKey::descending("tasks")]));
    assert_eq!(store.query(&most_first).unwrap(), [full, empty]);
}

#[test]
fn a_lens_adds_drops_and_renames_an_indexs_keys_and_the_store_follows() {
    let mut store = Store::in_memory(Schema::stored()).unwrap();
    let first = SchemaChange::from_json(
        r#"{"kinds":{"task":{"fields":{"rank":"scalar","number":"scalar"},"index_by":[["rank:desc","number"]]}}}"#,
    )
    .unwrap();
    store.set_schema(&first).unwrap();
    let low = store.put(Change::create("task").set("rank", 1)).unwrap();
    let high = store.put(Change::create("task").set("rank", 2)).unwrap();
    let mut lens = |lens: Lens| store.set_schema(&SchemaChange::new(lens)).map(drop);

    lens(Lens::new().rename_field("task", "rank", "priority")).unwrap();
    // It has the renamed key now, so that is the one to drop
    let old = Lens::new().unindex_by("task", keys(&["rank:desc", "number"]));
    assert!(matches!(lens(old), Err(Error::LensRefused { reason, .. })
        if reason == "kind task has no index by rank:desc, number"));
    let again = Lens::new().index_by("task", keys(&["priority:desc", "number"]));
    assert!(matches!(lens(again), Err(Error::LensRefused { reason, .. })
        if reason == "the index by priority:desc, number is there"));
    // A list has no order: the index by it goes first
    let list = || {
        Lens::new().convert_field(
            "task",
            "priority",
            FieldType::List,
            crate::Mapping::Wrap,
            crate::Mapping::Head,
        )
    };
    assert!(matches!(lens(list()), Err(Error::SchemaChangeRefused(why))
        if why.contains("an index by priority, which isn't")));
    lens(Lens::new().index_by("task", ["number"])).unwrap();

    // Read through the store at the new version
    store.reconcile(ChangeSource::Write).unwrap();
    let query = Query::kind("task").order(Order::By(keys(&["priority:desc", "number"])));
    assert_eq!(store.query(&query).unwrap(), [high, low]);

    // A field dropped takes the indexes by it, and no other
    let mut lens = |lens: Lens| store.set_schema(&SchemaChange::new(lens)).map(drop);
    lens(Lens::new().drop_field("task", "priority", None)).unwrap();
    lens(Lens::new().unindex_by("task", ["number"])).unwrap();
    store.reconcile(ChangeSource::Write).unwrap();
    assert!(store.query(&query).is_err());
}

#[test]
fn a_forged_index_by_no_column_is_left_out_and_the_store_opens() {
    // Set by no schema update of ours: the kinds as given
    let kind = task_kind().index_by(["nope"]).index_by(["labels"]);
    let (store, _) = store_of(Schema::new().kind("task", kind));
    let indexes: i64 = store
        .conn
        .query_row("SELECT count(*) FROM declared_indexes", [], |r| r.get(0))
        .unwrap();
    assert_eq!(indexes, 0);
}

#[test]
fn a_sort_key_is_written_and_read_back_whatever_its_name_ends_with() {
    for (key, text) in [
        (SortKey::ascending("rank"), "rank"),
        (SortKey::descending("rank"), "rank:desc"),
        (SortKey::ascending("a:desc"), "a:desc:asc"),
        (SortKey::descending("a:asc"), "a:asc:desc"),
        (SortKey::from("a:asc".to_owned()), "a:asc:asc"),
    ] {
        assert_eq!(key.to_string(), text);
        assert_eq!(SortKey::read(text), key);
        let json = serde_json::to_string(&key).unwrap();
        assert_eq!(json, format!("\"{text}\""));
        assert_eq!(serde_json::from_str::<SortKey>(&json).unwrap(), key);
    }
    assert_eq!(SortKey::read("rank:asc"), SortKey::ascending("rank"));
    assert!(serde_json::from_str::<SortKey>("5").is_err());
}
