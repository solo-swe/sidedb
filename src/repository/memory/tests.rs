use super::*;
use crate::repository::tests::repository_without_sqlite;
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
    assert_eq!(repo.databases(true).unwrap().count(), 0);
    assert!(matches!(
        repo.database("tasks"),
        Err(Error::DatabaseNotFound(name)) if name == "tasks"
    ));
    assert!(matches!(
        repo.default_database(),
        Err(Error::NoDefaultDatabase)
    ));
    assert_eq!(repo.status().unwrap().count(), 0);
    assert_eq!(
        repo.sync_with(&SyncOptions::new().now()).unwrap().count(),
        0
    );
}

#[test]
fn a_database_is_created_once_and_a_refused_schema_creates_none() {
    let repo = repository_without_sqlite();
    let db = repo.create_with("tasks").schema(&tasks()).build().unwrap();
    assert_eq!(db.name(), "tasks");
    drop(db);
    assert!(matches!(
        repo.create("tasks"),
        Err(Error::DatabaseExists(name)) if name == "tasks"
    ));

    // A lens on a database with no schema is refused, and leaves nothing behind
    let lens = SchemaChange::new(Lens::new().add_field("task", "notes", FieldType::Text, None));
    assert!(matches!(
        repo.create_with("notes").schema(&lens).build(),
        Err(Error::SchemaChangeRefused(_))
    ));
    // Without a schema, a database is created empty
    repo.create("empty").unwrap();
    assert_eq!(
        names(&repo, false),
        [("empty".to_owned(), true), ("tasks".to_owned(), true)]
    );
}

#[test]
fn a_check_is_of_a_database_it_keeps() {
    let repo = repository_without_sqlite();
    assert_eq!(repo.check_all().unwrap().count(), 0);
    let db = repo.create_with("tasks").schema(&tasks()).build().unwrap();
    db.items()
        .create(&Kind::new("task"), &Change::new().set("title", "T"))
        .unwrap();
    repo.create("notes").unwrap();
    let report = repo.check("tasks").unwrap();
    assert_eq!(report.database.as_deref(), Some("tasks"));
    assert!(report.findings.is_empty(), "{report}");
    let checked: Vec<_> = repo.check_all().unwrap().map(|r| r.database).collect();
    assert_eq!(
        checked,
        [Some("notes".to_owned()), Some("tasks".to_owned())]
    );
    assert!(matches!(
        repo.check("ghost"),
        Err(Error::DatabaseNotFound(name)) if name == "ghost"
    ));
}

#[test]
fn the_default_database_is_one_it_keeps_until_cleared() {
    let repo = repository_without_sqlite();
    assert!(matches!(
        repo.set_default("tasks"),
        Err(Error::DatabaseNotFound(_))
    ));
    repo.create_with("tasks").schema(&tasks()).build().unwrap();
    repo.set_default("tasks").unwrap();
    assert_eq!(repo.show_default().unwrap().as_deref(), Some("tasks"));
    assert_eq!(repo.default_database().unwrap().name(), "tasks");
    let with_options = repo.default_database_with().sync(SyncControl::Manual);
    assert_eq!(with_options.build().unwrap().name(), "tasks");

    repo.clear_default().unwrap();
    assert_eq!(repo.show_default().unwrap(), None);
    assert!(matches!(
        repo.default_database(),
        Err(Error::NoDefaultDatabase)
    ));
    assert!(matches!(
        repo.default_database_with().build(),
        Err(Error::NoDefaultDatabase)
    ));
}

#[test]
fn a_database_made_or_opened_as_manual_is_never_synced_by_its_handle() {
    let repo = repository_without_sqlite();
    let made = repo
        .create_with("tasks")
        .schema(&tasks())
        .sync(SyncControl::Manual)
        .build()
        .unwrap();
    // Never synced, which makes a sync due, and with its schema to push: nor when it is dropped
    assert_eq!(made.items().count(&Query::all()).unwrap(), 0);
    drop(made);
    let opened = repo
        .database_with("tasks")
        .sync(SyncControl::Manual)
        .build()
        .unwrap();
    let status = opened.status().unwrap();
    assert_eq!(status.status.last_success, None);
    assert!(status.status.pending_writes);
    // The database's own schedule is as it was
    assert_eq!(status.schedule, SyncSchedule::WhenDue);
    assert!(matches!(
        repo.database_with("notes").build(),
        Err(Error::DatabaseNotFound(name)) if name == "notes"
    ));
}

#[test]
fn listing_databases_or_their_status_leaves_a_manual_handles_write_pending() {
    let ours = repository_without_sqlite();
    let theirs = ours.replica();
    let manual = ours
        .create_with("tasks")
        .schema(&tasks())
        .sync(SyncControl::Manual)
        .build()
        .unwrap();
    let write = |title: &str| {
        let change = Change::new().set("title", title);
        manual.items().create(&Kind::new("task"), &change).unwrap();
    };
    let pending = || {
        let statuses = ours.status().unwrap();
        let pending: Vec<bool> = statuses
            .map(|status| status.unwrap().status.pending_writes)
            .collect();
        pending
    };

    write("Before its first sync");
    for _ in 0..2 {
        assert_eq!(pending(), [true]);
        assert_eq!(names(&ours, true), [("tasks".to_owned(), true)]);
    }
    assert_eq!(names(&theirs, true), []);

    manual.sync().unwrap();
    assert_eq!(pending(), [false]);
    let copy = theirs.database("tasks").unwrap();
    let copied = || {
        copy.sync_with(&SyncOptions::new().now()).unwrap();
        copy.items().count(&Query::all()).unwrap()
    };
    assert_eq!(copied(), 1);

    write("After it");
    for _ in 0..2 {
        assert_eq!(pending(), [true]);
        assert_eq!(names(&ours, true), [("tasks".to_owned(), true)]);
    }
    assert_eq!(copied(), 1);
    manual.sync_with(&SyncOptions::new().now()).unwrap();
    assert_eq!(pending(), [false]);
    assert_eq!(copied(), 2);
}

