use std::path::{Path, PathBuf};
use std::time::Duration;

use super::{
    DatabaseSummary, delete_with, open_read_only_named, restore_with, set_schema_with, summaries_in,
};
use crate::SchemaChange;
use crate::changes::Since;
use crate::clock::SystemClock;
use crate::{Change, Error, FieldType, KindSchema, Schema, Store};

fn schema() -> Schema {
    Schema::new().kind("task", KindSchema::new().field("title", FieldType::Scalar))
}

fn tempdir() -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "sidedb-databases-{}-{}",
        std::process::id(),
        crate::ItemId::generate()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A store named `name` in a folder of its own under `stores`, with `items` items.
fn named(stores: &Path, folder: &str, name: &str, items: usize) -> (PathBuf, Store) {
    let folder = stores.join(folder);
    let mut store = Store::open_named(&folder, name, schema()).unwrap();
    for n in 0..items {
        store
            .put(Change::create("task").set("title", format!("task {n}")))
            .unwrap();
    }
    (folder, store)
}

fn summary(name: &str, items: usize, deleted: bool, restorable: usize) -> DatabaseSummary {
    DatabaseSummary {
        name: name.to_owned(),
        items,
        deleted,
        restorable,
    }
}

#[test]
fn the_named_stores_are_listed_by_name_and_anything_else_is_left_out() {
    let stores = tempdir();
    assert_eq!(summaries_in(&stores.join("missing")).unwrap(), Vec::new());
    named(&stores, "b", "notes", 0);
    named(&stores, "a", "tasks", 2);
    // A store without a name (Store::open), a folder without a store, one with junk, and a stray file
    Store::open(stores.join("c"), schema()).unwrap();
    std::fs::create_dir_all(stores.join("d")).unwrap();
    std::fs::create_dir_all(stores.join("e")).unwrap();
    std::fs::write(super::database_in(&stores.join("e")), b"not a database").unwrap();
    std::fs::write(stores.join("versions-0123"), b"").unwrap();
    assert_eq!(
        summaries_in(&stores).unwrap(),
        vec![summary("notes", 0, false, 0), summary("tasks", 2, false, 0)]
    );
    // A store keeps the name it was last opened by
    named(&stores, "b", "renamed", 0);
    assert_eq!(summaries_in(&stores).unwrap()[0].name, "renamed");
}

#[test]
fn a_database_is_deleted_and_restored_by_name_and_its_application_sees_both() {
    let stores = tempdir();
    let (folder, mut app) = named(&stores, "a", "tasks", 3);
    let since = app.changes(Since::Now, Duration::ZERO).unwrap().cursor;

    assert_eq!(
        delete_with(&folder, "tasks", None, &SystemClock).unwrap(),
        3
    );
    assert_eq!(
        summaries_in(&stores).unwrap(),
        vec![summary("tasks", 0, true, 3)]
    );
    assert!(matches!(
        delete_with(&folder, "tasks", None, &SystemClock),
        Err(Error::DatabaseDeleted(name)) if name == "tasks"
    ));
    // The application open on it hears of it
    let changes = app.changes(Since::After(since), Duration::ZERO).unwrap();
    assert_eq!(changes.items.len(), 3);
    assert!(changes.items.iter().all(|c| c.deleted));

    assert_eq!(
        restore_with(&folder, "tasks", None, &SystemClock).unwrap(),
        3
    );
    // Listed with its items at once, though its application brings them back when it next looks
    assert_eq!(
        summaries_in(&stores).unwrap(),
        vec![summary("tasks", 3, false, 0)]
    );
    let back = app
        .changes(Since::After(changes.cursor), Duration::ZERO)
        .unwrap();
    assert_eq!(back.items.len(), 3);
    assert!(back.items.iter().all(|c| !c.deleted));
    assert!(matches!(
        restore_with(&folder, "tasks", None, &SystemClock),
        Err(Error::DatabaseNotDeleted(name)) if name == "tasks"
    ));
}

#[test]
fn a_database_no_application_opened_is_refused_by_name() {
    let stores = tempdir();
    let folder = stores.join("none");
    assert!(matches!(
        delete_with(&folder, "ghost", None, &SystemClock),
        Err(Error::DatabaseNotFound(name)) if name == "ghost"
    ));
    assert!(matches!(
        restore_with(&folder, "ghost", None, &SystemClock),
        Err(Error::DatabaseNotFound(_))
    ));
    assert!(matches!(
        open_read_only_named(&folder, "ghost"),
        Err(Error::DatabaseNotFound(_))
    ));
    assert!(matches!(
        set_schema_with(&folder, "ghost", &rename(), None, &SystemClock),
        Err(Error::DatabaseNotFound(_))
    ));
    assert!(!folder.exists());
}

