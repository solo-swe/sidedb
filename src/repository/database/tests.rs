use crate::api::{Database, Events, InMemoryRepository, Items, Repository, Schema, SyncOptions};
use crate::{
    Author, Change, Direction, Error, EventQuery, EventRule, FieldType, Item, ItemId, Kind,
    KindSchema, Query, Scalar, SchemaChange, SyncSchedule, Value, Width,
};
use crate::{AuthorMode, Lens, SchemaVersion, Settings, SyncMode, SyncPolicy, VersionId};
use std::time::Duration;

fn schema() -> SchemaChange {
    SchemaChange::first().kind(
        "task",
        KindSchema::new()
            .field("title", FieldType::Scalar)
            .field("status", FieldType::Scalar)
            .field("sprint", FieldType::Scalar)
            .index("status")
            .search("title")
            .link("depends_on", ["task"])
            .event(
                "finished",
                EventRule::new(
                    "has(item.fields.status) && item.fields.status == 'done'",
                    "1000",
                )
                .group("has(item.fields.sprint) ? item.fields.sprint : null"),
            ),
    )
}

fn task() -> Kind {
    Kind::new("task")
}

fn titled(title: &str) -> Change {
    Change::new().set("title", title)
}

fn title(item: &Item) -> Option<String> {
    match item.field("title") {
        Some(Value::Scalar(Scalar::String(title))) => Some(title.clone()),
        _ => None,
    }
}

fn titles(items: impl Iterator<Item = crate::Result<Item>>) -> Vec<String> {
    items.map(|item| title(&item.unwrap()).unwrap()).collect()
}

#[test]
fn items_are_written_read_listed_searched_and_linked() {
    let repo = InMemoryRepository::new();
    let db = repo.create("tasks", Some(&schema())).unwrap();
    let items = db.items();
    let page = items.create(&task(), &titled("Sign-in page")).unwrap();
    let form = items
        .create(
            &task(),
            &titled("Sign-in form")
                .set("status", "open")
                .link("depends_on", page),
        )
        .unwrap();
    items
        .update(
            page,
            &Change::new().set("status", "done").message("finish it"),
        )
        .unwrap();

    assert_eq!(
        titles(items.show(&[form, page]).unwrap()),
        ["Sign-in form", "Sign-in page"]
    );
    assert_eq!(
        titles(items.list(&Query::all().eq("status", "done")).unwrap()),
        ["Sign-in page"]
    );
    assert_eq!(items.list(&Query::all()).unwrap().count(), 2);
    assert_eq!(items.search("form").unwrap().count(), 1);
    let edges = items
        .links(page, Some("depends_on"), Direction::Incoming)
        .unwrap();
    assert_eq!(edges.len(), 1);
    assert_eq!(edges[0].from, form);

    let history = items.history(page).unwrap();
    assert_eq!(history.commits.len(), 2);
    assert_eq!(history.commits[1].message.as_deref(), Some("finish it"));
    items.trim(page).unwrap();
    // A change of nothing creates an item with no fields
    let empty = items.create(&task(), &Change::default()).unwrap();
    assert_eq!(
        title(&items.show(&[empty]).unwrap().next().unwrap().unwrap()),
        None
    );
}

