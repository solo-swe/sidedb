use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use loro::LoroDoc;
use rusqlite::Connection;

use super::lowest_stamp;
use crate::derive::{DerivedData, Neighbor};
use crate::history::stamped;
use crate::{
    Change, Error, FieldType, Hook, Item, ItemId, Kind, KindSchema, LinkId, Query, Scalar, Schema,
    Store, Value,
};

/// A migration step, as the fake hook runs it
type Step = fn(&Item, u32) -> Option<Change>;

/// A kind's version, and its floor when one is set
type VersionAndFloor = (u32, Option<u32>);

/// The hook: runs `step` and counts its calls
struct Steps {
    step: Step,
    calls: Arc<AtomicUsize>,
}

impl fmt::Debug for Steps {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Steps")
    }
}

impl Hook for Steps {
    fn version(&self) -> &'static str {
        "1"
    }

    fn derive(&self, _: &Item, _: &[Neighbor]) -> DerivedData {
        DerivedData::new()
    }

    fn migrate(&self, item: &Item, to: u32) -> Option<Change> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        (self.step)(item, to)
    }
}

/// An ID no store holds, for steps that write to another item or link to one
const ELSEWHERE: &str = "0190f0e0-0000-7000-8000-000000000001";

fn elsewhere() -> ItemId {
    ELSEWHERE.parse().unwrap()
}

/// The task kind at `version`, writable from `floor` (`None`: not set)
fn task(version: u32, floor: Option<u32>) -> KindSchema {
    let kind = KindSchema::new()
        .field("title", FieldType::Scalar)
        .field("owner", FieldType::Scalar)
        .field("assignee", FieldType::Scalar)
        .field("status", FieldType::Scalar)
        .field("description", FieldType::Text)
        .field("notes", FieldType::List)
        .field("votes", FieldType::Counter)
        .index("status")
        .link("assigned", Vec::<Kind>::new())
        .version(version);
    match floor {
        Some(floor) => kind.writable_from(floor),
        None => kind,
    }
}

/// The application before the migration: tasks at version 1, no hook
fn old() -> Schema {
    Schema::new().kind("task", task(1, None))
}

/// The application at `version`, writable from `floor`, migrating with `step`; and the count of its steps' calls
fn new(version: u32, floor: Option<u32>, step: Step) -> (Schema, Arc<AtomicUsize>) {
    let calls = Arc::new(AtomicUsize::new(0));
    let schema = Schema::new()
        .kind("task", task(version, floor))
        .hook(Steps {
            step,
            calls: Arc::clone(&calls),
        });
    (schema, calls)
}

fn calls(count: &AtomicUsize) -> usize {
    count.load(Ordering::SeqCst)
}

fn scalar_of(item: &Item, field: &str) -> Option<Scalar> {
    match item.field(field) {
        Some(Value::Scalar(scalar)) => Some(scalar.clone()),
        _ => None,
    }
}

/// Step 2: `owner` becomes `assignee`, while anything is still in `owner`
fn owner_to_assignee(item: &Item, to: u32) -> Option<Change> {
    if to != 2 {
        return None;
    }
    let owner = scalar_of(item, "owner")?;
    Some(
        Change::update(item.id())
            .unset("owner")
            .set("assignee", owner)
            .message("owner becomes assignee"),
    )
}

/// Step 2 as above; step 3 records in `status` who the task is assigned to, read from step 2's result
fn two_steps(item: &Item, to: u32) -> Option<Change> {
    if to == 3 {
        let Some(Scalar::String(assignee)) = scalar_of(item, "assignee") else {
            return None;
        };
        return Some(Change::update(item.id()).set("status", format!("assigned to {assignee}")));
    }
    owner_to_assignee(item, to)
}

fn no_step(_: &Item, _: u32) -> Option<Change> {
    None
}

#[allow(clippy::unnecessary_wraps, reason = "a `Step`")]
fn unknown_field(item: &Item, _: u32) -> Option<Change> {
    Some(Change::update(item.id()).set("nope", 1))
}

