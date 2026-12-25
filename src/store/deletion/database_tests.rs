use crate::changes::ChangeSource;
use crate::schema::Schema;
use crate::store::Store;
use crate::{Change, FieldType, KindSchema, Query};

#[test]
fn a_deleted_databases_items_are_neither_listed_nor_searched_until_it_is_restored() {
    let schema = Schema::new().kind(
        "task",
        KindSchema::new()
            .field("title", FieldType::Scalar)
            .index("title")
            .search("title"),
    );
    let mut store = Store::in_memory(schema).unwrap();
    let item = store
        .put(Change::create("task").set("title", "first"))
        .unwrap();
    let titled = Query::kind("task").eq("title", "first");

    let tx = store.storage.begin().unwrap();
    super::delete(&*tx, store.committer()).unwrap();
    tx.commit().unwrap();
    assert_eq!(store.query(&titled).unwrap(), []);
    assert_eq!(store.search("first").unwrap(), []);

    let tx = store.storage.begin().unwrap();
    super::restore(&*tx, store.committer()).unwrap();
    tx.commit().unwrap();
    store.reconcile(ChangeSource::Write).unwrap();
    assert_eq!(store.query(&titled).unwrap(), [item]);
    assert_eq!(store.search("first").unwrap(), [item]);
}
