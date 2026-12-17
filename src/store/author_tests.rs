//! Who wrote an item and when (SDB-39): the stamps a store writes, how they merge, trim and read when forged, the
//! queries on them, what a commit changed, and what expressions see.

use std::sync::Arc;
use std::time::Duration;

use loro::{ExportMode, LoroDoc, LoroValue};

use super::*;
use crate::clock::FakeClock;
use crate::{EventQuery, EventRule, FieldType, Order, Query};

const T: i64 = 1_765_843_200_000;

fn clock() -> Arc<FakeClock> {
    Arc::new(FakeClock::at_millis(T.unsigned_abs()))
}

fn schema() -> Schema {
    Schema::new().kind(
        "task",
        KindSchema::new()
            .field("title", FieldType::Scalar)
            .field("done", FieldType::Scalar)
            .field("description", FieldType::Text)
            .field("notes", FieldType::List)
            .field("votes", FieldType::Counter)
            .link("depends_on", ["task"]),
    )
}

fn ada() -> Author {
    Author::new("Ada").email("ada@example.com")
}

fn bob() -> Author {
    Author::new("Bob")
}

/// A store writing as `author`, at a clock of its own, from `T`
fn store_by(author: Option<Author>) -> (Store, Arc<FakeClock>) {
    let clock = clock();
    let store = Store::in_memory(schema())
        .unwrap()
        .with_clock(clock.clone());
    let store = match author {
        Some(author) => store.with_author(author),
        None => store,
    };
    (store, clock)
}

fn create(store: &mut Store, title: &str) -> ItemId {
    store
        .put(Change::create("task").set("title", title))
        .unwrap()
}

fn item(store: &Store, id: ItemId) -> Item {
    store.get(id).unwrap().unwrap()
}

/// An item's document as a writer before SDB-39 wrote it: no stamps, no stamp line
fn unstamped_document(id: ItemId, title: &str, created: Option<LoroValue>) -> Vec<u8> {
    let doc = LoroDoc::new();
    let meta = doc.get_map(crate::item::ITEM);
    meta.insert("id", id.to_string()).unwrap();
    meta.insert("kind", "task").unwrap();
    if let Some(created) = created {
        meta.insert(CREATED, created).unwrap();
    }
    doc.get_map(crate::item::FIELDS)
        .insert("title", title)
        .unwrap();
    doc.set_next_commit_message("written by hand");
    doc.commit();
    doc.export(ExportMode::snapshot()).unwrap()
}

#[test]
fn a_store_with_an_author_records_it_and_the_time_with_every_write() {
    let (mut store, clock) = store_by(Some(ada()));
    let id = create(&mut store, "a");
    let created = item(&store, id);
    assert_eq!(created.created_by(), Some(&ada()));
    assert_eq!(created.created_at(), Some(T));
    assert_eq!(created.last_updated_by(), Some(&ada()));
    assert_eq!(created.last_updated_at(), Some(T));

    clock.advance(Duration::from_millis(1_500));
    store
        .put(Change::update(id).set("title", "b").message("rename"))
        .unwrap();
    let updated = item(&store, id);
    assert_eq!(updated.created_at(), Some(T));
    assert_eq!(updated.created_by(), Some(&ada()));
    assert_eq!(updated.last_updated_at(), Some(T + 1_500));

    let history = store.history(id).unwrap().unwrap();
    let commits: Vec<_> = history
        .commits
        .iter()
        .map(|c| (c.author.clone(), c.time, c.message.clone()))
        .collect();
    assert_eq!(
        commits,
        [
            (Some(ada()), Some(T), None),
            (Some(ada()), Some(T + 1_500), Some("rename".to_owned()))
        ]
    );
}

