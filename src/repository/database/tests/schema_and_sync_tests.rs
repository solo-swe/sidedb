use std::sync::Arc;
use std::time::Duration;

use super::super::fixture_tests::{last_sync, listed_titles, schema, task, titled, titles};
use crate::clock::FakeClock;
use crate::repository::tests::repository_without_sqlite;
use crate::{
    Author, AuthorMode, Error, FieldType, HistoryQuery, InMemoryRepository, Lens, Query,
    Repository, Scalar, SchemaChange, SchemaVersion, Settings, SyncMode, SyncOptions, SyncPolicy,
    SyncSchedule, Value, VersionId,
};

#[test]
fn a_revert_sets_every_item_or_some_back_to_a_sync_or_an_items_commit() {
    let repo = repository_without_sqlite();
    let db = repo.create_with("tasks").schema(&schema()).build().unwrap();
    // Its writes a millisecond apart: two of one millisecond are one revision (ADR-007)
    let clock = Arc::new(FakeClock::at_millis(1_800_000_000_000));
    db.set_clock(clock.clone());
    let items = db.items();
    let page = items.create(&task(), &titled("Page")).unwrap();
    db.sync_with(&SyncOptions::new().now()).unwrap();
    let first = crate::Revision::Database(last_sync(&db));
    clock.advance(Duration::from_millis(1));
    items.update_latest(page, &titled("Page, again")).unwrap();
    let form = items.create(&task(), &titled("Form")).unwrap();
    db.sync_with(&SyncOptions::new().now()).unwrap();
    let second = crate::Revision::Database(last_sync(&db));

    // Every item: the one created since gets the tombstone
    let report = db.revert(&first).unwrap();
    assert_eq!((report.changed, report.deleted), (vec![page], vec![form]));
    assert_eq!(listed_titles(&items.list(&Query::all()).unwrap()), ["Page"]);
    // Some items
    let report = items.revert(&[page], &second).unwrap();
    assert_eq!((report.changed, report.deleted), (vec![page], vec![]));
    assert_eq!(titles(items.show(&[page]).unwrap()), ["Page, again"]);
    assert_eq!(items.list(&Query::all()).unwrap().entries.len(), 1);
    // One item, to its own commit
    let created = items
        .history(page, &HistoryQuery::new())
        .unwrap()
        .revisions
        .entries[0]
        .id;
    let report = items
        .revert(&[page], &crate::Revision::Item(created))
        .unwrap();
    assert_eq!(report.changed, [page]);
    assert_eq!(titles(items.show(&[page]).unwrap()), ["Page"]);
    // An item's revision with other than one item; an item's revision to a database
    for ids in [vec![], vec![page, form]] {
        assert!(matches!(
            items.revert(&ids, &crate::Revision::Item(created)),
            Err(Error::InvalidArgument(_))
        ));
    }
    assert!(matches!(
        db.revert(&crate::Revision::Item(created)),
        Err(Error::InvalidArgument(_))
    ));
}

#[test]
fn a_database_opens_at_a_schema_version_it_keeps_and_reads_and_writes_through_the_lenses() {
    let repo = repository_without_sqlite();
    let db = repo.create_with("tasks").schema(&schema()).build().unwrap();
    let first = db.schema().show(None).unwrap().version.unwrap();
    let page = db.items().create(&task(), &titled("Page")).unwrap();
    let second = db
        .schema()
        .update(
            &SchemaChange::new(Lens::new().rename_field("task", "title", "name"))
                .parent(first.clone()),
        )
        .unwrap();

    let old = db.at_schema(&first).unwrap();
    assert_eq!(
        old.schema().show(None).unwrap().version,
        Some(first.clone())
    );
    assert_eq!(titles(old.items().show(&[page]).unwrap()), ["Page"]);
    old.items()
        .update_latest(page, &titled("Page, renamed"))
        .unwrap();
    // The head reads it under its own name; the database stays at its head
    let item = db.items().show(&[page]).unwrap().next().unwrap().unwrap();
    assert_eq!(
        item.field("name"),
        Some(&Value::Scalar(Scalar::String("Page, renamed".into())))
    );
    assert_eq!(db.schema().show(None).unwrap().version, Some(second));

    let unknown: VersionId = "0123456789abcdef0123456789abcdef".parse().unwrap();
    assert!(matches!(
        db.at_schema(&unknown),
        Err(Error::UnknownSchemaVersion(found)) if found == unknown
    ));
    // The past stays read-only at any version
    db.sync_with(&SyncOptions::new().now()).unwrap();
    let synced = crate::Revision::Database(last_sync(&db));
    let past = db.at(&synced).unwrap().at_schema(&first).unwrap();
    assert_eq!(
        titles(past.items().show(&[page]).unwrap()),
        ["Page, renamed"]
    );
    assert!(matches!(
        past.items().update_latest(page, &titled("No")),
        Err(Error::ReadOnly)
    ));
}

