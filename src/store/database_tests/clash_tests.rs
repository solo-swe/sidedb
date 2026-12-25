//! Clashes between stores (ADR-010): what every replica lists, what settles one, and what is refused.

use rusqlite::{Transaction, TransactionBehavior};

use super::author_tests::{ada, store_by};
use super::*;
use crate::store::memory_transport_tests::MemoryTransport;
use crate::sync::{SyncLimits, Version};
use crate::{ClashSide, Lens, Mapping};

fn kind() -> KindSchema {
    KindSchema::new()
        .field("title", FieldType::Scalar)
        .field("status", FieldType::Scalar)
        .field("notes", FieldType::List)
}

fn schema() -> Schema {
    Schema::new().kind("task", kind()).kind("note", kind())
}

/// A task, and as many replicas of it as schemas, each at its own.
fn replicas(schemas: Vec<Schema>) -> (Vec<Store>, ItemId) {
    let mut stores: Vec<Store> = schemas
        .into_iter()
        .map(|schema| Store::in_memory(schema).unwrap())
        .collect();
    let id = stores[0]
        .put(Change::create("task").set("title", "T"))
        .unwrap();
    let document = stores[0].snapshot(id);
    for store in &mut stores[1..] {
        store.merge(id, &document).unwrap().unwrap();
    }
    (stores, id)
}

fn pair() -> (Store, Store, ItemId) {
    let (stores, id) = replicas(vec![schema(), schema()]);
    let [a, b] = <[Store; 2]>::try_from(stores).ok().unwrap();
    (a, b, id)
}

/// Two replicas that wrote "A" and "B" as the title apart, then merged each other's.
fn clashing() -> (Store, Store, ItemId, Clash) {
    let (mut a, mut b, id) = pair();
    title(&mut a, id, "A");
    title(&mut b, id, "B");
    exchange(&mut a, &mut b, id);
    let clash = only(&a);
    (a, b, id, clash)
}

fn title(store: &mut Store, id: ItemId, title: &str) {
    store.put(Change::update(id).set("title", title)).unwrap();
}

fn exchange(a: &mut Store, b: &mut Store, id: ItemId) {
    let (ours, theirs) = (a.snapshot(id), b.snapshot(id));
    a.merge(id, &theirs).unwrap().unwrap();
    b.merge(id, &ours).unwrap().unwrap();
}

fn listed(store: &Store) -> Vec<Clash> {
    store.clashes(&ClashQuery::new()).unwrap().entries
}

fn only(store: &Store) -> Clash {
    let [clash] = <[Clash; 1]>::try_from(listed(store)).unwrap();
    clash
}

fn values(clash: &Clash) -> Vec<String> {
    let mut values: Vec<String> = clash
        .sides
        .iter()
        .map(|side| match &side.value {
            Some(Scalar::String(text)) => text.clone(),
            other => format!("{other:?}"),
        })
        .collect();
    values.sort();
    values
}

fn held(store: &Store, id: ItemId, field: &str) -> Option<Scalar> {
    match store.get(id).unwrap()?.field(field) {
        Some(Value::Scalar(scalar)) => Some(scalar.clone()),
        _ => None,
    }
}

fn revisions(store: &Store, id: ItemId) -> usize {
    let history = store.history(id, &HistoryQuery::new()).unwrap().unwrap();
    history.revisions.entries.len()
}

#[test]
fn every_replica_lists_the_same_clash_until_a_write_that_knew_its_sides() {
    let (mut a, mut b, id, clash) = clashing();
    assert_eq!((clash.item, clash.field.as_str()), (id, "title"));
    assert_eq!(values(&clash), ["A", "B"]);
    assert_eq!(clash.kept, held(&a, id, "title"));
    // On both, and on a third that only pulled the merged document
    assert_eq!(only(&b), clash);
    let mut third = Store::in_memory(schema()).unwrap();
    third.merge(id, &a.snapshot(id)).unwrap().unwrap();
    assert_eq!(only(&third), clash);

    // Another field's write leaves it, and so does the value the field has already
    a.put(Change::update(id).set("status", "done")).unwrap();
    a.put(Change::update(id).set("title", clash.kept.clone().unwrap()))
        .unwrap();
    assert_eq!(listed(&a), [clash]);
    // A write of the field that knew both sides settles it, here and wherever it's merged
    title(&mut a, id, "C");
    assert_eq!(listed(&a), []);
    for store in [&mut b, &mut third] {
        store.merge(id, &a.snapshot(id)).unwrap().unwrap();
        assert_eq!(listed(store), []);
    }
}