#[test]
fn without_an_author_a_write_records_its_time_alone() {
    let (mut store, _) = store_by(None);
    let id = create(&mut store, "a");
    let read = item(&store, id);
    assert_eq!(read.created_by(), None);
    assert_eq!(read.last_updated_by(), None);
    assert_eq!(read.created_at(), Some(T));
    let commit = &store.history(id).unwrap().unwrap().commits[0];
    assert_eq!((commit.author.clone(), commit.time), (None, Some(T)));
}

#[test]
fn two_authors_writing_at_once_read_the_same_latest_change_on_both_replicas() {
    let (mut a, a_clock) = store_by(Some(ada()));
    let (mut b, b_clock) = store_by(Some(bob()));
    let id = create(&mut a, "a");
    b.merge(id, &a.snapshot(id)).unwrap().unwrap();
    a_clock.advance(Duration::from_secs(1));
    b_clock.advance(Duration::from_secs(2));
    a.put(Change::update(id).set("done", true)).unwrap();
    b.put(Change::update(id).push("notes", "n")).unwrap();
    let (from_a, from_b) = (a.snapshot(id), b.snapshot(id));
    a.merge(id, &from_b).unwrap().unwrap();
    b.merge(id, &from_a).unwrap().unwrap();

    let (on_a, on_b) = (item(&a, id), item(&b, id));
    assert_eq!(on_a, on_b);
    assert_eq!(on_a.created_by(), Some(&ada()));
    // One of the two, the merge's choice, on both
    let last = (on_a.last_updated_by().cloned(), on_a.last_updated_at());
    assert!(
        last == (Some(ada()), Some(T + 1_000)) || last == (Some(bob()), Some(T + 2_000)),
        "{last:?}"
    );
    // Each commit keeps its own author
    let authors: Vec<_> = a
        .history(id)
        .unwrap()
        .unwrap()
        .commits
        .iter()
        .map(|c| c.author.clone().unwrap().name)
        .collect();
    assert_eq!(authors.len(), 3);
    assert_eq!(authors[0], "Ada");
    assert!(authors.contains(&"Bob".to_owned()), "{authors:?}");
}

#[test]
fn an_item_written_before_sidedb_recorded_who_reads_none_until_its_next_write() {
    let (mut store, _) = store_by(Some(ada()));
    let id = ItemId::generate();
    store
        .merge(id, &unstamped_document(id, "old", None))
        .unwrap()
        .unwrap();
    let old = item(&store, id);
    assert_eq!(
        (
            old.created_by(),
            old.created_at(),
            old.last_updated_by(),
            old.last_updated_at()
        ),
        (None, None, None, None)
    );
    let commit = &store.history(id).unwrap().unwrap().commits[0];
    assert_eq!(
        (
            commit.author.clone(),
            commit.time,
            commit.message.as_deref()
        ),
        (None, None, Some("written by hand"))
    );
    store.put(Change::update(id).set("title", "new")).unwrap();
    let new = item(&store, id);
    assert_eq!(new.created_at(), None);
    assert_eq!(new.last_updated_by(), Some(&ada()));
    assert_eq!(new.last_updated_at(), Some(T));
}

#[test]
fn a_forged_record_reads_as_far_as_it_reads() {
    let (mut store, _) = store_by(None);
    for (created, want) in [
        (LoroValue::from("yesterday"), None),
        (
            vec![("at".to_owned(), LoroValue::from("7"))]
                .into_iter()
                .collect::<std::collections::HashMap<_, _>>()
                .into(),
            None,
        ),
        (
            vec![
                ("at".to_owned(), LoroValue::I64(7)),
                ("name".to_owned(), LoroValue::I64(1)),
            ]
            .into_iter()
            .collect::<std::collections::HashMap<_, _>>()
            .into(),
            Some((None, 7)),
        ),
        (
            vec![
                ("at".to_owned(), LoroValue::I64(7)),
                ("name".to_owned(), LoroValue::from("x".repeat(1_000))),
            ]
            .into_iter()
            .collect::<std::collections::HashMap<_, _>>()
            .into(),
            Some((Some("x".repeat(crate::author::MAX_CHARS)), 7)),
        ),
    ] {
        let id = ItemId::generate();
        store
            .merge(id, &unstamped_document(id, "t", Some(created)))
            .unwrap()
            .unwrap();
        let read = item(&store, id);
        let got = read
            .created_at()
            .map(|at| (read.created_by().map(|a| a.name.clone()), at));
        assert_eq!(got, want);
    }
}