#[test]
fn a_schema_version_the_database_keeps_adds_nothing() {
    let repo = repository_without_sqlite();
    let db = repo.create("tasks").unwrap();
    let first = db.schema().update(&schema()).unwrap();
    assert_eq!(db.schema().update(&schema()).unwrap(), first);
}

#[test]
fn a_schemas_versions_are_listed_each_after_its_parent_and_each_shown_in_full() {
    let repo = repository_without_sqlite();
    let db = repo.create("tasks").unwrap();
    // No schema yet: no versions, no kinds
    assert_eq!(db.schema().list().unwrap().count(), 0);
    let none = db.schema().show(None).unwrap();
    assert_eq!((none.version.as_ref(), none.kinds().count()), (None, 0));

    let first = db.schema().update(&schema()).unwrap();
    let lens = Lens::new().add_field("task", "due", FieldType::Scalar, None);
    let second = db
        .schema()
        .update(&SchemaChange::new(lens.clone()).parent(first.clone()))
        .unwrap();
    let versions: Vec<SchemaVersion> = db.schema().list().unwrap().map(Result::unwrap).collect();
    assert_eq!(versions.len(), 2);
    assert_eq!(
        (
            &versions[0].id,
            &versions[0].parent,
            &versions[0].lens,
            versions[0].head
        ),
        (&first, &None, &None, false)
    );
    assert_eq!(
        (
            &versions[1].id,
            versions[1].parent.as_ref(),
            versions[1].lens.as_ref(),
            versions[1].head
        ),
        (&second, Some(&first), Some(&lens), true)
    );

    // At the version it reads at, or at another it keeps
    let head = db.schema().show(None).unwrap();
    assert_eq!(head.version.as_ref(), Some(&second));
    assert_eq!(head.kinds().collect::<Vec<_>>(), ["task"]);
    let at_first = db.schema().show(Some(&first)).unwrap();
    assert_eq!(at_first.first_schema(), schema());
    let json = serde_json::to_string(&head.first_schema()).unwrap();
    assert!(json.contains("\"due\":\"scalar\""), "{json}");
    assert!(
        !serde_json::to_string(&at_first)
            .unwrap()
            .contains("\"due\"")
    );
    // A new database made with it starts where the version is
    let copy = repo
        .create_with("copy")
        .schema(&head.first_schema())
        .build()
        .unwrap();
    assert_eq!(
        copy.schema().show(None).unwrap().first_schema(),
        head.first_schema()
    );
    let unknown: VersionId = "0123456789abcdef0123456789abcdef".parse().unwrap();
    assert!(matches!(
        db.schema().show(Some(&unknown)),
        Err(Error::UnknownSchemaVersion(found)) if found == unknown
    ));
}

#[test]
fn a_sync_runs_when_due_or_now_and_a_dropped_database_pushes_its_writes() {
    let ours = repository_without_sqlite();
    let db = ours.create_with("tasks").schema(&schema()).build().unwrap();
    // Its schema is a write no sync pushed; then nothing is due until another
    let report = db.sync().unwrap().unwrap();
    assert!(report.pulled.is_empty() && report.pushed.is_empty());
    assert!(db.sync().unwrap().is_none());

    let id = db.items().create(&task(), &titled("A")).unwrap();
    let status = db.status().unwrap();
    assert_eq!(status.name, "tasks");
    assert_eq!(status.schedule, SyncSchedule::WhenDue);
    assert!(status.status.pending_writes);
    // A write no sync pushed is due at once
    let report = db.sync().unwrap().unwrap();
    assert_eq!(report.pushed, [id]);
    assert!(!db.status().unwrap().status.pending_writes);

    // Now: whatever the schedule
    let by_hand = SyncOptions::new().now().message("by hand");
    let report = db.sync_with(&by_hand).unwrap().unwrap();
    assert_eq!(report.pushed, []);

    // Asked, a database whose setting is manual syncs when due as any does
    db.update(&Settings::new().sync(SyncMode::Manual)).unwrap();
    assert!(db.sync().unwrap().is_none());
    let asked = db.items().create(&task(), &titled("Asked")).unwrap();
    assert_eq!(db.sync().unwrap().unwrap().pushed, [asked]);
    db.update(&Settings::new().sync(SyncMode::Scheduled))
        .unwrap();

    let other = db.items().create(&task(), &titled("B")).unwrap();
    drop(db);
    let theirs = ours.replica();
    let db = theirs.database("tasks").unwrap();
    assert_eq!(db.items().show(&[other]).unwrap().count(), 1);
}