#[test]
fn a_database_whose_schema_is_refused_is_never_shared() {
    let lens = SchemaChange::new(Lens::new().add_field("task", "notes", FieldType::Text, None));
    for control in [SyncControl::Managed, SyncControl::Manual] {
        let ours = repository_without_sqlite();
        let refused = ours.create_with("tasks").schema(&lens).sync(control);
        assert!(matches!(
            refused.build(),
            Err(Error::SchemaChangeRefused(_))
        ));
        assert_eq!(names(&ours, true), [], "{control:?}");
        assert_eq!(names(&ours.replica(), true), [], "{control:?}");
    }
}

#[test]
fn a_replica_lists_what_the_other_shared_and_takes_it_in_at_first_use() {
    let ours = repository_without_sqlite();
    let db = ours.create_with("tasks").schema(&tasks()).build().unwrap();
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
    let db = theirs.database("tasks").unwrap();
    let items: Vec<_> = db.items().list(&Query::all()).unwrap().entries;
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].id(), id);
    assert_eq!(title(&items[0]).as_deref(), Some("Sign-in page"));
    assert_eq!(names(&theirs, false), [("tasks".to_owned(), true)]);
}

#[test]
fn a_repositorys_sync_takes_every_database_it_keeps_or_its_remote_shares() {
    let ours = repository_without_sqlite();
    let theirs = ours.replica();
    ours.create_with("tasks").schema(&tasks()).build().unwrap();
    theirs
        .create_with("notes")
        .schema(&tasks())
        .build()
        .unwrap()
        .items()
        .create(&Kind::new("task"), &Change::new().set("title", "A note"))
        .unwrap();

    let synced: Vec<(String, SyncReport)> = ours
        .sync_with(&SyncOptions::new().now())
        .unwrap()
        .map(|(name, report)| (name, report.unwrap().unwrap()))
        .collect();
    // Synced just now: none is due
    let due = ours.sync().unwrap();
    assert_eq!(
        due.filter(|(_, report)| matches!(report, Ok(None))).count(),
        2
    );
    assert_eq!(synced.len(), 2);
    assert_eq!(synced[0].0, "notes");
    assert_eq!(synced[0].1.pulled.len(), 1, "the note");
    assert_eq!(synced[1].0, "tasks");
    assert_eq!(names(&ours, false).len(), 2);
    let notes = ours.database("notes").unwrap();
    assert_eq!(notes.items().count(&Query::all()).unwrap(), 1);
    drop(notes);

    let statuses: Vec<DatabaseStatus> = ours.status().unwrap().map(Result::unwrap).collect();
    assert_eq!(statuses.len(), 2);
    assert!(statuses.iter().all(|s| s.schedule == SyncSchedule::WhenDue));
    assert!(statuses.iter().all(|s| s.status.last_success.is_some()));
}

#[test]
fn a_deleted_database_is_listed_only_when_asked_for_until_restored() {
    let repo = repository_without_sqlite();
    let db = repo.create_with("tasks").schema(&tasks()).build().unwrap();
    db.items()
        .create(&Kind::new("task"), &Change::new().set("title", "T"))
        .unwrap();
    assert_eq!(db.delete().unwrap(), 1);
    assert!(matches!(db.delete(), Err(Error::DatabaseDeleted(_))));
    assert_eq!(db.items().count(&Query::all()).unwrap(), 0);
    assert_eq!(names(&repo, false), []);
    assert_eq!(names(&repo, true), [("tasks".to_owned(), true)]);

    assert_eq!(db.restore().unwrap(), 1);
    assert!(matches!(db.restore(), Err(Error::DatabaseNotDeleted(_))));
    assert_eq!(db.items().count(&Query::all()).unwrap(), 1);
    assert_eq!(names(&repo, false), [("tasks".to_owned(), true)]);
}

#[test]
fn deleting_the_default_database_clears_the_default_and_another_leaves_it() {
    let repo = repository_without_sqlite();
    let tasks = repo.create("tasks").unwrap();
    let notes = repo.create("notes").unwrap();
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
    let repo = repository_without_sqlite().with_author(Author::new("Ada"));
    let db = repo.create_with("tasks").schema(&tasks()).build().unwrap();
    let id = db
        .items()
        .create(&Kind::new("task"), &Change::new().set("title", "T"))
        .unwrap();
    let item = db.items().show(&[id]).unwrap().next().unwrap().unwrap();
    assert_eq!(item.created_by().map(|a| a.name.as_str()), Some("Ada"));
}