#[test]
fn a_trimmed_document_keeps_who_created_it() {
    let (mut store, clock) = store_by(Some(ada()));
    let id = create(&mut store, "a");
    for n in 0..3 {
        clock.advance(Duration::from_secs(1));
        store
            .put(Change::update(id).set("title", format!("v{n}")))
            .unwrap();
    }
    let doc = LoroDoc::new();
    doc.import(&store.snapshot(id)).unwrap();
    let at = doc.oplog_frontiers();
    clock.advance(Duration::from_secs(1));
    store.put(Change::update(id).set("done", true)).unwrap();
    let doc = LoroDoc::new();
    doc.import(&store.snapshot(id)).unwrap();
    let trimmed = doc.export(ExportMode::shallow_snapshot(&at)).unwrap();

    let (mut other, _) = store_by(None);
    other.merge(id, &trimmed).unwrap().unwrap();
    let read = item(&other, id);
    assert_eq!(read.created_by(), Some(&ada()));
    assert_eq!(read.created_at(), Some(T));
    assert_eq!(read.last_updated_at(), Some(T + 4_000));
    let history = other.history(id).unwrap().unwrap();
    assert!(history.trimmed);
    // What came before the trim isn't there to compare with; what came after is
    let changed: Vec<_> = history.commits.iter().map(|c| c.changed.clone()).collect();
    assert_eq!(changed.first(), Some(&None));
    assert_eq!(changed.last(), Some(&Some(vec!["done".to_owned()])));
}

#[test]
fn each_commit_names_what_it_changed() {
    let (mut store, clock) = store_by(None);
    let other = create(&mut store, "other");
    let id = store
        .put(
            Change::create("task")
                .set("title", "a")
                .set_text("description", "d")
                .increment("votes", 1.0)
                .link("depends_on", other),
        )
        .unwrap();
    // A millisecond apart: writes of one millisecond, with one message, fold into one commit
    clock.advance(Duration::from_millis(1));
    store
        .put(Change::update(id).push("notes", "n").set("done", true))
        .unwrap();
    clock.advance(Duration::from_millis(1));
    store.put(Change::update(id).delete()).unwrap();
    let changed: Vec<_> = store
        .history(id)
        .unwrap()
        .unwrap()
        .commits
        .into_iter()
        .map(|c| c.changed.unwrap())
        .collect();
    assert_eq!(
        changed,
        [
            vec!["description", "links", "title", "votes"],
            vec!["done", "notes"],
            vec!["deleted"],
        ]
    );
    // A key the store's version doesn't know is named as the document holds it
    let doc = LoroDoc::new();
    doc.import(&store.snapshot(id)).unwrap();
    doc.get_map(crate::item::FIELDS).insert("extra", 1).unwrap();
    doc.commit();
    store
        .merge(id, &doc.export(ExportMode::snapshot()).unwrap())
        .unwrap()
        .unwrap();
    let last = store.history(id).unwrap().unwrap().commits.pop().unwrap();
    assert_eq!(last.changed, Some(vec!["extra".to_owned()]));
}

#[test]
fn the_export_writes_a_name_without_an_email_and_an_item_that_records_none() {
    let (mut store, _) = store_by(Some(bob()));
    let id = create(&mut store, "a");
    let old = ItemId::generate();
    store
        .merge(old, &unstamped_document(old, "old", None))
        .unwrap()
        .unwrap();
    let mut out = Vec::new();
    store.export_items(&[id, old], &mut out).unwrap();
    let out = String::from_utf8(out).unwrap();
    let bob = r#"{"name":"Bob","email":null}"#;
    assert!(
        out.contains(&format!(
            "\"created_by\":{bob},\"created_at\":{T},\"last_updated_by\":{bob},\"last_updated_at\":{T},"
        )),
        "{out}"
    );
    assert!(
        out.contains(
            "\"created_by\":null,\"created_at\":null,\"last_updated_by\":null,\"last_updated_at\":null,"
        ),
        "{out}"
    );
}

