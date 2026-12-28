use super::super::fixture_tests::{schema, task, titled};
use crate::repository::tests::repository_without_sqlite;
use crate::{
    Change, Error, HistoryQuery, Item, ItemId, Kind, KindSchema, Repository, Scalar, SchemaChange,
};

#[test]
fn an_item_made_with_no_change_has_no_fields_but_those_derived_and_can_be_trimmed() {
    let repo = repository_without_sqlite();
    let derives = KindSchema::new().derived("size", "'none'");
    let schema = SchemaChange::first().kind("task", derives);
    let db = repo.create_with("tasks").schema(&schema).build().unwrap();
    let items = db.items();
    let id = items.create(&task(), &Change::default()).unwrap();
    let item = items.show(&[id]).unwrap().next().unwrap().unwrap();
    assert_eq!(item.field("title"), None);
    assert_eq!(item.derived_field("size"), Some(&Scalar::from("none")));
    assert_eq!(item.derived_field("title"), None);
    items.trim(id).unwrap();
}

#[test]
fn an_item_the_database_lacks_is_refused_where_it_is_named() {
    let repo = repository_without_sqlite();
    let db = repo.create_with("tasks").schema(&schema()).build().unwrap();
    let items = db.items();
    let missing = ItemId::generate();
    let shown: Vec<_> = items.show(&[missing]).unwrap().collect();
    assert!(matches!(&shown[..], [Err(Error::ItemNotFound(id))] if *id == missing));
    assert!(matches!(
        items.history(missing, &HistoryQuery::new()),
        Err(Error::ItemNotFound(_))
    ));
    assert!(matches!(items.trim(missing), Err(Error::ItemNotFound(_))));
    let other = items.create(&task(), &titled("Other")).unwrap();
    let read = items.show(&[other]).unwrap().next().unwrap().unwrap();
    assert!(matches!(
        items.update(missing, read.version(), &titled("T")),
        Err(Error::ItemNotFound(_))
    ));
    assert!(matches!(
        items.delete(&[missing], None),
        Err(Error::ItemNotFound(_))
    ));
    assert!(matches!(
        items.create(&Kind::new("bug"), &titled("T")),
        Err(Error::UnknownKind(_))
    ));
}

#[test]
fn items_are_deleted_and_restored_together_with_a_message() {
    let repo = repository_without_sqlite();
    let db = repo.create_with("tasks").schema(&schema()).build().unwrap();
    let items = db.items();
    let a = items.create(&task(), &titled("A")).unwrap();
    let b = items.create(&task(), &titled("B")).unwrap();

    items.delete(&[a, b], Some("not needed")).unwrap();
    let shown: Vec<Item> = items.show(&[a, b]).unwrap().map(Result::unwrap).collect();
    assert!(shown.iter().all(Item::is_deleted));
    assert_eq!(
        items
            .history(a, &HistoryQuery::new())
            .unwrap()
            .revisions
            .entries[1]
            .message
            .as_deref(),
        Some("not needed")
    );

    items.restore(&[a], None).unwrap();
    assert!(
        !items
            .show(&[a])
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .is_deleted()
    );
    assert_eq!(
        items
            .history(a, &HistoryQuery::new())
            .unwrap()
            .revisions
            .entries[2]
            .message,
        None
    );
}
