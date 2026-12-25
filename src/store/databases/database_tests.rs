use std::path::{Path, PathBuf};
use std::time::Duration;

use super::{DatabaseSummary, summaries_in};
use crate::changes::Since;
use crate::schema::Schema;
use crate::store::Store;
use crate::store::memory_transport_tests::SharedTransport;
use crate::{Change, Error, FieldType, KindSchema};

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
        kept: true,
    }
}

fn tasks(store: &Store) -> usize {
    store.query(&crate::Query::kind("task")).unwrap().len()
}

#[test]
fn the_named_stores_are_listed_by_name_and_anything_else_is_left_out() {
    let stores = tempdir();
    assert_eq!(summaries_in(&stores.join("missing")).unwrap(), Vec::new());
    named(&stores, "b", "notes", 0);
    named(&stores, "a", "tasks", 2);
    // A store without a name, a folder without a store, one with junk, and a stray file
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
    std::fs::remove_dir_all(stores).unwrap();
}

#[test]
fn a_database_is_deleted_and_restored_and_another_store_on_it_sees_both() {
    let stores = tempdir();
    let (folder, mut store) = named(&stores, "a", "tasks", 3);
    let mut other = Store::open_named(&folder, "tasks", schema()).unwrap();
    let since = other.changes(Since::Now, Duration::ZERO).unwrap().cursor;

    assert_eq!(store.delete_database("tasks").unwrap(), 3);
    assert_eq!(tasks(&store), 0);
    assert_eq!(store.summary().unwrap(), Some(summary("tasks", 0, true, 3)));
    assert!(matches!(
        store.delete_database("tasks"),
        Err(Error::DatabaseDeleted(name)) if name == "tasks"
    ));
    // The other store on the file hears of it
    let changes = other.changes(Since::After(since), Duration::ZERO).unwrap();
    assert_eq!(changes.items.len(), 3);
    assert!(changes.items.iter().all(|c| c.deleted));

    assert_eq!(store.restore_database("tasks").unwrap(), 3);
    assert_eq!(tasks(&store), 3);
    assert_eq!(
        summaries_in(&stores).unwrap(),
        vec![summary("tasks", 3, false, 0)]
    );
    let back = other
        .changes(Since::After(changes.cursor), Duration::ZERO)
        .unwrap();
    assert_eq!(back.items.len(), 3);
    assert!(back.items.iter().all(|c| !c.deleted));
    assert!(matches!(
        store.restore_database("tasks"),
        Err(Error::DatabaseNotDeleted(name)) if name == "tasks"
    ));
    drop((store, other));
    std::fs::remove_dir_all(stores).unwrap();
}

#[test]
fn a_store_that_may_not_write_deletes_and_restores_nothing() {
    let stores = tempdir();
    let (_, store) = named(&stores, "a", "tasks", 1);
    let mut store = store.into_read_only();
    assert!(matches!(
        store.delete_database("tasks"),
        Err(Error::ReadOnly)
    ));
    assert!(matches!(
        store.restore_database("tasks"),
        Err(Error::ReadOnly)
    ));
    assert_eq!(tasks(&store), 1);
    drop(store);
    std::fs::remove_dir_all(stores).unwrap();
}

#[test]
fn a_deleted_database_is_opened_empty_and_a_restore_comes_back_at_the_next_open() {
    let stores = tempdir();
    let (folder, mut store) = named(&stores, "a", "tasks", 2);
    store.delete_database("tasks").unwrap();
    drop(store);
    let mut store = Store::open_named(&folder, "tasks", schema()).unwrap();
    assert_eq!(tasks(&store), 0);
    store.restore_database("tasks").unwrap();
    drop(store);
    let store = Store::open_named(&folder, "tasks", schema()).unwrap();
    assert_eq!(tasks(&store), 2);
    drop(store);
    std::fs::remove_dir_all(stores).unwrap();
}

#[test]
fn a_deletion_and_a_restore_sync_and_the_other_replica_follows() {
    let stores = tempdir();
    let remote = SharedTransport::default();
    let (_, mut there) = named(&stores, "elsewhere", "tasks", 2);
    there.sync(&mut remote.clone()).unwrap();
    let (_, mut here) = named(&stores, "here", "tasks", 0);
    here.sync(&mut remote.clone()).unwrap();
    assert_eq!(tasks(&here), 2);

    // Deleted there: the sync sets the items aside here, out of the index
    there.delete_database("tasks").unwrap();
    there.sync(&mut remote.clone()).unwrap();
    here.sync(&mut remote.clone()).unwrap();
    assert!(summaries_in(&stores).unwrap()[1].deleted);
    assert_eq!(tasks(&here), 0);

    // Restored there: the sync brings them back
    there.restore_database("tasks").unwrap();
    there.sync(&mut remote.clone()).unwrap();
    here.sync(&mut remote.clone()).unwrap();
    assert_eq!(tasks(&here), 2);
    drop((there, here));
    std::fs::remove_dir_all(stores).unwrap();
}