#[test]
fn only_the_items_own_containers_name_what_a_commit_changed() {
    // A document no store wrote: a child container, and a root named as the fields' but a list
    let doc = LoroDoc::new();
    let child = doc
        .get_map("other")
        .insert_container("nested", loro::LoroMap::new())
        .unwrap();
    child.insert("x", 1).unwrap();
    doc.get_list(crate::item::FIELDS).push(1).unwrap();
    doc.get_map(crate::item::FIELDS)
        .insert("title", "t")
        .unwrap();
    doc.commit();
    let commit = crate::History::of(&doc).commits[0].id;
    assert_eq!(
        crate::history::changed_in(&doc, commit, str::to_owned),
        Some(vec!["title".to_owned()])
    );
}

#[test]
fn a_commit_the_document_doesnt_hold_changed_nothing_known() {
    let doc = LoroDoc::new();
    let missing = crate::CommitId {
        peer: 9,
        counter: 3,
    };
    assert_eq!(
        crate::history::changed_in(&doc, missing, str::to_owned),
        None
    );
}

#[test]
fn a_field_converted_since_is_named_by_its_name_at_the_stores_version() {
    let v2 = schema().lens(crate::Lens::new().convert_field(
        "task",
        "title",
        FieldType::List,
        crate::Mapping::Wrap,
        crate::Mapping::Head,
    ));
    let (mut old, _) = store_by(None);
    let id = create(&mut old, "a");
    let mut new = Store::in_memory(v2).unwrap();
    new.merge(id, &old.snapshot(id)).unwrap().unwrap();
    old.put(Change::update(id).set("title", "b")).unwrap();
    new.merge(id, &old.snapshot(id)).unwrap().unwrap();
    // The old version wrote its own key: the new version names it as its field
    let last = new.history(id).unwrap().unwrap().commits.pop().unwrap();
    assert_eq!(last.changed, Some(vec!["title".to_owned()]));
    // A kind the store doesn't know: keys as they are
    assert_eq!(
        new.schema.field_of_key(&Kind::new("ghost"), "title"),
        "title"
    );
}

#[test]
fn queries_filter_and_order_by_who_wrote_an_item_and_when() {
    let (mut store, clock) = store_by(Some(ada()));
    let first = create(&mut store, "first");
    clock.advance(Duration::from_secs(10));
    let second = create(&mut store, "second");
    let mut bobs = store.with_author(bob());
    clock.advance(Duration::from_secs(10));
    bobs.put(Change::update(first).set("done", true)).unwrap();
    // One written before sidedb recorded who, and when
    let old = ItemId::generate();
    bobs.merge(old, &unstamped_document(old, "old", None))
        .unwrap()
        .unwrap();
    let store = bobs;

    let ids = |query: Query| store.query(&query).unwrap();
    assert_eq!(ids(Query::kind("task").created_by("Ada")), [first, second]);
    assert_eq!(
        ids(Query::kind("task").created_by("ada@example.com")),
        [first, second]
    );
    assert_eq!(ids(Query::kind("task").created_by("Bob")), []);
    assert_eq!(ids(Query::kind("task").last_updated_by("Bob")), [first]);
    assert_eq!(ids(Query::kind("task").last_updated_by("Ada")), [second]);
    // At the start, not at the end
    assert_eq!(
        ids(Query::kind("task").created_between(T, T + 10_000)),
        [first]
    );
    assert_eq!(
        ids(Query::kind("task").created_between(T + 1, T + 10_001)),
        [second]
    );
    assert_eq!(
        ids(Query::kind("task").last_updated_between(T + 20_000, i64::MAX)),
        [first]
    );
    assert_eq!(
        ids(Query::kind("task")
            .created_by("Ada")
            .last_updated_by("Bob")
            .eq("title", "first")),
        []
    );
    // Orders: one with no time after the others, both ways
    assert_eq!(ids(Query::kind("task")), {
        let mut all = vec![first, second, old];
        all.sort();
        all
    });
    assert_eq!(
        ids(Query::kind("task").order(Order::Creation)),
        [first, second, old]
    );
    assert_eq!(
        ids(Query::kind("task").order(Order::CreationNewestFirst)),
        [second, first, old]
    );
    assert_eq!(
        ids(Query::kind("task").order(Order::LastUpdate)),
        [second, first, old]
    );
    assert_eq!(
        ids(Query::kind("task")
            .order(Order::LastUpdateNewestFirst)
            .limit(1)),
        [first]
    );
    assert_eq!(
        ids(Query::kind("task").order(Order::Id)),
        ids(Query::kind("task"))
    );
}