#[test]
fn two_settlements_apart_agree_or_clash_and_so_does_a_write_that_knew_neither_side() {
    let (mut a, mut b, id, _) = clashing();
    title(&mut a, id, "C");
    title(&mut b, id, "C");
    exchange(&mut a, &mut b, id);
    assert_eq!(listed(&a), []);

    let (mut a, mut b, id, _) = clashing();
    title(&mut a, id, "C");
    title(&mut b, id, "D");
    exchange(&mut a, &mut b, id);
    assert_eq!(values(&only(&a)), ["C", "D"]);
    assert_eq!(listed(&a), listed(&b));

    let (mut stores, id) = replicas(vec![schema(), schema(), schema()]);
    for (store, value) in stores.iter_mut().zip(["A", "B", "late"]) {
        title(store, id, value);
    }
    let [mut a, mut b, late] = <[Store; 3]>::try_from(stores).ok().unwrap();
    exchange(&mut a, &mut b, id);
    title(&mut a, id, "C");
    a.merge(id, &late.snapshot(id)).unwrap().unwrap();
    assert_eq!(values(&only(&a)), ["C", "late"]);
}

#[test]
fn a_clash_has_every_side_and_one_that_two_agree_on_when_a_third_differs() {
    for (writes, want) in [
        ([Some("A"), Some("B"), Some("C")], vec!["A", "B", "C"]),
        ([Some("A"), Some("A"), Some("C")], vec!["A", "A", "C"]),
        ([Some("A"), None, Some("A")], vec!["A", "A", "None"]),
    ] {
        let (mut stores, id) = replicas(vec![schema(), schema(), schema()]);
        for (store, value) in stores.iter_mut().zip(writes) {
            let change = Change::update(id);
            let change = match value {
                Some(value) => change.set("title", value),
                None => change.unset("title"),
            };
            store.put(change).unwrap();
        }
        let documents: Vec<_> = stores.iter().map(|store| store.snapshot(id)).collect();
        for store in &mut stores {
            for document in &documents {
                store.merge(id, document).unwrap().unwrap();
            }
        }
        let clash = only(&stores[0]);
        assert_eq!(values(&clash), want);
        assert_eq!(clash.kept, held(&stores[0], id, "title"));
        for store in &stores[1..] {
            assert_eq!(only(store), clash);
        }
    }
}

#[test]
fn a_clash_is_settled_with_either_value_a_new_one_or_none_in_one_revision_by_its_author() {
    for value in [Some("A"), Some("B"), Some("C"), None] {
        let (a, mut b, id, clash) = clashing();
        // Whoever settles it: here a third, who wrote neither side
        let (mut third, _) = store_by(Some(ada()));
        third.schema = a.schema.clone();
        third.merge(id, &a.snapshot(id)).unwrap().unwrap();
        let before = revisions(&third, id);
        let value = value.map(Scalar::from);
        third.settle(&clash.id, value.clone()).unwrap();
        b.merge(id, &third.snapshot(id)).unwrap().unwrap();
        for store in [&third, &b] {
            assert_eq!(listed(store), [], "{value:?}");
            assert_eq!(held(store, id, "title"), value);
            assert_eq!(revisions(store, id), before + 1, "{value:?}");
            let item = store.get(id).unwrap().unwrap();
            assert_eq!(item.last_updated_by(), Some(&ada()));
        }
    }
}

