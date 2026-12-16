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

    assert_eq!(delete_with(&folder, "tasks", &SystemClock).unwrap(), 3);
    assert_eq!(
        summaries_in(&stores).unwrap(),
        vec![summary("tasks", 0, true, 3)]
    );
    assert!(matches!(
        delete_with(&folder, "tasks", &SystemClock),
        Err(Error::DatabaseDeleted(name)) if name == "tasks"
    ));
    // The application open on it hears of it
    let changes = app.changes(Since::After(since), Duration::ZERO).unwrap();
    assert_eq!(changes.items.len(), 3);
    assert!(changes.items.iter().all(|c| c.deleted));

    assert_eq!(restore_with(&folder, "tasks", &SystemClock).unwrap(), 3);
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
        restore_with(&folder, "tasks", &SystemClock),
        Err(Error::DatabaseNotDeleted(name)) if name == "tasks"
    ));
}

#[test]
fn a_database_no_application_opened_is_refused_by_name() {
    let stores = tempdir();
    let folder = stores.join("none");
    assert!(matches!(
        delete_with(&folder, "ghost", &SystemClock),
        Err(Error::DatabaseNotFound(name)) if name == "ghost"
    ));
    assert!(matches!(
        restore_with(&folder, "ghost", &SystemClock),
        Err(Error::DatabaseNotFound(_))
    ));
    assert!(matches!(
        open_read_only_named(&folder, "ghost"),
        Err(Error::DatabaseNotFound(_))
    ));
    assert!(matches!(
        set_schema_with(&folder, "ghost", &rename(), &SystemClock),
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
    let id = super::set_schema_in(&folder, "tasks", &rename()).unwrap();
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
        set_schema_with(&folder, "tasks", &rename(), &SystemClock),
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
    super::delete_in(&folder, "tasks").unwrap();
    let app = Store::open_named(&folder, "tasks", schema()).unwrap();
    assert_eq!(app.query(&crate::Query::kind("task")).unwrap().len(), 0);
    drop(app);
    super::restore_in(&folder, "tasks").unwrap();
    let app = Store::open_named(&folder, "tasks", schema()).unwrap();
    assert_eq!(app.query(&crate::Query::kind("task")).unwrap().len(), 2);
}