/// A change that renames the title
fn rename() -> SchemaChange {
    SchemaChange::new(crate::Lens::new().rename_field("task", "title", "name"))
}

#[test]
fn a_databases_schema_is_changed_by_name_and_each_application_reads_at_its_version() {
    let stores = tempdir();
    let (folder, app) = named(&stores, "a", "tasks", 1);
    drop(app);
    let id = super::set_schema_in(&folder, "tasks", &rename(), None).unwrap();
    // Read at its own schema, it is at the new version
    let reader = open_read_only_named(&folder, "tasks").unwrap();
    assert_eq!(reader.schema_version(), Some(&id));
    let item = reader.query(&crate::Query::kind("task")).unwrap()[0];
    assert!(reader.get(item).unwrap().unwrap().field("name").is_some());
    drop(reader);
    // The application still reads it at its own
    let app = Store::open_named(&folder, "tasks", schema()).unwrap();
    assert!(app.get(item).unwrap().unwrap().field("title").is_some());
    drop(app);
    // The same change again starts from the new head: the title is gone there
    assert!(matches!(
        set_schema_with(&folder, "tasks", &rename(), None, &SystemClock),
        Err(Error::LensRefused { .. })
    ));
}

#[test]
fn a_database_is_read_by_name_and_its_items_exported_by_id() {
    let stores = tempdir();
    let (folder, mut store) = named(&stores, "a", "tasks", 3);
    let ids: Vec<_> = (0..2)
        .map(|n| {
            store
                .put(Change::create("task").set("title", format!("chosen {n}").as_str()))
                .unwrap()
        })
        .collect();
    drop(store);
    let reader = open_read_only_named(&folder, "tasks").unwrap();
    let exported = |ids: &[crate::ItemId]| {
        let mut out = Vec::new();
        reader.export_items(ids, &mut out).unwrap();
        String::from_utf8(out).unwrap()
    };
    // Every item, or the chosen ones once each, in creation order whatever order they're named in
    assert_eq!(exported(&[]).matches("\"kind\":\"task\"").count(), 5);
    let chosen = exported(&[ids[1], ids[0], ids[1]]);
    assert_eq!(chosen.matches("\"kind\":\"task\"").count(), 2);
    assert!(chosen.find("chosen 0").unwrap() < chosen.find("chosen 1").unwrap());
    // An ID the database doesn't hold fails before anything is written
    let missing = crate::ItemId::generate();
    let mut out = Vec::new();
    assert!(matches!(
        reader.export_items(&[ids[0], missing], &mut out),
        Err(Error::ItemNotFound(id)) if id == missing
    ));
    assert_eq!(out, Vec::<u8>::new());
}

#[test]
fn a_deleted_database_is_opened_empty_and_a_restore_comes_back_at_the_next_open() {
    let stores = tempdir();
    let (folder, app) = named(&stores, "a", "tasks", 2);
    drop(app);
    super::delete_in(&folder, "tasks", None).unwrap();
    let app = Store::open_named(&folder, "tasks", schema()).unwrap();
    assert_eq!(app.query(&crate::Query::kind("task")).unwrap().len(), 0);
    drop(app);
    super::restore_in(&folder, "tasks", None).unwrap();
    let app = Store::open_named(&folder, "tasks", schema()).unwrap();
    assert_eq!(app.query(&crate::Query::kind("task")).unwrap().len(), 2);
}

/// What the application derives with its own code: the title in capitals.
#[derive(Debug)]
struct Shouting;

impl crate::Hook for Shouting {
    fn version(&self) -> &'static str {
        "shouting-1"
    }

    fn derive(&self, item: &crate::Item, _neighbors: &[crate::Neighbor]) -> crate::DerivedData {
        let title = match item.field("title") {
            Some(crate::Value::Scalar(crate::Scalar::String(title))) => title.to_uppercase(),
            _ => String::new(),
        };
        crate::DerivedData::new().field("loud", title)
    }
}

/// An application with an indexed field, a field its hook derives and one an expression derives.
fn deriving_app() -> Schema {
    Schema::new()
        .kind(
            "task",
            KindSchema::new()
                .field("title", FieldType::Scalar)
                .field("done", FieldType::Scalar)
                .index("title")
                .derived("loud")
                .derived_as("finished", "has(item.fields.done) && item.fields.done"),
        )
        .hook(Shouting)
}

/// The tasks a query on the application's index finds.
fn found(app: &Store, field: &str, value: impl Into<crate::Scalar>) -> Vec<crate::ItemId> {
    app.query(&crate::Query::kind("task").eq(field, value))
        .unwrap()
}

