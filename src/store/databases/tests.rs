use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use super::{DatabaseSummary, summaries_in};
use crate::changes::Since;
use crate::schema::Schema;
use crate::store::memory_transport_tests::SharedTransport;
use crate::store::{FakeDriver, StoragePlace, Store, database_in};
use crate::{Change, Error, FieldType, KindSchema};

fn schema() -> Schema {
    Schema::new().kind("task", KindSchema::new().field("title", FieldType::Scalar))
}

struct StoresFolder {
    path: PathBuf,
    driver: Arc<FakeDriver>,
}

impl StoresFolder {
    fn new() -> Self {
        let name = format!("sidedb-databases-{}", crate::ItemId::generate());
        let path = std::env::temp_dir().join(name);
        std::fs::create_dir_all(&path).unwrap();
        Self {
            path,
            driver: Arc::default(),
        }
    }

    fn place(&self, folder: &str) -> StoragePlace {
        let folder = self.path.join(folder);
        std::fs::create_dir_all(&folder).unwrap();
        StoragePlace::new(self.driver.clone(), database_in(&folder))
    }

    fn open(&self, folder: &str, name: &str) -> Store {
        Store::open_at(&self.place(folder), name, schema()).unwrap()
    }

    fn open_with_items(&self, folder: &str, name: &str, items: usize) -> Store {
        let mut store = self.open(folder, name);
        for n in 0..items {
            store
                .put(Change::create("task").set("title", format!("task {n}")))
                .unwrap();
        }
        store
    }

    fn summaries(&self) -> Vec<DatabaseSummary> {
        summaries_in(&self.path, &*self.driver).unwrap()
    }
}

impl Drop for StoresFolder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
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
    let stores = StoresFolder::new();
    let missing = summaries_in(&stores.path.join("missing"), &*stores.driver);
    assert_eq!(missing.unwrap(), []);
    stores.open("b", "notes");
    stores.open_with_items("a", "tasks", 2);
    let without_a_name = stores.place("c").storage().unwrap();
    Store::on(without_a_name, schema()).unwrap();
    let without_a_store = stores.path.join("d");
    std::fs::create_dir_all(without_a_store).unwrap();
    let junk = stores.path.join("e");
    std::fs::create_dir_all(&junk).unwrap();
    std::fs::write(database_in(&junk), b"not a database").unwrap();
    std::fs::write(stores.path.join("versions-0123"), b"").unwrap();
    assert_eq!(
        stores.summaries(),
        [summary("notes", 0, false, 0), summary("tasks", 2, false, 0)]
    );
    stores.open("b", "renamed");
    assert_eq!(stores.summaries()[0].name, "renamed");
}

#[test]
fn a_database_is_deleted_and_restored_and_another_store_on_it_sees_both() {
    let stores = StoresFolder::new();
    let mut store = stores.open_with_items("a", "tasks", 3);
    let mut other = stores.open("a", "tasks");
    let since = other.changes(Since::Now, Duration::ZERO).unwrap().cursor;

    assert_eq!(store.delete_database("tasks").unwrap(), 3);
    assert_eq!(tasks(&store), 0);
    assert_eq!(store.summary().unwrap(), Some(summary("tasks", 0, true, 3)));
    assert!(matches!(
        store.delete_database("tasks"),
        Err(Error::DatabaseDeleted(name)) if name == "tasks"
    ));
    let changes = other.changes(Since::After(since), Duration::ZERO).unwrap();
    assert_eq!(changes.items.len(), 3);
    assert!(changes.items.iter().all(|c| c.deleted));

    assert_eq!(store.restore_database("tasks").unwrap(), 3);
    assert_eq!(tasks(&store), 3);
    assert_eq!(stores.summaries(), [summary("tasks", 3, false, 0)]);
    let back = other
        .changes(Since::After(changes.cursor), Duration::ZERO)
        .unwrap();
    assert_eq!(back.items.len(), 3);
    assert!(back.items.iter().all(|c| !c.deleted));
    assert!(matches!(
        store.restore_database("tasks"),
        Err(Error::DatabaseNotDeleted(name)) if name == "tasks"
    ));
}

#[test]
fn a_store_that_may_not_write_deletes_and_restores_nothing() {
    let stores = StoresFolder::new();
    let mut store = stores.open_with_items("a", "tasks", 1).into_read_only();
    assert!(matches!(
        store.delete_database("tasks"),
        Err(Error::ReadOnly)
    ));
    assert!(matches!(
        store.restore_database("tasks"),
        Err(Error::ReadOnly)
    ));
    assert_eq!(tasks(&store), 1);
}

#[test]
fn a_deleted_database_is_opened_empty_and_a_restore_comes_back_at_the_next_open() {
    let stores = StoresFolder::new();
    let mut store = stores.open_with_items("a", "tasks", 2);
    store.delete_database("tasks").unwrap();
    drop(store);
    let mut store = stores.open("a", "tasks");
    assert_eq!(tasks(&store), 0);
    store.restore_database("tasks").unwrap();
    drop(store);
    assert_eq!(tasks(&stores.open("a", "tasks")), 2);
}

#[test]
fn a_deletion_and_a_restore_sync_and_the_other_replica_follows() {
    let stores = StoresFolder::new();
    let remote = SharedTransport::default();
    let mut there = stores.open_with_items("elsewhere", "tasks", 2);
    there.sync(&mut remote.clone()).unwrap();
    let mut here = stores.open("here", "tasks");
    here.sync(&mut remote.clone()).unwrap();
    assert_eq!(tasks(&here), 2);

    there.delete_database("tasks").unwrap();
    there.sync(&mut remote.clone()).unwrap();
    here.sync(&mut remote.clone()).unwrap();
    assert!(stores.summaries().iter().all(|summary| summary.deleted));
    assert_eq!(tasks(&here), 0);

    there.restore_database("tasks").unwrap();
    there.sync(&mut remote.clone()).unwrap();
    here.sync(&mut remote.clone()).unwrap();
    assert_eq!(tasks(&here), 2);
}