#[test]
fn a_clash_that_changed_is_settled_or_isnt_there_is_refused_and_nothing_is_written() {
    let (mut stores, id) = replicas(vec![schema(), schema(), schema()]);
    for (store, value) in stores.iter_mut().zip(["A", "B", "C"]) {
        title(store, id, value);
    }
    let [mut a, b, c] = <[Store; 3]>::try_from(stores).ok().unwrap();
    a.merge(id, &b.snapshot(id)).unwrap().unwrap();
    let seen = only(&a);
    // A third side arrived since
    a.merge(id, &c.snapshot(id)).unwrap().unwrap();
    let before = a.snapshot(id);
    let refused = |a: &mut Store, clash: &ClashId| a.settle(clash, Some("A".into())).unwrap_err();
    assert!(matches!(refused(&mut a, &seen.id), Error::ClashChanged(clash) if clash == seen.id));
    // Another field's, with the same sides
    let revisions = only(&a).sides;
    let elsewhere = ClashId::new(id, "status", &revisions);
    assert!(matches!(
        refused(&mut a, &elsewhere),
        Error::ClashChanged(_)
    ));
    // An item the store lacks
    let missing = ClashId::new(ItemId::generate(), "title", &revisions);
    assert!(matches!(refused(&mut a, &missing), Error::ItemNotFound(item) if item == missing.item));
    assert_eq!(a.snapshot(id), before);

    // Settled already, then deleted
    let now = only(&a);
    a.settle(&now.id, Some("A".into())).unwrap();
    assert!(matches!(refused(&mut a, &now.id), Error::ClashChanged(_)));
}

#[test]
fn a_clash_of_a_field_the_version_doesnt_know_is_listed_by_its_key_and_settled_where_its_known() {
    let newer = || schema().lens(Lens::new().add_field("task", "due", FieldType::Scalar, None));
    let (stores, id) = replicas(vec![newer(), newer(), schema()]);
    let [mut a, mut b, mut older] = <[Store; 3]>::try_from(stores).ok().unwrap();
    a.put(Change::update(id).set("due", "mon")).unwrap();
    b.put(Change::update(id).set("due", "tue")).unwrap();
    exchange(&mut a, &mut b, id);
    older.merge(id, &a.snapshot(id)).unwrap().unwrap();
    let clash = only(&older);
    assert_eq!(clash.field, "due");
    let refused = older.settle(&clash.id, Some("mon".into())).unwrap_err();
    assert!(matches!(refused, Error::UnknownField { field, .. } if field == "due"));
    a.settle(&clash.id, Some("mon".into())).unwrap();
    assert_eq!(listed(&a), []);
}

#[test]
fn a_renamed_fields_clash_has_its_name_at_each_version() {
    let renamed = schema().lens(Lens::new().rename_field("task", "title", "name"));
    let (stores, id) = replicas(vec![schema(), renamed]);
    let [mut a, mut b] = <[Store; 2]>::try_from(stores).ok().unwrap();
    title(&mut a, id, "A");
    b.put(Change::update(id).set("name", "B")).unwrap();
    exchange(&mut a, &mut b, id);
    let (old, new) = (only(&a), only(&b));
    assert_eq!((old.field.as_str(), new.field.as_str()), ("title", "name"));
    assert_eq!(old.sides, new.sides);
    b.settle(&new.id, Some("B".into())).unwrap();
    a.merge(id, &b.snapshot(id)).unwrap().unwrap();
    assert_eq!(listed(&a), []);
}

