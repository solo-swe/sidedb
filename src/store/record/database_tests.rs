use std::sync::Arc;

use rusqlite::{Connection, Transaction, TransactionBehavior};

use super::RecordCache;
use crate::schema::Schema;
use crate::store::{Store, deletion};
use crate::{FieldType, KindSchema, SchemaChange};

fn store() -> Store {
    Store::in_memory(Schema::stored()).unwrap()
}

fn set_schema(store: &mut Store) {
    store
        .set_schema(
            &SchemaChange::first()
                .kind("task", KindSchema::new().field("title", FieldType::Scalar)),
        )
        .unwrap();
}

fn delete(conn: &Connection, store: &Store) {
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate).unwrap();
    deletion::delete(&tx, store.committer()).unwrap();
    tx.commit().unwrap();
}

#[test]
fn a_store_with_no_record_reads_an_empty_one() {
    let store = store();
    let mut cache = RecordCache::default();
    let record = cache.get(&store.conn()).unwrap();
    assert!(record.chain.entries.is_empty());
    assert!(!record.deletions.deleted());
    // Still none: the empty one is kept
    assert!(Arc::ptr_eq(&record, &cache.get(&store.conn()).unwrap()));
}

#[test]
fn the_record_is_decoded_again_only_once_it_changed() {
    let mut store = store();
    set_schema(&mut store);
    let mut cache = RecordCache::default();
    let first = cache.get(&store.conn()).unwrap();
    assert_eq!(first.chain.entries.len(), 1);
    assert!(Arc::ptr_eq(&first, &cache.get(&store.conn()).unwrap()));
    delete(store.conn(), &store);
    let deleted = cache.get(&store.conn()).unwrap();
    assert!(!Arc::ptr_eq(&first, &deleted));
    assert!(deleted.deletions.deleted());
    assert_eq!(deleted.chain.entries.len(), 1);
    assert!(Arc::ptr_eq(&deleted, &cache.get(&store.conn()).unwrap()));
}

#[test]
fn a_record_another_connection_changed_is_read_again() {
    // Another process's connection: SQLite's memory, shared by name within the process
    let uri = format!(
        "file:sidedb-record-{}?mode=memory&cache=shared",
        crate::ItemId::generate()
    );
    let keeper = Connection::open(&uri).unwrap();
    let mut store = Store::open_database(&uri, Schema::stored()).unwrap();
    set_schema(&mut store);
    let mut cache = RecordCache::default();
    let before = cache.get(&store.conn()).unwrap();
    let other = Store::open_database(&uri, Schema::stored()).unwrap();
    delete(other.conn(), &other);
    let after = cache.get(&store.conn()).unwrap();
    assert!(!before.deletions.deleted());
    assert!(after.deletions.deleted());
    drop(keeper);
}
