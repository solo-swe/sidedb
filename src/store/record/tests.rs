use std::sync::Arc;

use super::RecordCache;
use crate::schema::Schema;
use crate::store::fake_storage::FakeStorage;
use crate::store::{Store, deletion};
use crate::{FieldType, KindSchema, SchemaChange};

fn store() -> Store {
    Store::on_fake_storage(Schema::stored()).unwrap()
}

fn set_schema(store: &mut Store) {
    store
        .set_schema(
            &SchemaChange::first()
                .kind("task", KindSchema::new().field("title", FieldType::Scalar)),
        )
        .unwrap();
}

fn delete(store: &Store) {
    let tx = store.storage.begin().unwrap();
    deletion::delete(&*tx, store.committer()).unwrap();
    tx.commit().unwrap();
}

#[test]
fn a_store_with_no_record_reads_an_empty_one() {
    let store = store();
    let mut cache = RecordCache::default();
    let record = cache.get(&*store.storage).unwrap();
    assert!(record.chain.entries.is_empty());
    assert!(!record.deletions.deleted());
    // Still none: the empty one is kept
    assert!(Arc::ptr_eq(&record, &cache.get(&*store.storage).unwrap()));
}

#[test]
fn the_record_is_decoded_again_only_once_it_changed() {
    let mut store = store();
    set_schema(&mut store);
    let mut cache = RecordCache::default();
    let first = cache.get(&*store.storage).unwrap();
    assert_eq!(first.chain.entries.len(), 1);
    assert!(Arc::ptr_eq(&first, &cache.get(&*store.storage).unwrap()));
    delete(&store);
    let deleted = cache.get(&*store.storage).unwrap();
    assert!(!Arc::ptr_eq(&first, &deleted));
    assert!(deleted.deletions.deleted());
    assert_eq!(deleted.chain.entries.len(), 1);
    assert!(Arc::ptr_eq(&deleted, &cache.get(&*store.storage).unwrap()));
}

#[test]
fn a_record_another_process_changed_is_read_again() {
    let storage = FakeStorage::default();
    let mut store = storage.open(Schema::stored()).unwrap();
    set_schema(&mut store);
    let mut cache = RecordCache::default();
    let before = cache.get(&*store.storage).unwrap();
    delete(&storage.open(Schema::stored()).unwrap());
    let after = cache.get(&*store.storage).unwrap();
    assert!(!before.deletions.deleted());
    assert!(after.deletions.deleted());
}