#[test]
fn a_converted_fields_clash_settled_at_the_newer_version_is_settled_at_the_older() {
    let table = |from: &str, to: &str| Mapping::Table(vec![(from.into(), to.into())]);
    let converted = || {
        schema().lens(Lens::new().convert_field(
            "task",
            "status",
            FieldType::Scalar,
            table("todo", "open"),
            table("open", "todo"),
        ))
    };
    for value in [Some("open"), Some("closed"), Some("new"), None] {
        let (stores, id) = replicas(vec![converted(), converted(), schema()]);
        let [mut a, mut b, mut older] = <[Store; 3]>::try_from(stores).ok().unwrap();
        a.put(Change::update(id).set("status", "open")).unwrap();
        b.put(Change::update(id).set("status", "closed")).unwrap();
        exchange(&mut a, &mut b, id);
        older.merge(id, &a.snapshot(id)).unwrap().unwrap();
        assert_eq!(values(&only(&a)), ["closed", "open"]);
        // The older version's own key clashes for it, beside the newer's, a field it doesn't know
        let of_older = listed(&older);
        assert_eq!(of_older.len(), 2);
        assert_eq!(of_older[0].field, "status");
        assert_eq!(values(&of_older[0]), ["closed", "todo"]);
        let clash = only(&a);
        a.settle(&clash.id, value.map(Scalar::from)).unwrap();
        older.merge(id, &a.snapshot(id)).unwrap().unwrap();
        assert_eq!(listed(&a), [], "{value:?}");
        assert_eq!(listed(&older), [], "{value:?}");
        let older_value = value.map(|value| if value == "open" { "todo" } else { value });
        assert_eq!(held(&older, id, "status"), older_value.map(Scalar::from));
    }
    // A field that isn't a scalar any more has none
    let listing = schema().lens(Lens::new().convert_field(
        "task",
        "status",
        FieldType::List,
        Mapping::Wrap,
        Mapping::Head,
    ));
    let (stores, id) = replicas(vec![schema(), schema(), listing]);
    let [mut a, mut b, mut newer] = <[Store; 3]>::try_from(stores).ok().unwrap();
    a.put(Change::update(id).set("status", "x")).unwrap();
    b.put(Change::update(id).set("status", "y")).unwrap();
    exchange(&mut a, &mut b, id);
    newer.merge(id, &a.snapshot(id)).unwrap().unwrap();
    assert_eq!(listed(&a).len(), 1);
    assert_eq!(listed(&newer), []);
}

#[test]
fn a_rule_added_later_settles_a_clash_the_next_time_its_item_is_pulled() {
    let (mut a, _, id, _) = clashing();
    let ruled = Schema::new().kind("task", kind().resolve("title", "values[0]"));
    let mut transport = MemoryTransport::default();
    a.sync(&mut transport).unwrap();
    let mut with_rule = Store::in_memory(ruled).unwrap();
    let report = with_rule.sync(&mut transport).unwrap();
    // Settled in the sync that pulled it, which pushes the settlement
    assert_eq!((report.clashes, report.pushed), (vec![], vec![id]));
    assert_eq!(held(&with_rule, id, "title"), Some("A".into()));
    let report = a.sync(&mut transport).unwrap();
    assert_eq!((report.clashes, listed(&a)), (vec![], vec![]));
}

#[test]
fn a_store_that_settles_by_no_rule_lists_a_clash_its_schema_has_a_rule_for() {
    let (a, _, id, clash) = clashing();
    let ruled = Schema::new().kind("task", kind().resolve("title", "values[0]"));
    let mut past = Store::in_memory(ruled).unwrap().without_rules();
    past.merge(id, &a.snapshot(id)).unwrap().unwrap();
    assert_eq!(listed(&past), [clash]);
    assert_eq!(revisions(&past, id), revisions(&a, id));
}

#[test]
fn a_deleted_items_clashes_are_hidden_until_it_is_restored() {
    let (mut a, _, id, clash) = clashing();
    a.put(Change::update(id).delete()).unwrap();
    assert_eq!(listed(&a), []);
    let refused = a.settle(&clash.id, Some("A".into()));
    assert!(matches!(refused, Err(Error::ClashChanged(_))));
    // Merged while deleted, a clash isn't reported
    let mut third = Store::in_memory(schema()).unwrap();
    assert_eq!(third.merge(id, &a.snapshot(id)).unwrap().unwrap(), []);
    a.put(Change::update(id).restore()).unwrap();
    assert_eq!(listed(&a), [clash]);
}