#[test]
fn expressions_read_who_wrote_an_item_and_when() {
    let schema = Schema::new().kind(
        "task",
        KindSchema::new()
            .field("title", FieldType::Scalar)
            .field("done", FieldType::Scalar)
            .derived_as(
                "creator",
                "has(item.created_by) ? item.created_by.name : 'nobody'",
            )
            .derived_as(
                "mailed",
                "has(item.last_updated_by) && has(item.last_updated_by.email) ? 'yes' : 'no'",
            )
            .derived_as(
                "age",
                "has(item.last_updated_at) ? item.last_updated_at - item.created_at : -1",
            )
            .event(
                "finished",
                EventRule::new(
                    "has(item.fields.done) && item.fields.done",
                    "item.last_updated_at",
                )
                .actor("item.last_updated_by.name"),
            ),
    );
    let clock = clock();
    let mut store = Store::in_memory(schema.clone())
        .unwrap()
        .with_clock(clock.clone())
        .with_author(ada());
    let id = store.put(Change::create("task").set("title", "a")).unwrap();
    clock.advance(Duration::from_secs(3));
    let mut store = store.with_author(bob());
    store.put(Change::update(id).set("done", true)).unwrap();
    let derived = store.derived(id).unwrap();
    assert_eq!(derived.get("creator"), Some(&crate::Scalar::from("Ada")));
    assert_eq!(derived.get("mailed"), Some(&crate::Scalar::from("no")));
    assert_eq!(derived.get("age"), Some(&crate::Scalar::Int(3_000)));
    let events = store.events(&EventQuery::new()).unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].1.time, T + 3_000);
    assert_eq!(events[0].1.actor.as_deref(), Some("Bob"));

    // An item that records none
    let mut plain = Store::in_memory(schema).unwrap();
    let old = ItemId::generate();
    plain
        .merge(old, &unstamped_document(old, "old", None))
        .unwrap()
        .unwrap();
    let derived = plain.derived(old).unwrap();
    assert_eq!(derived.get("creator"), Some(&crate::Scalar::from("nobody")));
    assert_eq!(derived.get("age"), Some(&crate::Scalar::Int(-1)));
}

#[test]
fn the_databases_record_is_written_by_its_author_too() {
    let (mut store, _) = store_by(Some(ada()));
    store
        .set_schema(&SchemaChange::new(crate::Lens::new().add_field(
            "task",
            "owner",
            FieldType::Scalar,
            None,
        )))
        .unwrap();
    let record = store.history(ItemId::DATABASE).unwrap();
    // The record is set aside from the items: read from its own table
    assert_eq!(record, None);
    let doc = db::load_set_aside(&store.conn, ItemId::DATABASE)
        .unwrap()
        .unwrap();
    let history = crate::History::of(&doc);
    assert!(history.commits.iter().all(|c| c.author == Some(ada())));
}
