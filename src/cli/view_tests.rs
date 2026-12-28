use super::tests::command;
use super::*;
use crate::store::FakeDriver;
use crate::{FieldType, InMemoryRepository, KindSchema, Scalar};

#[test]
fn a_view_opens_the_database_named_or_the_default_at_a_revision_and_a_schema_version() {
    let repo = InMemoryRepository::on(std::sync::Arc::new(FakeDriver::default()));
    let first =
        SchemaChange::first().kind("task", KindSchema::new().field("title", FieldType::Scalar));
    let db = repo.create_with("tasks").schema(&first).build().unwrap();
    let id = db
        .items()
        .create(&Kind::new("task"), &Change::new().set("title", "a"))
        .unwrap();
    db.sync_with(&SyncOptions::new().now()).unwrap();
    let synced = db.log(&LogQuery::new()).unwrap().entries.remove(0).id;
    db.items()
        .update_latest(id, &Change::new().set("title", "b"))
        .unwrap();
    let v1 = db.schema().show(None).unwrap().version.unwrap();
    db.schema()
        .update(&SchemaChange::new(
            crate::Lens::new().rename_field("task", "title", "name"),
        ))
        .unwrap();
    drop(db);

    let Command::Item(ItemCommand::List(args)) = command(&["item", "list", "--db", "tasks"]) else {
        panic!()
    };
    let now = DatabaseView::try_from(&args.read)
        .unwrap()
        .open(&repo)
        .unwrap();
    let item = now.items().show(&[id]).unwrap().next().unwrap().unwrap();
    assert_eq!(
        item.field("name"),
        Some(&crate::Value::Scalar(Scalar::from("b")))
    );

    let Command::Item(ItemCommand::List(args)) = command(&[
        "item",
        "list",
        "--db",
        "tasks",
        "--at",
        &synced,
        "--schema-version",
        v1.as_str(),
    ]) else {
        panic!()
    };
    let view = DatabaseView::try_from(&args.read).unwrap();
    assert_eq!(view.at, Some(Revision::Database(synced.clone())));
    let past = view.open(&repo).unwrap();
    let item = past.items().show(&[id]).unwrap().next().unwrap().unwrap();
    assert_eq!(
        item.field("title"),
        Some(&crate::Value::Scalar(Scalar::from("a")))
    );
    assert!(matches!(
        past.items().update_latest(id, &Change::new()),
        Err(Error::ReadOnly)
    ));

    repo.set_default("tasks").unwrap();
    let default = DatabaseView::from(&DbArgs::default()).open(&repo).unwrap();
    assert_eq!(default.show().unwrap().summary.name, "tasks");
}