/// Everything is past the history limit, and nothing past the clashes' own.
fn trimming() -> SyncLimits {
    SyncLimits {
        history_bytes: 0,
        ..SyncLimits::default()
    }
}

/// Clashes in an item every replica holds as `a` does, so a trim could go as far as its last change.
fn trimmed(limits: SyncLimits, settle: bool) -> (Store, bool) {
    let (mut a, _, id, clash) = clashing();
    if settle {
        a.settle(&clash.id, Some("A".into())).unwrap();
    }
    a.put(Change::update(id).set("status", "done")).unwrap();
    let doc = LoroDoc::new();
    doc.import(&a.snapshot(id)).unwrap();
    let mut transport = MemoryTransport::default();
    transport.floors.insert(id, Version(doc.oplog_vv()));
    a.sync_with(&mut transport, limits).unwrap();
    let doc = LoroDoc::new();
    doc.import(&a.snapshot(id)).unwrap();
    let whole = doc.shallow_since_frontiers() == doc.oplog_frontiers();
    // What it pushed lists the same
    let mut other = Store::in_memory(schema()).unwrap();
    other.sync(&mut transport).unwrap();
    assert_eq!(listed(&other), listed(&a));
    (a, whole)
}

#[test]
fn a_trim_keeps_an_unsettled_clash_unless_the_document_is_too_large_to_wait() {
    let (a, whole) = trimmed(trimming(), false);
    assert_eq!((listed(&a).len(), whole), (1, false));
    let (a, whole) = trimmed(trimming(), true);
    assert_eq!((listed(&a).len(), whole), (0, true));
    // Past the clashes' own limit it goes all the way, and the clash with it: said in the feed as any change of them
    let too_large = SyncLimits {
        clash_history_bytes: 0,
        ..trimming()
    };
    let (a, whole) = trimmed(too_large, false);
    assert_eq!((listed(&a).len(), whole), (0, true));
    let logged = a.storage.log_after(0).unwrap();
    assert!(logged.last().unwrap().clashes_changed);
}

#[test]
fn a_clash_outlives_the_change_log_and_an_index_rebuild() {
    let (a, _, _, clash) = clashing();
    a.conn().execute("DELETE FROM change_log", []).unwrap();
    assert_eq!(only(&a), clash);
    a.conn()
        .execute_batch("DELETE FROM clash_sides; DELETE FROM clash_index; DELETE FROM index_meta;")
        .unwrap();
    assert_eq!(listed(&a), []);
    let tx = Transaction::new_unchecked(a.conn(), TransactionBehavior::Immediate).unwrap();
    documents::ensure_index(&tx, &a.schema).unwrap();
    tx.commit().unwrap();
    assert_eq!(listed(&a), [clash]);
}