#[test]
fn a_database_syncs_with_no_application_open_and_its_application_indexes_what_came_in() {
    use crate::store::memory_transport_tests::SharedTransport;
    let stores = tempdir();
    let remote = SharedTransport::default();
    let mut elsewhere =
        Store::open_named(&stores.join("elsewhere"), "tasks", deriving_app()).unwrap();
    let id = elsewhere
        .put(
            Change::create("task")
                .set("title", "pack")
                .set("done", false),
        )
        .unwrap();
    let folder = stores.join("here");

    // Nothing to take while the remote has nothing either: no database is made
    assert!(matches!(
        super::sync_now(&folder, "tasks", None, &mut SharedTransport::default()),
        Err(Error::DatabaseNotShared(name)) if name == "tasks"
    ));
    assert!(!folder.exists());

    // A clone that lacks it takes it, listed by its name
    elsewhere.sync(&mut remote.clone()).unwrap();
    let report = super::sync_now(&folder, "tasks", None, &mut remote.clone()).unwrap();
    assert_eq!(report.pulled, vec![id]);
    assert_eq!(
        summaries_in(&stores).unwrap()[1],
        summary("tasks", 1, false, 0)
    );
    // Its application, opening it, indexes it and derives it with its own hook and expressions
    let mut here = Store::open_named(&folder, "tasks", deriving_app()).unwrap();
    assert_eq!(found(&here, "title", "pack"), vec![id]);
    assert_eq!(found(&here, "loud", "PACK"), vec![id]);
    assert_eq!(found(&here, "finished", false), vec![id]);

    // A change synced while the application is open: its index stays as it was until it looks for changes
    elsewhere
        .put(
            Change::update(id)
                .set("title", "pack bags")
                .set("done", true),
        )
        .unwrap();
    elsewhere.sync(&mut remote.clone()).unwrap();
    let since = here.changes(Since::Now, Duration::ZERO).unwrap().cursor;
    assert_eq!(
        super::sync_now(&folder, "tasks", None, &mut remote.clone())
            .unwrap()
            .pulled,
        vec![id]
    );
    assert_eq!(found(&here, "title", "pack"), vec![id]);
    let changes = here.changes(Since::After(since), Duration::ZERO).unwrap();
    assert_eq!(changes.items.len(), 1);
    assert_eq!(found(&here, "title", "pack bags"), vec![id]);
    assert_eq!(found(&here, "loud", "PACK BAGS"), vec![id]);
    assert_eq!(found(&here, "finished", true), vec![id]);
    assert!(!super::db::has_unindexed(&here.conn).unwrap());

    // One synced while it is closed: indexed when it opens
    drop(here);
    elsewhere
        .put(Change::update(id).set("title", "unpack"))
        .unwrap();
    elsewhere.sync(&mut remote.clone()).unwrap();
    // Merged as the clone's git user, as the command line does
    let ada = crate::Author::new("Ada").email("ada@example.com");
    super::sync_now(&folder, "tasks", Some(&ada), &mut remote.clone()).unwrap();
    let mut here = Store::open_named(&folder, "tasks", deriving_app()).unwrap();
    assert_eq!(found(&here, "loud", "UNPACK"), vec![id]);
    assert!(!super::db::has_unindexed(&here.conn).unwrap());

    // What the application wrote, the sync pushes
    let new = here
        .put(Change::create("task").set("title", "rest"))
        .unwrap();
    let report = super::sync_now(&folder, "tasks", None, &mut remote.clone()).unwrap();
    assert_eq!(report.pushed, vec![new]);
    elsewhere.sync(&mut remote.clone()).unwrap();
    assert_eq!(found(&elsewhere, "loud", "REST"), vec![new]);
}