#[test]
fn a_database_writes_as_its_author() {
    let repo = repository_without_sqlite();
    let db = repo
        .create_with("tasks")
        .schema(&schema())
        .build()
        .unwrap()
        .with_author(Author::new("Ada").email("ada@example.com"));
    let id = db.items().create(&task(), &titled("A")).unwrap();
    let item = db.items().show(&[id]).unwrap().next().unwrap().unwrap();
    assert_eq!(
        item.created_by().and_then(|a| a.email.as_deref()),
        Some("ada@example.com")
    );

    // The name alone from then on, and both again when it says so
    db.update(&Settings::new().author_mode(AuthorMode::NameOnly))
        .unwrap();
    let named = db.items().create(&task(), &titled("B")).unwrap();
    db.update(&Settings::new().author_mode(AuthorMode::Full))
        .unwrap();
    let whole = db.items().create(&task(), &titled("C")).unwrap();
    let emails: Vec<Option<String>> = db
        .items()
        .show(&[named, whole])
        .unwrap()
        .map(|item| item.unwrap().created_by().and_then(|a| a.email.clone()))
        .collect();
    assert_eq!(emails, [None, Some("ada@example.com".to_owned())]);
}

#[test]
fn a_database_shows_its_items_replica_schema_settings_and_syncing() {
    let repo = repository_without_sqlite();
    let db = repo.create_with("tasks").schema(&schema()).build().unwrap();
    db.items().create(&task(), &titled("A")).unwrap();
    let info = db.show().unwrap();
    assert_eq!(
        (info.summary.name.as_str(), info.summary.items),
        ("tasks", 1)
    );
    assert!(info.schema_version.is_some());
    assert_eq!(
        (info.sync, info.policy, info.author_mode),
        (SyncMode::Scheduled, SyncPolicy::default(), AuthorMode::Full)
    );
    assert_eq!(info.status.schedule, SyncSchedule::WhenDue);
    assert!(info.status.status.next_due.is_some());
    // Each replica its own
    drop(db);
    let theirs = repo.replica();
    theirs
        .sync_with(&SyncOptions::new().now())
        .unwrap()
        .for_each(drop);
    let their_db = theirs.database("tasks").unwrap();
    assert_ne!(their_db.show().unwrap().replica, info.replica);
    assert_eq!(
        repo.database("tasks").unwrap().show().unwrap().replica,
        info.replica
    );
}

#[test]
fn settings_change_what_they_name_and_stay_with_this_replica() {
    let ours = repository_without_sqlite();
    let db = ours.create("tasks").unwrap();
    let policy = SyncPolicy::default()
        .every(Duration::from_secs(300))
        .after_write(Duration::from_secs(2))
        .backoff_cap(Duration::from_mins(10));
    let info = db
        .update(
            &Settings::new()
                .sync(SyncMode::Manual)
                .sync_every(Duration::from_secs(300))
                .sync_after_write(Duration::from_secs(2))
                .backoff_cap(Duration::from_mins(10)),
        )
        .unwrap();
    assert_eq!((info.sync, info.policy), (SyncMode::Manual, policy));
    // Set before any sync: a database never synced, due at once, isn't synced by being set to manual
    assert_eq!(info.status.status.last_success, None);
    // A manual database syncs only when asked: nothing is due, and nothing it wrote is pushed when it is dropped
    assert_eq!(info.status.schedule, SyncSchedule::WhenAsked);
    assert_eq!(info.status.status.next_due, None);
    db.schema().update(&schema()).unwrap();
    let id = db.items().create(&task(), &titled("A")).unwrap();
    drop(db);
    let theirs = ours.replica();
    assert_eq!(names(&theirs), Vec::<String>::new());

    // What isn't named stays; a schedule that doesn't hold changes nothing
    let db = ours.database("tasks").unwrap();
    let info = db
        .update(&Settings::new().sync(SyncMode::Scheduled))
        .unwrap();
    assert_eq!((info.sync, info.policy), (SyncMode::Scheduled, policy));
    assert!(matches!(
        db.update(&Settings::new().sync_every(Duration::from_secs(1))),
        Err(Error::InvalidPolicy(_))
    ));
    assert_eq!(db.show().unwrap().policy, policy);
    // Scheduled again: what it wrote is pushed when it is dropped
    drop(db);
    assert_eq!(names(&theirs), ["tasks"]);
    let their_db = theirs.database("tasks").unwrap();
    assert_eq!(their_db.items().show(&[id]).unwrap().count(), 1);
    // Their settings are their own
    assert_eq!(their_db.show().unwrap().sync, SyncMode::Scheduled);
    assert_eq!(their_db.show().unwrap().policy, SyncPolicy::default());
}

fn names(repo: &InMemoryRepository) -> Vec<String> {
    repo.databases(false)
        .unwrap()
        .map(|summary| summary.unwrap().name)
        .collect()
}
