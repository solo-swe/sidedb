use super::*;
use crate::api::{Database, Items};
use crate::{Change, FieldType, Kind, KindSchema, Lens, Query, Scalar, SyncSchedule, Value};

fn tasks() -> SchemaChange {
    SchemaChange::first().kind(
        "task",
        KindSchema::new()
            .field("title", FieldType::Scalar)
            .index("title"),
    )
}

fn names(repo: &InMemoryRepository, include_deleted: bool) -> Vec<(String, bool)> {
    repo.databases(include_deleted)
        .unwrap()
        .map(|summary| {
            let summary = summary.unwrap();
            (summary.name, summary.kept)
        })
        .collect()
}

fn title(item: &crate::Item) -> Option<String> {
    match item.field("title") {
        Some(Value::Scalar(Scalar::String(title))) => Some(title.clone()),
        _ => None,
    }
}

#[test]
fn a_new_repository_has_no_database_and_guesses_none() {
    let repo = InMemoryRepository::new();
    assert_eq!(names(&repo, true), []);
    assert!(matches!(
        repo.database(Some("tasks")),
        Err(Error::DatabaseNotFound(name)) if name == "tasks"
    ));
    assert!(matches!(repo.database(None), Err(Error::NoDefaultDatabase)));
    assert_eq!(repo.status().unwrap().count(), 0);
    assert_eq!(repo.sync(&SyncOptions::new()).unwrap().count(), 0);
}

#[test]
fn a_database_is_created_once_and_a_refused_schema_creates_none() {
    let repo = InMemoryRepository::new();
    let db = repo.create("tasks", Some(&tasks())).unwrap();
    assert_eq!(db.name(), "tasks");
    drop(db);
    assert!(matches!(
        repo.create("tasks", None),
        Err(Error::DatabaseExists(name)) if name == "tasks"
    ));

    // A lens on a database with no schema is refused, and leaves nothing behind
    let lens = SchemaChange::new(Lens::new().add_field("task", "notes", FieldType::Text, None));
    assert!(matches!(
        repo.create("notes", Some(&lens)),
        Err(Error::SchemaChangeRefused(_))
    ));
    // Without a schema, a database is created empty
    repo.create("empty", None).unwrap();
    assert_eq!(
        names(&repo, false),
        [("empty".to_owned(), true), ("tasks".to_owned(), true)]
    );
}

#[test]
fn the_default_database_is_one_it_keeps_until_cleared() {
    let repo = InMemoryRepository::new();
    assert!(matches!(
        repo.set_default("tasks"),
        Err(Error::DatabaseNotFound(_))
    ));
    repo.create("tasks", Some(&tasks())).unwrap();
    repo.set_default("tasks").unwrap();
    assert_eq!(repo.show_default().unwrap().as_deref(), Some("tasks"));
    assert_eq!(repo.database(None).unwrap().name(), "tasks");

    repo.clear_default().unwrap();
    assert_eq!(repo.show_default().unwrap(), None);
    assert!(matches!(repo.database(None), Err(Error::NoDefaultDatabase)));
}

#[test]
fn a_replica_lists_what_the_other_shared_and_takes_it_in_at_first_use() {
    let ours = InMemoryRepository::new();
    let db = ours.create("tasks", Some(&tasks())).unwrap();
    let id = db
        .items()
        .create(
            &Kind::new("task"),
            &Change::new().set("title", "Sign-in page"),
        )
        .unwrap();
    // Dropped: its write is pushed
    drop(db);

    let theirs = ours.replica();
    assert_eq!(names(&theirs, false), [("tasks".to_owned(), false)]);
    let db = theirs.database(Some("tasks")).unwrap();
    let items: Vec<_> = db
        .items()
        .list(&Query::all())
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].id(), id);
    assert_eq!(title(&items[0]).as_deref(), Some("Sign-in page"));
    assert_eq!(names(&theirs, false), [("tasks".to_owned(), true)]);
}

#[test]
fn a_repositorys_sync_takes_every_database_it_keeps_or_its_remote_shares() {
    let ours = InMemoryRepository::new();
    let theirs = ours.replica();
    ours.create("tasks", Some(&tasks())).unwrap();
    theirs
        .create("notes", Some(&tasks()))
        .unwrap()
        .items()
        .create(&Kind::new("task"), &Change::new().set("title", "A note"))
        .unwrap();

    let synced: Vec<(String, SyncReport)> = ours
        .sync(&SyncOptions::new())
        .unwrap()
        .map(|(name, report)| (name, report.unwrap()))
        .collect();
    assert_eq!(synced.len(), 2);
    assert_eq!(synced[0].0, "notes");
    assert_eq!(synced[0].1.pulled.len(), 1, "the note");
    assert_eq!(synced[1].0, "tasks");
    assert_eq!(names(&ours, false).len(), 2);
    let notes = ours.database(Some("notes")).unwrap();
    assert_eq!(notes.items().list(&Query::all()).unwrap().count(), 1);
    drop(notes);

    let statuses: Vec<DatabaseStatus> = ours.status().unwrap().map(Result::unwrap).collect();
    assert_eq!(statuses.len(), 2);
    assert!(statuses.iter().all(|s| s.schedule == SyncSchedule::WhenDue));
    assert!(statuses.iter().all(|s| s.status.last_success.is_some()));
}

#[test]
fn a_deleted_database_is_listed_only_when_asked_for_until_restored() {
    let repo = InMemoryRepository::new();
    let db = repo.create("tasks", Some(&tasks())).unwrap();
    db.items()
        .create(&Kind::new("task"), &Change::new().set("title", "T"))
        .unwrap();
    assert_eq!(db.delete().unwrap(), 1);
    assert!(matches!(db.delete(), Err(Error::DatabaseDeleted(_))));
    assert_eq!(db.items().list(&Query::all()).unwrap().count(), 0);
    assert_eq!(names(&repo, false), []);
    assert_eq!(names(&repo, true), [("tasks".to_owned(), true)]);

    assert_eq!(db.restore().unwrap(), 1);
    assert!(matches!(db.restore(), Err(Error::DatabaseNotDeleted(_))));
    assert_eq!(db.items().list(&Query::all()).unwrap().count(), 1);
    assert_eq!(names(&repo, false), [("tasks".to_owned(), true)]);
}

#[test]
fn deleting_the_default_database_clears_the_default_and_another_leaves_it() {
    let repo = InMemoryRepository::new();
    let tasks = repo.create("tasks", None).unwrap();
    let notes = repo.create("notes", None).unwrap();
    repo.set_default("tasks").unwrap();
    notes.delete().unwrap();
    assert_eq!(repo.show_default().unwrap().as_deref(), Some("tasks"));
    tasks.delete().unwrap();
    assert_eq!(repo.show_default().unwrap(), None);
    // Restored, it isn't the default again
    tasks.restore().unwrap();
    assert_eq!(repo.show_default().unwrap(), None);
}

#[test]
fn a_repositorys_author_writes_its_databases_items() {
    let repo = InMemoryRepository::new().with_author(Author::new("Ada"));
    let db = repo.create("tasks", Some(&tasks())).unwrap();
    let id = db
        .items()
        .create(&Kind::new("task"), &Change::new().set("title", "T"))
        .unwrap();
    let item = db.items().show(&[id]).unwrap().next().unwrap().unwrap();
    assert_eq!(item.created_by().map(|a| a.name.as_str()), Some("Ada"));
}