#[test]
fn a_databases_sync_status_is_read_without_syncing() {
    use super::{SyncSchedule, sync_status_in};
    use crate::store::memory_transport_tests::SharedTransport;
    let stores = tempdir();
    assert!(matches!(
        sync_status_in(&stores.join("none"), "tasks", SyncSchedule::WhenDue),
        Err(Error::DatabaseNotFound(name)) if name == "tasks"
    ));
    let (folder, mut app) = named(&stores, "a", "tasks", 1);
    let remote = SharedTransport::default();

    // Never synced, a write waiting: due now by the default schedule; no next sync on the others
    for schedule in [
        SyncSchedule::WhenDue,
        SyncSchedule::WhenAsked,
        SyncSchedule::Never,
    ] {
        let found = sync_status_in(&folder, "tasks", schedule).unwrap();
        assert_eq!(found.schedule, schedule);
        let status = found.status;
        assert_eq!(
            (status.last_success, status.last_failure, status.failures),
            (None, None, 0)
        );
        assert!(status.pending_writes);
        assert_eq!(
            status.next_due.is_some(),
            schedule == SyncSchedule::WhenDue,
            "{schedule:?}"
        );
    }
    // Reading it synced nothing
    assert_eq!(remote.with(|t| t.lists), 0);

    // Synced: nothing waiting, its time recorded
    super::sync_if_due(&folder, "tasks", None, remote.clone()).unwrap();
    let status = sync_status_in(&folder, "tasks", SyncSchedule::WhenDue)
        .unwrap()
        .status;
    assert!(status.last_success.is_some() && !status.pending_writes);
    assert_eq!((status.last_failure, status.failures), (None, 0));

    // Failing since: the failure, its message, how many in a row, and the write still waiting
    app.put(Change::create("task").set("title", "offline"))
        .unwrap();
    remote.with(|t| t.failing = true);
    super::sync_if_due(&folder, "tasks", None, remote.clone()).unwrap();
    let status = sync_status_in(&folder, "tasks", SyncSchedule::WhenDue)
        .unwrap()
        .status;
    let failure = status.last_failure.unwrap();
    assert!(failure.message.contains("offline"), "{}", failure.message);
    assert!(failure.time >= status.last_success.unwrap());
    assert_eq!(status.failures, 1);
    assert!(status.pending_writes);
    std::fs::remove_dir_all(stores).unwrap();
}

#[test]
fn a_sync_with_no_application_open_runs_when_one_is_due() {
    use crate::store::memory_transport_tests::SharedTransport;
    let stores = tempdir();
    let remote = SharedTransport::default();
    assert!(matches!(
        super::sync_if_due(&stores.join("none"), "tasks", None, remote.clone()),
        Err(Error::DatabaseNotFound(name)) if name == "tasks"
    ));
    let (folder, mut app) = named(&stores, "a", "tasks", 1);
    // Never synced: due
    let status = super::sync_if_due(&folder, "tasks", None, remote.clone()).unwrap();
    assert!(status.last_success.is_some());
    // The task, and the database's record with its schema
    assert_eq!(remote.with(|t| (t.lists, t.items.len())), (1, 2));
    // Just synced, and nothing written since: not due
    super::sync_if_due(&folder, "tasks", None, remote.clone()).unwrap();
    assert_eq!(remote.with(|t| t.lists), 1);
    // A write no sync pushed is due at once
    app.put(Change::create("task").set("title", "more"))
        .unwrap();
    let status = super::sync_if_due(&folder, "tasks", None, remote.clone()).unwrap();
    assert!(!status.pending_writes);
    assert_eq!(remote.with(|t| (t.lists, t.items.len())), (2, 3));
    // A failure is told, not raised
    app.put(Change::create("task").set("title", "offline"))
        .unwrap();
    remote.with(|t| t.failing = true);
    let status = super::sync_if_due(&folder, "tasks", None, remote.clone()).unwrap();
    assert!(status.last_failure.unwrap().message.contains("offline"));
}

#[test]
fn a_deletion_and_a_restore_sync_with_no_application_open_and_its_application_follows() {
    use crate::store::memory_transport_tests::SharedTransport;
    let stores = tempdir();
    let remote = SharedTransport::default();
    let (there, mut elsewhere) = named(&stores, "elsewhere", "tasks", 2);
    elsewhere.sync(&mut remote.clone()).unwrap();
    let folder = stores.join("here");
    super::sync_now(&folder, "tasks", None, &mut remote.clone()).unwrap();
    let here = Store::open_named(&folder, "tasks", schema()).unwrap();
    assert_eq!(here.query(&crate::Query::kind("task")).unwrap().len(), 2);

    // Deleted there: the sync sets the items aside here, out of the application's index
    delete_with(&there, "tasks", None, &SystemClock).unwrap();
    elsewhere.sync(&mut remote.clone()).unwrap();
    super::sync_now(&folder, "tasks", None, &mut remote.clone()).unwrap();
    assert!(summaries_in(&stores).unwrap()[1].deleted);
    assert_eq!(here.query(&crate::Query::kind("task")).unwrap().len(), 0);

    // Restored there: the sync brings them back, and the application indexes them when it looks
    restore_with(&there, "tasks", None, &SystemClock).unwrap();
    elsewhere.sync(&mut remote.clone()).unwrap();
    super::sync_now(&folder, "tasks", None, &mut remote.clone()).unwrap();
    let mut here = here;
    here.changes(Since::Now, Duration::ZERO).unwrap();
    assert_eq!(here.query(&crate::Query::kind("task")).unwrap().len(), 2);
}