#[test]
fn clashes_are_listed_by_item_then_field_a_page_at_a_time() {
    let (mut a, mut b) = (
        Store::in_memory(schema()).unwrap(),
        Store::in_memory(schema()).unwrap(),
    );
    let ids: Vec<ItemId> = ["task", "note", "task"]
        .into_iter()
        .map(|kind| {
            let id = a.put(Change::create(kind).set("title", "T")).unwrap();
            b.merge(id, &a.snapshot(id)).unwrap().unwrap();
            for (store, value) in [(&mut a, "A"), (&mut b, "B")] {
                store
                    .put(Change::update(id).set("title", value).set("status", value))
                    .unwrap();
            }
            a.merge(id, &b.snapshot(id)).unwrap().unwrap();
            id
        })
        .collect();
    let mut sorted = ids.clone();
    sorted.sort();
    let all: Vec<(ItemId, &str)> = sorted
        .iter()
        .flat_map(|id| [(*id, "status"), (*id, "title")])
        .collect();
    let names = |clashes: &[Clash]| -> Vec<(ItemId, String)> {
        clashes.iter().map(|c| (c.item, c.field.clone())).collect()
    };
    let want = |keep: &dyn Fn(ItemId) -> bool| -> Vec<(ItemId, String)> {
        all.iter()
            .filter(|(id, _)| keep(*id))
            .map(|(id, field)| (*id, (*field).to_owned()))
            .collect()
    };
    for size in 1..=7 {
        let query = ClashQuery::new().limit(size);
        let mut page = a.clashes(&query).unwrap();
        let mut read = page.entries.clone();
        while let Some(next) = page.next {
            assert_eq!(page.entries.len(), size as usize);
            page = a.clashes(&query.clone().after(next)).unwrap();
            read.extend(page.entries.clone());
        }
        assert_eq!(names(&read), want(&|_| true), "{size}");
    }
    let of = |query: ClashQuery| names(&a.clashes(&query).unwrap().entries);
    assert_eq!(of(ClashQuery::new().kind("task")), want(&|id| id != ids[1]));
    assert_eq!(of(ClashQuery::new().item(ids[1])), want(&|id| id == ids[1]));
    assert_eq!(of(ClashQuery::new().item(ids[1]).kind("task")), []);
    assert_eq!(of(ClashQuery::new().item(ItemId::generate())), []);

    // Settled between two pages: the next goes on after it all the same
    let first = a.clashes(&ClashQuery::new().limit(1)).unwrap();
    a.settle(&first.entries[0].id, None).unwrap();
    let rest = a
        .clashes(&ClashQuery::new().after(first.next.unwrap()))
        .unwrap();
    assert_eq!(names(&rest.entries), want(&|_| true)[1..]);

    let zero = a.clashes(&ClashQuery::new().limit(0));
    assert!(matches!(zero, Err(Error::InvalidArgument(_))));
    let elsewhere = Position::new(crate::Order::Id, None, ids[0]);
    let refused = a.clashes(&ClashQuery::new().after(elsewhere));
    assert!(
        matches!(refused, Err(Error::InvalidArgument(why)) if why.ends_with("can't continue a list of clashes"))
    );
}

#[test]
fn a_clash_of_values_that_never_equal_themselves_is_one_clash_and_changes_once() {
    let (mut a, mut b, id) = pair();
    a.put(Change::update(id).set("title", f64::NAN)).unwrap();
    title(&mut b, id, "B");
    exchange(&mut a, &mut b, id);
    assert_eq!(listed(&a).len(), 1);
    // The same document again, then a write of another field: neither changes it
    a.merge(id, &b.snapshot(id)).unwrap().unwrap();
    a.put(Change::update(id).set("status", "done")).unwrap();
    let changed: Vec<bool> = a
        .storage
        .log_after(0)
        .unwrap()
        .iter()
        .map(|row| row.clashes_changed)
        .collect();
    assert_eq!(changed.iter().filter(|changed| **changed).count(), 1);
    assert_eq!(changed.last(), Some(&false));
}

#[test]
fn a_side_names_its_revision_its_author_and_its_time() {
    let (mut a, clock) = store_by(Some(ada()));
    let id = a.put(Change::create("task").set("title", "T")).unwrap();
    let mut b = Store::in_memory(schema()).unwrap();
    b.merge(id, &a.snapshot(id)).unwrap().unwrap();
    clock.advance(std::time::Duration::from_secs(1));
    title(&mut a, id, "A");
    title(&mut b, id, "B");
    b.merge(id, &a.snapshot(id)).unwrap().unwrap();
    let clash = only(&b);
    let side = clash
        .sides
        .iter()
        .find(|side| side.value == Some("A".into()))
        .unwrap();
    let last = a
        .history(id, &HistoryQuery::new())
        .unwrap()
        .unwrap()
        .revisions
        .entries
        .pop()
        .unwrap();
    let want = ClashSide {
        value: Some("A".into()),
        revision: last.id,
        author: Some(ada()),
        time: last.time,
    };
    assert_eq!(side, &want);
    assert!(want.time.is_some());
}