#[test]
fn an_item_the_database_lacks_is_refused_where_it_is_named() {
    let repo = InMemoryRepository::new();
    let db = repo.create("tasks", Some(&schema())).unwrap();
    let items = db.items();
    let missing = ItemId::generate();
    let shown: Vec<_> = items.show(&[missing]).unwrap().collect();
    assert!(matches!(&shown[..], [Err(Error::ItemNotFound(id))] if *id == missing));
    assert!(matches!(
        items.history(missing),
        Err(Error::ItemNotFound(_))
    ));
    assert!(matches!(items.trim(missing), Err(Error::ItemNotFound(_))));
    assert!(matches!(
        items.update(missing, &titled("T")),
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
    let repo = InMemoryRepository::new();
    let db = repo.create("tasks", Some(&schema())).unwrap();
    let items = db.items();
    let a = items.create(&task(), &titled("A")).unwrap();
    let b = items.create(&task(), &titled("B")).unwrap();

    items.delete(&[a, b], Some("not needed")).unwrap();
    let shown: Vec<Item> = items.show(&[a, b]).unwrap().map(Result::unwrap).collect();
    assert!(shown.iter().all(Item::is_deleted));
    assert_eq!(
        items.history(a).unwrap().commits[1].message.as_deref(),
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
    assert_eq!(items.history(a).unwrap().commits[2].message, None);
}

#[test]
fn events_are_listed_and_counted_in_buckets_whole_or_by_group() {
    let repo = InMemoryRepository::new();
    let db = repo.create("tasks", Some(&schema())).unwrap();
    for (title, sprint) in [("A", Some("s1")), ("B", Some("s1")), ("C", None)] {
        let change = titled(title).set("status", "done");
        let change = match sprint {
            Some(sprint) => change.set("sprint", sprint),
            None => change,
        };
        db.items().create(&task(), &change).unwrap();
    }
    let events = db.events();
    assert_eq!(events.list(&EventQuery::new()).unwrap().count(), 3);

    let second = Width::try_from(std::time::Duration::from_secs(1)).unwrap();
    assert_eq!(second.as_millis().get(), 1000);
    let whole = events.count(&EventQuery::new(), second).unwrap();
    assert_eq!(whole.len(), 1);
    assert_eq!(
        (whole[0].bucket, whole[0].group.as_str(), whole[0].count),
        (1000, "", 3)
    );

    let by_group = events.count(&EventQuery::new().by_group(), second).unwrap();
    assert_eq!(by_group.len(), 1);
    assert_eq!((by_group[0].group.as_str(), by_group[0].count), ("s1", 2));

    // A width is a whole number of milliseconds from 1: none under one, none past u64's
    for duration in [
        std::time::Duration::ZERO,
        std::time::Duration::from_micros(10),
        std::time::Duration::MAX,
    ] {
        assert!(matches!(
            Width::try_from(duration),
            Err(Error::InvalidArgument(_))
        ));
    }
    let millisecond = Width::from_millis(std::num::NonZeroU64::MIN);
    assert_eq!(
        events.count(&EventQuery::new(), millisecond).unwrap().len(),
        1
    );
}

#[test]
fn an_import_writes_every_line_in_one_transaction_or_none() {
    let repo = InMemoryRepository::new();
    let db = repo.create("tasks", Some(&schema())).unwrap();
    let items = db.items();
    let page = items.create(&task(), &titled("Sign-in page")).unwrap();
    let lines = format!(
        "{{\"create\": \"task\", \"ops\": [{{\"op\": \"set\", \"field\": \"title\", \"value\": \"Form\"}}, {{\"op\": \"link\", \"rel\": \"depends_on\", \"target\": \"{page}\"}}]}}

{{\"update\": \"{page}\", \"ops\": [{{\"op\": \"set\", \"field\": \"status\", \"value\": \"done\"}}], \"message\": \"shipped\"}}
"
    );
    let ids = items.import(&mut lines.as_bytes()).unwrap();
    assert_eq!(ids.len(), 2);
    assert_eq!(ids[1], page);
    assert_eq!(titles(items.show(&[ids[0]]).unwrap()), ["Form"]);
    assert_eq!(
        items.links(page, None, Direction::Incoming).unwrap()[0].from,
        ids[0]
    );
    assert_eq!(
        titles(items.list(&Query::all().eq("status", "done")).unwrap()),
        ["Sign-in page"]
    );

    // A line that isn't a change, or one the schema refuses: nothing is written
    let before = items.list(&Query::all()).unwrap().count();
    let malformed = "{\"create\": \"task\"}\n\n{\"create\": \"task\", \"update\": \"x\"}\n";
    assert!(matches!(
        items.import(&mut malformed.as_bytes()),
        Err(Error::MalformedChange { line: Some(3), .. })
    ));
    let refused = "{\"create\": \"task\"}\n{\"create\": \"bug\"}\n";
    assert!(items.import(&mut refused.as_bytes()).is_err());
    assert_eq!(items.list(&Query::all()).unwrap().count(), before);
    // What can't be read
    assert!(matches!(items.import(&mut Unreadable), Err(Error::Io(_))));
    // Nothing to write
    assert_eq!(items.import(&mut "\n \n".as_bytes()).unwrap(), []);
}

struct Unreadable;

impl std::io::Read for Unreadable {
    fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
        Err(std::io::Error::other("unreadable"))
    }
}

#[test]
fn a_schema_version_the_database_keeps_adds_nothing() {
    let repo = InMemoryRepository::new();
    let db = repo.create("tasks", None).unwrap();
    let first = db.schema().update(&schema()).unwrap();
    assert_eq!(db.schema().update(&schema()).unwrap(), first);
}

#[test]
fn a_schemas_versions_are_listed_each_after_its_parent_and_each_shown_in_full() {
    let repo = InMemoryRepository::new();
    let db = repo.create("tasks", None).unwrap();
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
    let copy = repo.create("copy", Some(&head.first_schema())).unwrap();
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
fn a_sync_runs_now_or_only_when_due_and_a_dropped_database_pushes_its_writes() {
    let ours = InMemoryRepository::new();
    let db = ours.create("tasks", Some(&schema())).unwrap();
    // Its first method synced: nothing is due until a write
    let report = db.sync(&SyncOptions::new().if_due()).unwrap();
    assert!(report.pulled.is_empty() && report.pushed.is_empty());

    let id = db.items().create(&task(), &titled("A")).unwrap();
    let status = db.status().unwrap();
    assert_eq!(status.name, "tasks");
    assert_eq!(status.schedule, SyncSchedule::WhenDue);
    assert!(status.status.pending_writes);
    // A write no sync pushed is due at once
    let report = db.sync(&SyncOptions::new().if_due()).unwrap();
    assert_eq!(report.pushed, [id]);
    assert!(!db.status().unwrap().status.pending_writes);

    // Now: whatever the schedule
    let report = db.sync(&SyncOptions::new().message("by hand")).unwrap();
    assert_eq!(report.pushed, []);

    let other = db.items().create(&task(), &titled("B")).unwrap();
    drop(db);
    let theirs = ours.replica();
    let db = theirs.database(Some("tasks")).unwrap();
    assert_eq!(db.items().show(&[other]).unwrap().count(), 1);
}

#[test]
fn a_clones_database_syncs_through_its_ref_on_the_remote_its_configuration_names() {
    use crate::sync::git::scripted::{ScriptedGit, prints};
    let git = ScriptedGit::default();
    let origin = super::Origin::Git(std::sync::Arc::new(git.clone()));
    let config = ["config", "--list", "-z"];
    // A remote: its transport, by the author and with the message given
    git.expect(&config, prints("remote.origin.url\n/srv/x.git\0"));
    git.expect(&["check-ref-format", "refs/sidedb/db/tasks"], prints(""));
    git.expect(
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        prints("/srv/clone/.git\n"),
    );
    let transport = origin
        .transport("tasks", Some(&Author::new("Ada")), Some("by hand"))
        .unwrap()
        .unwrap();
    assert_eq!(transport.last_commit(), None);
    // None: the name of the one it lacks
    git.expect(&config, prints(""));
    assert!(matches!(
        origin.transport("tasks", None, None).unwrap(),
        Err(remote) if remote == "origin"
    ));
    git.assert_done();
}

#[test]
fn a_database_writes_as_its_author() {
    let repo = InMemoryRepository::new();
    let db = repo
        .create("tasks", Some(&schema()))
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
    let repo = InMemoryRepository::new();
    let db = repo.create("tasks", Some(&schema())).unwrap();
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
    theirs.sync(&SyncOptions::new()).unwrap().for_each(drop);
    let their_db = theirs.database(Some("tasks")).unwrap();
    assert_ne!(their_db.show().unwrap().replica, info.replica);
    assert_eq!(
        repo.database(Some("tasks"))
            .unwrap()
            .show()
            .unwrap()
            .replica,
        info.replica
    );
}

#[test]
fn settings_change_what_they_name_and_stay_with_this_replica() {
    let ours = InMemoryRepository::new();
    let db = ours.create("tasks", Some(&schema())).unwrap();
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
    // A manual database syncs only when asked: nothing is due, and nothing it wrote is pushed when it is dropped
    assert_eq!(info.status.schedule, SyncSchedule::WhenAsked);
    assert_eq!(info.status.status.next_due, None);
    let id = db.items().create(&task(), &titled("A")).unwrap();
    drop(db);
    let theirs = ours.replica();
    assert_eq!(names(&theirs), Vec::<String>::new());

    // What isn't named stays; a schedule that doesn't hold changes nothing
    let db = ours.database(Some("tasks")).unwrap();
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
    let their_db = theirs.database(Some("tasks")).unwrap();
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