fn tempdir() -> PathBuf {
    let dir = std::env::temp_dir().join(format!("sidedb-test-{}", ItemId::generate()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn field(store: &Store, id: ItemId, name: &str) -> Option<Scalar> {
    scalar_of(&store.get(id).unwrap().unwrap(), name)
}

fn versions(store: &Store, id: ItemId) -> (u32, u32) {
    let item = store.get(id).unwrap().unwrap();
    (item.schema_version(), item.writable_from())
}

/// Each commit's version and message, oldest first
fn commits(store: &Store, id: ItemId) -> Vec<(u32, Option<String>)> {
    store
        .history(id)
        .unwrap()
        .unwrap()
        .commits
        .into_iter()
        .map(|c| (c.schema_version, c.message))
        .collect()
}

fn index_versions(path: &Path) -> Vec<i64> {
    let conn = Connection::open(path).unwrap();
    let mut statement = conn
        .prepare("SELECT version FROM item_index ORDER BY id")
        .unwrap();
    statement
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
}

/// A store file at `path` with one task the old application wrote, owned by `owner`
fn old_task(path: &Path, owner: &str) -> ItemId {
    let mut store = Store::open(path, old()).unwrap();
    store
        .put(
            Change::create("task")
                .set("title", "T")
                .set("owner", owner)
                .message("add"),
        )
        .unwrap()
}

fn memory(schema: Schema) -> Store {
    Store::in_memory(schema).unwrap()
}

/// A store with no items of its own that has merged `from`'s item `id`
fn replica_of(from: &Store, id: ItemId, schema: Schema) -> Store {
    let mut replica = memory(schema);
    replica.merge(id, &from.snapshot(id)).unwrap().unwrap();
    replica
}

#[test]
fn a_store_with_nothing_below_its_version_runs_no_step() {
    let dir = tempdir();
    // A kind at version 0 has nothing to migrate to; and an item at its kind's version, nothing to migrate
    for version in [0, 1] {
        let path = dir.join(format!("{version}.sqlite"));
        let id = {
            let (schema, _) = new(version, None, owner_to_assignee);
            let mut store = Store::open(&path, schema).unwrap();
            store
                .put(Change::create("task").set("owner", "ada"))
                .unwrap()
        };
        let (schema, count) = new(version, None, owner_to_assignee);
        let store = Store::open(&path, schema).unwrap();
        assert_eq!(calls(&count), 0, "version {version}");
        assert_eq!(commits(&store, id).len(), 1);
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn an_open_migrates_an_old_item_in_one_commit_and_the_next_open_does_nothing() {
    let dir = tempdir();
    let path = dir.join("items.sqlite");
    let id = old_task(&path, "ada");
    let (schema, count) = new(2, None, owner_to_assignee);
    let store = Store::open(&path, schema).unwrap();
    assert_eq!(calls(&count), 1);
    assert_eq!(field(&store, id, "assignee"), Some("ada".into()));
    assert_eq!(field(&store, id, "owner"), None);
    assert_eq!(versions(&store, id), (2, 2));
    assert_eq!(
        commits(&store, id),
        [
            (1, Some("add".to_owned())),
            (2, Some("owner becomes assignee".to_owned()))
        ]
    );
    let last = store.history(id).unwrap().unwrap().commits.pop().unwrap();
    assert_eq!(
        last.peer, store.peer,
        "the migration is this replica's commit"
    );
    drop(store);
    assert_eq!(index_versions(&path), [2]);
    let (schema, count) = new(2, None, owner_to_assignee);
    let store = Store::open(&path, schema).unwrap();
    assert_eq!(calls(&count), 0);
    assert_eq!(commits(&store, id).len(), 2);
    drop(store);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn steps_run_in_order_each_reading_the_last_ones_result() {
    let dir = tempdir();
    let path = dir.join("items.sqlite");
    let id = old_task(&path, "ada");
    let (schema, count) = new(3, None, two_steps);
    let store = Store::open(&path, schema).unwrap();
    assert_eq!(calls(&count), 2);
    assert_eq!(field(&store, id, "status"), Some("assigned to ada".into()));
    assert_eq!(versions(&store, id), (3, 3));
    // One commit, stamped with the version it reached, with the last message a step gave
    assert_eq!(
        commits(&store, id).pop(),
        Some((3, Some("owner becomes assignee".to_owned())))
    );
    drop(store);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn an_item_no_step_changes_still_gets_its_versions_recorded() {
    let dir = tempdir();
    // (the new version, its floor; the item's version and floor after)
    let cases: [(VersionAndFloor, (u32, u32)); 3] = [
        ((2, None), (2, 2)),
        ((3, None), (3, 3)),
        ((3, Some(2)), (3, 2)),
    ];
    for (n, ((version, floor), want)) in cases.into_iter().enumerate() {
        let path = dir.join(format!("{n}.sqlite"));
        let id = old_task(&path, "ada");
        let (schema, count) = new(version, floor, no_step);
        let store = Store::open(&path, schema).unwrap();
        assert_eq!(calls(&count), usize::try_from(version - 1).unwrap());
        assert_eq!(versions(&store, id), want, "{version} {floor:?}");
        assert_eq!(field(&store, id, "owner"), Some("ada".into()));
        assert_eq!(
            commits(&store, id).pop(),
            Some((version, Some(format!("migrate task to {version}"))))
        );
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_hook_without_steps_and_a_schema_without_a_hook_record_the_versions() {
    /// A hook that derives and has no steps: `Hook::migrate`'s default
    #[derive(Debug)]
    struct DeriveOnly;

    impl Hook for DeriveOnly {
        fn version(&self) -> &'static str {
            "1"
        }

        fn derive(&self, _: &Item, _: &[Neighbor]) -> DerivedData {
            DerivedData::new()
        }
    }

    let old_store = {
        let mut store = memory(old());
        store
            .put(Change::create("task").set("owner", "ada"))
            .unwrap();
        store
    };
    let id = old_store.query(&Query::kind("task")).unwrap()[0];
    for schema in [
        Schema::new().kind("task", task(2, None)).hook(DeriveOnly),
        Schema::new().kind("task", task(2, None)),
    ] {
        let store = replica_of(&old_store, id, schema);
        assert_eq!(versions(&store, id), (2, 2));
        assert_eq!(field(&store, id, "owner"), Some("ada".into()));
        assert_eq!(
            commits(&store, id).pop(),
            Some((2, Some("migrate task to 2".to_owned())))
        );
    }
}

#[test]
fn a_step_the_schema_refuses_fails_the_open_and_leaves_the_item_as_it_was() {
    let dir = tempdir();
    let path = dir.join("items.sqlite");
    let id = old_task(&path, "ada");
    let (schema, _) = new(2, None, unknown_field);
    let error = Store::open(&path, schema).unwrap_err();
    assert!(
        matches!(
            &error,
            Error::MigrationStep { item, kind, step: 2, cause }
                if *item == id && kind.as_str() == "task"
                    && matches!(**cause, Error::UnknownField { .. })
        ),
        "{error:?}"
    );
    let Error::MigrationStep { cause, .. } = &error else {
        unreachable!()
    };
    assert_eq!(
        error.to_string(),
        format!("migrating item {id}, a task, to version 2: {cause}")
    );
    let store = Store::open(&path, old()).unwrap();
    assert_eq!(versions(&store, id), (1, 1));
    assert_eq!(field(&store, id, "owner"), Some("ada".into()));
    assert_eq!(commits(&store, id).len(), 1);
    drop(store);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_step_may_write_only_scalars_links_and_the_tombstone_of_its_own_item() {
    let refused: [(Step, String); 7] = [
        (
            |item, _| Some(Change::update(item.id()).set_text("description", "x")),
            "text field description".to_owned(),
        ),
        (
            |item, _| Some(Change::update(item.id()).insert_text("description", 0, "x")),
            "text field description".to_owned(),
        ),
        (
            |item, _| Some(Change::update(item.id()).delete_text("description", 0, 1)),
            "text field description".to_owned(),
        ),
        (
            |item, _| Some(Change::update(item.id()).push("notes", "x")),
            "list field notes".to_owned(),
        ),
        (
            |item, _| Some(Change::update(item.id()).increment("votes", 1.0)),
            "counter field votes".to_owned(),
        ),
        (
            |_, _| Some(Change::update(elsewhere()).set("title", "x")),
            format!("another item, {ELSEWHERE}"),
        ),
        (|_, _| Some(Change::create("task")), "a new task".to_owned()),
    ];
    let old_store = {
        let mut store = memory(old());
        store
            .put(Change::create("task").set_text("description", "d"))
            .unwrap();
        store
    };
    let id = old_store.query(&Query::kind("task")).unwrap()[0];
    for (step, write) in refused {
        let (schema, _) = new(2, None, step);
        let mut store = memory(schema);
        // In a merge the item is refused, and the sync goes on (design §3.5)
        let refusal = store
            .merge(id, &old_store.snapshot(id))
            .unwrap()
            .unwrap_err();
        assert_eq!(
            refusal,
            crate::Refusal::Migration {
                step: 2,
                error: format!("a step may not write {write}")
            }
        );
        assert_eq!(
            refusal.to_string(),
            format!("the migration to version 2 failed: a step may not write {write}")
        );
        assert!(store.get(id).unwrap().is_none(), "nothing written");
    }
    // What a step may write
    let allowed: [Step; 4] = [
        |item, _| Some(Change::update(item.id()).set("title", "x").unset("owner")),
        |item, _| Some(Change::update(item.id()).link("assigned", elsewhere())),
        |item, _| Some(Change::update(item.id()).delete()),
        |item, _| Some(Change::update(item.id()).restore()),
    ];
    for step in allowed {
        let (schema, _) = new(2, None, step);
        let store = replica_of(&old_store, id, schema);
        assert_eq!(versions(&store, id), (2, 2));
    }
}

#[test]
fn a_failure_in_a_later_batch_keeps_the_batches_before_it_and_a_fixed_hook_finishes() {
    fn fail_one(item: &Item, _: u32) -> Option<Change> {
        if scalar_of(item, "title") == Some("fail".into()) {
            return unknown_field(item, 2);
        }
        Some(Change::update(item.id()).set("status", "migrated"))
    }
    let dir = tempdir();
    let path = dir.join("items.sqlite");
    let mut ids = {
        let mut store = Store::open(&path, old()).unwrap();
        store
            .put_all((0..=super::BATCH).map(|_| Change::create("task").set("title", "T")))
            .unwrap()
    };
    ids.sort();
    // The last item by ID is in the second batch
    let last = *ids.last().unwrap();
    {
        let mut store = Store::open(&path, old()).unwrap();
        store
            .put(Change::update(last).set("title", "fail"))
            .unwrap();
    }
    let (schema, _) = new(2, None, fail_one);
    assert!(matches!(
        Store::open(&path, schema),
        Err(Error::MigrationStep { item, .. }) if item == last
    ));
    let migrated = index_versions(&path);
    assert_eq!(migrated.iter().filter(|v| **v == 2).count(), super::BATCH);
    assert_eq!(migrated.last(), Some(&1));
    // The application, fixed, migrates the rest: the item that failed, and none twice
    let (schema, count) = new(2, None, no_step);
    let store = Store::open(&path, schema).unwrap();
    assert_eq!(calls(&count), 1);
    assert_eq!(versions(&store, last), (2, 2));
    assert_eq!(field(&store, ids[0], "status"), Some("migrated".into()));
    drop(store);
    assert!(index_versions(&path).iter().all(|v| *v == 2));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_deleted_item_is_migrated_too() {
    let dir = tempdir();
    let path = dir.join("items.sqlite");
    let id = old_task(&path, "ada");
    {
        let mut store = Store::open(&path, old()).unwrap();
        store.put(Change::update(id).delete()).unwrap();
    }
    let (schema, count) = new(2, None, owner_to_assignee);
    let store = Store::open(&path, schema).unwrap();
    assert_eq!(calls(&count), 1);
    let item = store.get(id).unwrap().unwrap();
    assert!(item.is_deleted());
    assert_eq!(scalar_of(&item, "assignee"), Some("ada".into()));
    assert_eq!(versions(&store, id), (2, 2));
    drop(store);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_store_a_later_loro_wrote_is_not_migrated() {
    let dir = tempdir();
    let path = dir.join("items.sqlite");
    let id = old_task(&path, "ada");
    Connection::open(&path)
        .unwrap()
        .execute("UPDATE meta SET value = '99.0.0' WHERE key = 'loro'", [])
        .unwrap();
    let (schema, count) = new(2, None, owner_to_assignee);
    let store = Store::open(&path, schema).unwrap();
    assert_eq!(calls(&count), 0);
    assert_eq!(versions(&store, id), (1, 1));
    drop(store);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_merge_migrates_an_old_item_it_brings_as_this_replicas_commit() {
    let mut old_store = memory(old());
    let id = old_store
        .put(Change::create("task").set("owner", "ada"))
        .unwrap();
    let (schema, count) = new(2, None, owner_to_assignee);
    let new_store = replica_of(&old_store, id, schema);
    assert_eq!(calls(&count), 1);
    assert_eq!(field(&new_store, id, "assignee"), Some("ada".into()));
    assert_eq!(versions(&new_store, id), (2, 2));
    let last = new_store
        .history(id)
        .unwrap()
        .unwrap()
        .commits
        .pop()
        .unwrap();
    assert_eq!((last.peer, last.schema_version), (new_store.peer, 2));
    assert_eq!(new_store.query(&Query::kind("task")).unwrap(), [id]);
    // It's in the document the next sync sends: the old application reads it, and may no longer write it
    old_store
        .merge(id, &new_store.snapshot(id))
        .unwrap()
        .unwrap();
    assert_eq!(versions(&old_store, id), (2, 2));
    assert!(matches!(
        old_store.put(Change::update(id).set("title", "x")),
        Err(Error::NewerItem { .. })
    ));
}

#[test]
fn a_merge_leaves_an_item_at_or_above_its_kinds_version_alone() {
    for version in [2, 3] {
        let (schema, _) = new(version, None, no_step);
        let mut writer = memory(schema);
        let id = writer
            .put(Change::create("task").set("owner", "ada"))
            .unwrap();
        let (schema, count) = new(2, None, owner_to_assignee);
        let reader = replica_of(&writer, id, schema);
        assert_eq!(calls(&count), 0, "version {version}");
        assert_eq!(versions(&reader, id), (version, version));
        assert_eq!(field(&reader, id, "owner"), Some("ada".into()));
        assert_eq!(commits(&reader, id).len(), 1);
    }
}

#[test]
fn a_migration_failing_in_a_merge_refuses_the_item_and_writes_nothing() {
    let mut old_store = memory(old());
    let id = old_store.put(Change::create("task")).unwrap();
    let (schema, _) = new(2, None, unknown_field);
    let mut store = memory(schema);
    assert!(matches!(
        store.merge(id, &old_store.snapshot(id)),
        Ok(Err(crate::Refusal::Migration { step: 2, error })) if error.contains("has no field")
    ));
    assert!(store.get(id).unwrap().is_none());
    assert_eq!(
        store.query(&Query::kind("task")).unwrap(),
        Vec::<ItemId>::new()
    );
}

#[test]
fn an_older_writers_edit_is_migrated_again_when_it_arrives() {
    // Version 2 is writable from 1: the old application goes on writing `owner`
    let mut old_store = memory(old());
    let id = old_store
        .put(Change::create("task").set("owner", "ada"))
        .unwrap();
    let (schema, count) = new(2, Some(1), owner_to_assignee);
    let mut new_store = replica_of(&old_store, id, schema);
    assert_eq!(field(&new_store, id, "assignee"), Some("ada".into()));
    // Concurrent with the migration: the old application, not having it yet, writes the old shape. Two writes before
    // it give its `owner` a later Lamport time than the migration's unset, so it wins on every peer ID
    old_store.put(Change::update(id).set("title", "x")).unwrap();
    old_store
        .put(Change::update(id).set("status", "y"))
        .unwrap();
    old_store
        .put(Change::update(id).set("owner", "bob"))
        .unwrap();
    let writes = new_store
        .merge(id, &old_store.snapshot(id))
        .unwrap()
        .unwrap();
    // The migration unset `owner` and the edit set it: reported, with the value the step left
    let reported: Vec<_> = writes
        .iter()
        .map(|w| {
            (
                w.field.as_str(),
                w.ours.clone(),
                w.theirs.clone(),
                w.kept.clone(),
            )
        })
        .collect();
    assert_eq!(reported, [("owner", None, Some("bob".into()), None)]);
    assert_eq!(field(&new_store, id, "assignee"), Some("bob".into()));
    assert_eq!(field(&new_store, id, "owner"), None);
    // After the migration: the old application has the migrated item, at version 2, and writes the old shape again
    old_store
        .merge(id, &new_store.snapshot(id))
        .unwrap()
        .unwrap();
    assert_eq!(versions(&old_store, id), (2, 1));
    old_store
        .put(Change::update(id).set("owner", "carol"))
        .unwrap();
    let before = calls(&count);
    new_store
        .merge(id, &old_store.snapshot(id))
        .unwrap()
        .unwrap();
    assert_eq!(
        calls(&count),
        before + 1,
        "step 2 again, from the edit's version"
    );
    assert_eq!(field(&new_store, id, "assignee"), Some("carol".into()));
    assert_eq!(field(&new_store, id, "owner"), None);
    assert_eq!(versions(&new_store, id), (2, 1));
    // A merge that brings only commits at the item's version runs no step
    let before = calls(&count);
    let (schema, _) = new(2, Some(1), owner_to_assignee);
    let mut third = replica_of(&new_store, id, schema);
    third.put(Change::update(id).set("title", "x")).unwrap();
    new_store.merge(id, &third.snapshot(id)).unwrap().unwrap();
    assert_eq!(calls(&count), before);
}

#[test]
fn two_replicas_migrating_one_item_converge_with_no_concurrent_write() {
    fn assign_and_link(item: &Item, to: u32) -> Option<Change> {
        let change = owner_to_assignee(item, to)?;
        Some(change.link("assigned", elsewhere()))
    }
    let mut old_store = memory(old());
    let id = old_store
        .put(Change::create("task").set("owner", "ada"))
        .unwrap();
    let (schema, _) = new(2, None, assign_and_link);
    let mut a = replica_of(&old_store, id, schema);
    let (schema, _) = new(2, None, assign_and_link);
    let mut b = replica_of(&old_store, id, schema);
    let (from_a, from_b) = (a.snapshot(id), b.snapshot(id));
    assert_eq!(a.merge(id, &from_b).unwrap().unwrap(), []);
    assert_eq!(b.merge(id, &from_a).unwrap().unwrap(), []);
    let (item_a, item_b) = (a.get(id).unwrap().unwrap(), b.get(id).unwrap().unwrap());
    assert_eq!(item_a, item_b);
    let links: Vec<LinkId> = item_a.links().map(|(link, _)| link).collect();
    assert_eq!(
        links,
        [LinkId::of_migration(id, "assigned", elsewhere(), 2)]
    );
    assert_eq!(scalar_of(&item_a, "assignee"), Some("ada".into()));
}

#[test]
fn equal_concurrent_writes_are_agreement_and_different_ones_are_reported() {
    let mut a = memory(old());
    let id = a.put(Change::create("task")).unwrap();
    let mut b = replica_of(&a, id, old());
    a.put(Change::update(id).set("status", "done")).unwrap();
    b.put(Change::update(id).set("status", "done")).unwrap();
    assert_eq!(a.merge(id, &b.snapshot(id)).unwrap().unwrap(), []);
    b.merge(id, &a.snapshot(id)).unwrap().unwrap();
    a.put(Change::update(id).set("status", "todo")).unwrap();
    b.put(Change::update(id).set("status", "wontfix")).unwrap();
    let writes = a.merge(id, &b.snapshot(id)).unwrap().unwrap();
    assert_eq!(writes.len(), 1);
    assert_eq!(writes[0].field, "status");
    assert_eq!(writes[0].ours, Some("todo".into()));
    assert_eq!(writes[0].theirs, Some("wontfix".into()));
}

// An older application writing in the same file (design §2.6, SDB-37): no merge sees its write, so the newer
// application's next open runs the steps again from the version that wrote it

/// Step 2: `assignee` follows `owner`, which it copies (expand: version 1 may still be writing `owner`)
fn copy_owner(item: &Item, to: u32) -> Option<Change> {
    let owner = scalar_of(item, "owner")?;
    (to == 2 && scalar_of(item, "assignee").as_ref() != Some(&owner))
        .then(|| Change::update(item.id()).set("assignee", owner))
}

/// Steps 2 and 3 called on every item: they write nothing, so only their calls count
#[allow(clippy::unnecessary_wraps, reason = "a `Step`")]
fn counted(_: &Item, _: u32) -> Option<Change> {
    None
}

/// The task's owner, written by an application at `version`, writable from `floor`, with no steps
fn write_owner(path: &Path, id: ItemId, version: u32, floor: Option<u32>, owner: &str) {
    let (schema, _) = new(version, floor, no_step);
    let mut store = Store::open(path, schema).unwrap();
    store.put(Change::update(id).set("owner", owner)).unwrap();
}

fn marks(path: &Path) -> Vec<(String, i64)> {
    let conn = Connection::open(path).unwrap();
    let mut statement = conn
        .prepare("SELECT item, from_version FROM remigrate ORDER BY item")
        .unwrap();
    statement
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
}

#[test]
fn an_older_apps_write_in_the_same_file_is_migrated_again_at_the_next_open() {
    let dir = tempdir();
    let path = dir.join("items.sqlite");
    let id = old_task(&path, "ada");
    let (schema, count) = new(2, Some(1), copy_owner);
    drop(Store::open(&path, schema).unwrap());
    assert_eq!(calls(&count), 1);

    write_owner(&path, id, 1, None, "bob");
    assert_eq!(marks(&path), [(id.to_string(), 1)]);
    // Opened to read: nothing migrated, the mark kept
    drop(Store::open_read_only(&path).unwrap());
    assert_eq!(marks(&path).len(), 1);

    let (schema, count) = new(2, Some(1), copy_owner);
    let store = Store::open(&path, schema).unwrap();
    assert_eq!(calls(&count), 1);
    assert_eq!(field(&store, id, "assignee"), Some("bob".into()));
    assert_eq!(field(&store, id, "owner"), Some("bob".into()));
    let last = commits(&store, id).pop().unwrap();
    assert_eq!(last, (2, Some("migrate task to 2".to_owned())));
    drop(store);
    assert_eq!(marks(&path), []);

    // Done: the next open calls nothing
    let (schema, count) = new(2, Some(1), copy_owner);
    drop(Store::open(&path, schema).unwrap());
    assert_eq!(calls(&count), 0);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_write_at_the_items_version_marks_nothing() {
    let dir = tempdir();
    let path = dir.join("items.sqlite");
    let id = old_task(&path, "ada");
    let (schema, _) = new(2, Some(1), copy_owner);
    drop(Store::open(&path, schema).unwrap());
    write_owner(&path, id, 2, Some(1), "bob");
    assert_eq!(marks(&path), []);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn the_lowest_older_version_is_kept_and_the_steps_run_from_it() {
    let dir = tempdir();
    let path = dir.join("items.sqlite");
    let id = old_task(&path, "ada");
    let (schema, _) = new(3, Some(1), counted);
    drop(Store::open(&path, schema).unwrap());
    write_owner(&path, id, 2, Some(1), "bob");
    assert_eq!(marks(&path), [(id.to_string(), 2)]);
    write_owner(&path, id, 1, None, "cy");
    write_owner(&path, id, 2, Some(1), "di");
    assert_eq!(marks(&path), [(id.to_string(), 1)]);

    let (schema, count) = new(3, Some(1), counted);
    drop(Store::open(&path, schema).unwrap());
    assert_eq!(calls(&count), 2, "steps 2 and 3");
    assert_eq!(marks(&path), []);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_mark_is_left_for_the_newer_application_it_was_made_for() {
    let dir = tempdir();
    let path = dir.join("items.sqlite");
    let id = old_task(&path, "ada");
    let (schema, _) = new(3, Some(1), counted);
    drop(Store::open(&path, schema).unwrap());
    write_owner(&path, id, 1, None, "bob");

    // Version 2 is below the item's 3: it neither migrates the item nor takes the mark
    let (schema, count) = new(2, Some(1), counted);
    drop(Store::open(&path, schema).unwrap());
    assert_eq!(calls(&count), 0);
    assert_eq!(marks(&path), [(id.to_string(), 1)]);

    let (schema, count) = new(3, Some(1), counted);
    drop(Store::open(&path, schema).unwrap());
    assert_eq!(calls(&count), 2);
    assert_eq!(marks(&path), []);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_step_failing_on_a_marked_item_fails_the_open_and_keeps_the_mark() {
    let dir = tempdir();
    let path = dir.join("items.sqlite");
    let id = old_task(&path, "ada");
    let (schema, _) = new(2, Some(1), copy_owner);
    drop(Store::open(&path, schema).unwrap());
    write_owner(&path, id, 1, None, "bob");

    let (schema, _) = new(2, Some(1), unknown_field);
    let err = Store::open(&path, schema).unwrap_err();
    assert!(matches!(err, Error::MigrationStep { step: 2, .. }), "{err}");
    assert_eq!(marks(&path), [(id.to_string(), 1)]);

    let (schema, _) = new(2, Some(1), copy_owner);
    let store = Store::open(&path, schema).unwrap();
    assert_eq!(field(&store, id, "assignee"), Some("bob".into()));
    drop(store);
    assert_eq!(marks(&path), []);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn many_marked_items_are_migrated_a_batch_at_a_time() {
    let dir = tempdir();
    let path = dir.join("items.sqlite");
    // Created at version 2 already, so no open has anything to migrate before the old application writes
    let ids: Vec<ItemId> = {
        let (schema, _) = new(2, Some(1), copy_owner);
        let mut store = Store::open(&path, schema).unwrap();
        let changes = (0..=super::BATCH).map(|_| Change::create("task"));
        store.put_all(changes).unwrap()
    };
    {
        let mut store = Store::open(&path, old()).unwrap();
        let changes = ids.iter().map(|id| Change::update(*id).set("owner", "new"));
        store.put_all(changes).unwrap();
    }
    assert_eq!(marks(&path).len(), super::BATCH + 1);

    let (schema, count) = new(2, Some(1), copy_owner);
    let store = Store::open(&path, schema).unwrap();
    assert_eq!(calls(&count), super::BATCH + 1);
    for id in &ids {
        assert_eq!(field(&store, *id, "assignee"), Some("new".into()));
    }
    drop(store);
    assert_eq!(marks(&path), []);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn the_lowest_stamp_is_read_from_the_commits_an_import_brought() {
    let doc = LoroDoc::new();
    let commit = |version: Option<u32>, value: i64| {
        doc.get_map("fields").insert("n", value).unwrap();
        if let Some(version) = version {
            doc.set_next_commit_message(&stamped(version, None));
        }
        doc.commit();
    };
    assert_eq!(lowest_stamp(&doc, None), None, "no commits");
    commit(Some(3), 1);
    let after_first = doc.oplog_vv();
    commit(Some(2), 2);
    commit(Some(4), 3);
    assert_eq!(lowest_stamp(&doc, None), Some(2));
    assert_eq!(lowest_stamp(&doc, Some(&after_first)), Some(2));
    let after_third = doc.oplog_vv();
    commit(Some(5), 4);
    assert_eq!(lowest_stamp(&doc, Some(&after_third)), Some(5));
    assert_eq!(
        lowest_stamp(&doc, Some(&doc.oplog_vv())),
        None,
        "nothing new"
    );
    // A commit without a stamp was written before versions: version 0
    commit(None, 5);
    assert_eq!(lowest_stamp(&doc, Some(&after_third)), Some(0));
    // Another peer's commits count too
    let other = LoroDoc::new();
    other
        .import(&doc.export(loro::ExportMode::all_updates()).unwrap())
        .unwrap();
    let all = other.oplog_vv();
    let doc2 = LoroDoc::new();
    doc2.get_map("fields").insert("m", 1).unwrap();
    doc2.set_next_commit_message(&stamped(1, None));
    doc2.commit();
    other
        .import(&doc2.export(loro::ExportMode::all_updates()).unwrap())
        .unwrap();
    assert_eq!(lowest_stamp(&other, Some(&all)), Some(1));
}
