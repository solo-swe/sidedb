use crate::{
    Author, Change, CountQuery, Database, Direction, Error, EventQuery, EventRule, Events,
    FieldType, HistoryQuery, InMemoryRepository, Item, ItemId, Items, Kind, KindSchema, LogQuery,
    LoroSqliteDatabase, Order, Query, Repository, Scalar, Schema, SchemaChange, SearchQuery,
    SyncOptions, SyncSchedule, Value, Width,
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

/// The ID of the database's latest sync.
fn last_sync(db: &LoroSqliteDatabase) -> String {
    let log = db.log(&LogQuery::new().limit(1)).unwrap();
    log.entries[0].id.clone()
}

fn listed_titles(page: &crate::Page<Item>) -> Vec<String> {
    page.entries
        .iter()
        .map(|item| title(item).unwrap())
        .collect()
}

#[test]
fn items_are_written_read_listed_searched_and_linked() {
    let repo = InMemoryRepository::new();
    let db = repo.create_with("tasks").schema(&schema()).build().unwrap();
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
        listed_titles(&items.list(&Query::all().eq("status", "done")).unwrap()),
        ["Sign-in page"]
    );
    assert_eq!(items.list(&Query::all()).unwrap().entries.len(), 2);
    let found = items.search(&SearchQuery::new("form")).unwrap();
    assert_eq!(listed_titles(&found), ["Sign-in form"]);
    // A page of a search goes on as a list's does
    let both = SearchQuery::new("sign").limit(1);
    let first = items.search(&both).unwrap();
    let rest = items.search(&both.after(first.next.unwrap())).unwrap();
    assert_eq!((first.entries.len(), rest.entries.len()), (1, 1));
    assert_ne!(first.entries[0].id(), rest.entries[0].id());
    assert_eq!(rest.next, None);
    // An iterator outlives what it was asked with
    let ids = vec![page];
    let shown = items.show(&ids).unwrap();
    drop(ids);
    assert_eq!(shown.count(), 1);
    let events = db.events().list(&EventQuery::new()).unwrap();
    assert_eq!(events.entries.len(), 1);
    let edges = items
        .links(page, Some("depends_on"), Direction::Incoming)
        .unwrap();
    assert_eq!(edges.len(), 1);
    assert_eq!(edges[0].from, form);

    let history = items.history(page, &HistoryQuery::new()).unwrap();
    assert_eq!(history.revisions.entries.len(), 2);
    assert_eq!(
        history.revisions.entries[1].message.as_deref(),
        Some("finish it")
    );
    // A page of it, with what its revision changed, and where the next one starts
    let latest = HistoryQuery::new().newest_first().limit(1);
    let last = items.history(page, &latest).unwrap().revisions;
    assert_eq!(last.entries, history.revisions.entries[1..]);
    assert_eq!(last.entries[0].changed, Some(vec!["status".to_owned()]));
    let next = last.next.unwrap();
    let first = items.history(page, &latest.clone().after(next.clone()));
    let first = first.unwrap().revisions;
    assert_eq!(first.entries, history.revisions.entries[..1]);
    assert_eq!(first.next, None);
    for refused in [
        items.history(form, &latest.after(next)),
        items.history(page, &HistoryQuery::new().limit(0)),
    ] {
        assert!(
            matches!(refused, Err(Error::InvalidArgument(_))),
            "{refused:?}"
        );
    }
    items.trim(page).unwrap();
    // A change of nothing creates an item with no fields
    let empty = items.create(&task(), &Change::default()).unwrap();
    assert_eq!(
        title(&items.show(&[empty]).unwrap().next().unwrap().unwrap()),
        None
    );
}

#[test]
fn ids_and_a_count_are_of_what_the_list_lists_answered_from_the_index() {
    let repo = InMemoryRepository::new();
    let db = repo.create_with("tasks").schema(&schema()).build().unwrap();
    let items = db.items();
    let listed = |query: &Query| -> Vec<ItemId> {
        items
            .list(query)
            .unwrap()
            .into_iter()
            .map(|item| item.id())
            .collect()
    };
    let (none, one) = (
        Query::all().eq("status", "blocked"),
        Query::all().eq("status", "done"),
    );
    let queries = [
        Query::all(),
        none.clone(),
        one.clone(),
        Query::kind("task").limit(2),
        Query::all().with_deleted(),
        Query::all().order(crate::Order::CreationNewestFirst),
    ];
    // Empty, then with items: one done, one deleted, three open
    for query in &queries {
        assert_eq!(items.ids(query).unwrap().entries, []);
        assert_eq!(items.count(query).unwrap(), 0);
    }
    let created: Vec<ItemId> = ["a", "b", "c", "d", "e"]
        .into_iter()
        .map(|t| {
            items
                .create(&task(), &titled(t).set("status", "open"))
                .unwrap()
        })
        .collect();
    items
        .update(created[0], &Change::new().set("status", "done"))
        .unwrap();
    items.delete(&[created[4]], None).unwrap();
    for query in &queries {
        let expected = listed(query);
        let ids = items.ids(query).unwrap();
        assert_eq!(ids.entries, expected, "{query:?}");
        assert_eq!(ids.next, items.list(query).unwrap().next, "{query:?}");
        assert_eq!(items.count(query).unwrap(), expected.len(), "{query:?}");
    }
    assert_eq!(items.ids(&one).unwrap().entries, [created[0]]);
    assert_eq!(items.count(&none).unwrap(), 0);
    assert_eq!(items.count(&Query::all()).unwrap(), 4);
    assert_eq!(items.count(&Query::all().with_deleted()).unwrap(), 5);
    // Each syncs first, as every method does: an item another store of the database wrote is counted
    let other = repo.database("tasks").unwrap();
    other.items().create(&task(), &titled("f")).unwrap();
    assert_eq!(items.count(&Query::all()).unwrap(), 5);
    assert_eq!(items.ids(&Query::all()).unwrap().entries.len(), 5);
    let by_status = CountQuery::new(Query::kind("task"), "status");
    let counts: Vec<_> = items
        .count_by(&by_status)
        .unwrap()
        .into_iter()
        .map(|status| (status.value, status.count))
        .collect();
    let (done, open) = (Some(Scalar::from("done")), Some(Scalar::from("open")));
    assert_eq!(counts, [(done, 1), (open, 3), (None, 1)]);
}

#[test]
fn a_list_goes_on_from_a_position_now_in_the_past_and_at_an_older_version() {
    let repo = InMemoryRepository::new();
    let db = repo.create_with("tasks").schema(&schema()).build().unwrap();
    let first = db.schema().show(None).unwrap().version.unwrap();
    for title in ["A", "B", "C"] {
        db.items().create(&task(), &titled(title)).unwrap();
    }
    db.sync_with(&SyncOptions::new().now()).unwrap();
    let synced = crate::Revision::Database(last_sync(&db));
    db.schema()
        .update(
            &SchemaChange::new(Lens::new().rename_field("task", "title", "name"))
                .parent(first.clone()),
        )
        .unwrap();

    let query = Query::kind("task").limit(2);
    let page = db.items().list(&query).unwrap();
    let names: Vec<_> = page
        .entries
        .iter()
        .map(|item| item.field("name").cloned())
        .collect();
    let want = ["A", "B"].map(|name| Some(Value::Scalar(Scalar::from(name))));
    assert_eq!(names, want);

    // A position from one view is good in another
    let rest = query.after(page.next.unwrap());
    db.items().create(&task(), &Change::new()).unwrap();
    let old = db.at_schema(&first).unwrap();
    let page = old.items().list(&rest).unwrap();
    assert_eq!(page.entries.len(), 2);
    assert_eq!(title(&page.entries[0]), Some("C".to_owned()));
    let page = db.at(&synced).unwrap().items().list(&rest).unwrap();
    assert_eq!((page.entries.len(), page.next), (1, None));

    assert!(matches!(
        db.items().list(&Query::all().limit(0)),
        Err(Error::InvalidArgument(_))
    ));
}

#[test]
fn every_read_gives_an_item_its_derived_fields_from_the_index() {
    let repo = InMemoryRepository::new();
    let schema = SchemaChange::first().kind(
        "task",
        KindSchema::new()
            .field("title", FieldType::Scalar)
            .search("title")
            .derived(
                "loud",
                "has(item.fields.title) ? item.fields.title + '!' : null",
            ),
    );
    let db = repo.create_with("tasks").schema(&schema).build().unwrap();
    let items = db.items();
    let id = items.create(&task(), &titled("Sign-in")).unwrap();
    let bare = items.create(&task(), &Change::new()).unwrap();
    let loud = |item: crate::Result<Item>| item.unwrap().derived_field("loud").cloned();
    let want = Some(Scalar::from("Sign-in!"));

    assert_eq!(
        items.show(&[id]).unwrap().map(loud).collect::<Vec<_>>(),
        std::slice::from_ref(&want)
    );
    assert_eq!(
        items
            .list(&Query::all())
            .unwrap()
            .into_iter()
            .map(|item| loud(Ok(item)))
            .collect::<Vec<_>>(),
        [want.clone(), None]
    );
    assert_eq!(
        items
            .search(&SearchQuery::new("sign"))
            .unwrap()
            .into_iter()
            .map(|item| loud(Ok(item)))
            .collect::<Vec<_>>(),
        std::slice::from_ref(&want)
    );
    let feed = db.changes(&crate::ChangesQuery::new()).unwrap();
    let from_feed: Vec<_> = feed
        .filter_map(|update| match update.unwrap() {
            crate::Update::Item { item, .. } => Some(item.derived_field("loud").cloned()),
            _ => None,
        })
        .collect();
    assert_eq!(from_feed, [want.clone(), None]);
    let shown = items.show(&[id]).unwrap().next().unwrap().unwrap();
    assert_eq!(
        shown.derived_fields().collect::<Vec<_>>(),
        [("loud", &Scalar::from("Sign-in!"))]
    );
    // An expression giving null leaves the field out
    let bare = items.show(&[bare]).unwrap().next().unwrap().unwrap();
    assert_eq!(bare.derived_fields().count(), 0);
}

#[test]
fn an_item_the_database_lacks_is_refused_where_it_is_named() {
    let repo = InMemoryRepository::new();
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

#[test]
fn events_are_listed_and_counted_in_buckets_whole_or_by_group() {
    let repo = InMemoryRepository::new();
    let db = repo.create_with("tasks").schema(&schema()).build().unwrap();
    for (title, sprint) in [("A", Some("s1")), ("B", Some("s1")), ("C", None)] {
        let change = titled(title).set("status", "done");
        let change = match sprint {
            Some(sprint) => change.set("sprint", sprint),
            None => change,
        };
        db.items().create(&task(), &change).unwrap();
    }
    let events = db.events();
    let all = events.list(&EventQuery::new()).unwrap();
    assert_eq!((all.entries.len(), all.next), (3, None));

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

    // Some, then the rest; a count is of the whole list, never of a part
    let few = EventQuery::new().limit(2);
    let page = events.list(&few).unwrap();
    let rest = EventQuery::new().after(page.next.unwrap());
    let last = events.list(&rest).unwrap();
    assert_eq!((page.entries.len(), last.entries.len()), (2, 1));
    assert_eq!(last.next, None);
    for part in [few, rest] {
        assert!(matches!(
            events.count(&part, second),
            Err(Error::InvalidArgument(_))
        ));
    }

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
    let db = repo.create_with("tasks").schema(&schema()).build().unwrap();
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
        listed_titles(&items.list(&Query::all().eq("status", "done")).unwrap()),
        ["Sign-in page"]
    );

    // A line that isn't a change, or one the schema refuses: nothing is written
    let before = items.list(&Query::all()).unwrap().entries.len();
    let malformed = "{\"create\": \"task\"}\n\n{\"create\": \"task\", \"update\": \"x\"}\n";
    assert!(matches!(
        items.import(&mut malformed.as_bytes()),
        Err(Error::MalformedChange { line: Some(3), .. })
    ));
    let refused = "{\"create\": \"task\"}\n{\"create\": \"bug\"}\n";
    assert!(items.import(&mut refused.as_bytes()).is_err());
    assert_eq!(items.list(&Query::all()).unwrap().entries.len(), before);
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
fn the_log_lists_each_sync_newest_first_with_who_why_and_which_items() {
    let repo = InMemoryRepository::new().with_author(Author::new("Ada"));
    let db = repo.create_with("tasks").schema(&schema()).build().unwrap();
    // Nothing synced yet
    let whole = LogQuery::new();
    let empty = db.log(&whole).unwrap();
    assert_eq!((empty.entries.len(), empty.next), (0, None));
    let page = db.items().create(&task(), &titled("Page")).unwrap();
    db.sync_with(&SyncOptions::new().now().message("first\n"))
        .unwrap();
    // A sync with nothing to push makes no commit
    db.sync_with(&SyncOptions::new().now()).unwrap();
    let form = db.items().create(&task(), &titled("Form")).unwrap();
    db.sync_with(&SyncOptions::new().now()).unwrap();

    let log = db.log(&whole).unwrap();
    assert_eq!(log.next, None);
    let log = log.entries;
    assert_eq!(log.len(), 2);
    assert_eq!(
        (log[0].message.as_str(), log[1].message.as_str()),
        ("sidedb sync", "first")
    );
    // The database's own record is never an item
    assert_eq!((&log[0].items, &log[1].items), (&vec![form], &vec![page]));
    assert_eq!(log[1].author.as_ref().map(|a| a.name.as_str()), Some("Ada"));
    assert!(
        log.iter()
            .all(|commit| commit.id.len() == 40 && commit.time % 1000 == 0)
    );
    assert_ne!(log[0].id[..8], log[1].id[..8]);
    // Another replica reads the same history
    let other = repo.replica().database("tasks").unwrap();
    assert_eq!(other.log(&whole).unwrap().entries, log);
}

#[test]
fn a_logs_pages_are_the_whole_of_it_whatever_their_size_and_syncs_between_them() {
    let repo = InMemoryRepository::new();
    let db = repo.create_with("tasks").schema(&schema()).build().unwrap();
    let sync_one = |title: &str| {
        db.items().create(&task(), &titled(title)).unwrap();
        db.sync_with(&SyncOptions::new().now().message(title))
            .unwrap();
    };
    for title in ["1", "2", "3", "4"] {
        sync_one(title);
    }
    for size in 1..=5 {
        let whole = db.log(&LogQuery::new()).unwrap().entries;
        let query = LogQuery::new().limit(size);
        let mut page = db.log(&query).unwrap();
        // It comes before every page, so none is moved
        sync_one("between");
        let mut read = page.entries.clone();
        while let Some(next) = page.next {
            assert_eq!(page.entries.len(), size as usize);
            page = db.log(&query.clone().after(next)).unwrap();
            assert!(!page.entries.is_empty(), "a page of {size} after the last");
            read.extend(page.entries.clone());
        }
        assert_eq!(read, whole, "pages of {size}");
    }

    let unknown = format!("log.{}", "0".repeat(40)).parse().unwrap();
    assert!(matches!(
        db.log(&LogQuery::new().after(unknown)),
        Err(Error::Transport(crate::TransportError::Revision {
            reason: crate::RevisionRefusal::Unknown,
            ..
        }))
    ));
    let items = Query::all().order(Order::Id).limit(1);
    let an_items = db.items().ids(&items).unwrap().next.unwrap();
    for refused in [LogQuery::new().after(an_items), LogQuery::new().limit(0)] {
        assert!(
            matches!(db.log(&refused), Err(Error::InvalidArgument(_))),
            "{refused:?}"
        );
    }
}

#[test]
fn the_past_is_read_as_a_sync_left_it_and_never_written() {
    let repo = InMemoryRepository::new();
    let db = repo.create_with("tasks").schema(&schema()).build().unwrap();
    let page = db
        .items()
        .create(&task(), &titled("Page").set("status", "done"))
        .unwrap();
    db.sync_with(&SyncOptions::new().now()).unwrap();
    let first: crate::Revision = last_sync(&db)[..8].parse().unwrap();
    db.items().update(page, &titled("Page, again")).unwrap();
    db.items().create(&task(), &titled("Form")).unwrap();
    db.sync_with(&SyncOptions::new().now()).unwrap();

    let past = db.at(&first).unwrap();
    assert_eq!(
        listed_titles(&past.items().list(&Query::all()).unwrap()),
        ["Page"]
    );
    let found = past.items().search(&SearchQuery::new("page")).unwrap();
    assert_eq!(listed_titles(&found), ["Page"]);
    assert_eq!(
        past.items()
            .history(page, &HistoryQuery::new())
            .unwrap()
            .revisions
            .entries
            .len(),
        1
    );
    assert_eq!(
        past.schema().show(None).unwrap().version,
        db.schema().show(None).unwrap().version
    );
    let events = past.events().list(&EventQuery::new()).unwrap();
    assert_eq!(events.entries.len(), 1);
    // Read-only: a write, a sync, a settings change
    assert!(matches!(
        past.items().create(&task(), &titled("New")),
        Err(Error::ReadOnly)
    ));
    assert!(matches!(
        past.sync_with(&SyncOptions::new().now()),
        Err(Error::ReadOnly)
    ));
    assert!(matches!(past.sync(), Err(Error::ReadOnly)));
    assert!(matches!(
        past.update(&Settings::new()),
        Err(Error::ReadOnly)
    ));
    assert_eq!(past.show().unwrap().sync, SyncMode::Manual);
    drop(past);
    // The database itself is as it is
    assert_eq!(db.items().count(&Query::all()).unwrap(), 2);

    // What names no sync, or an item's revision
    for rev in ["0123abcd", "zz"] {
        assert!(
            matches!(
                db.at(&rev.parse().unwrap()),
                Err(Error::Transport(crate::TransportError::Revision { .. }))
            ),
            "{rev}"
        );
    }
    assert!(matches!(
        db.at(&"1:0".parse().unwrap()),
        Err(Error::InvalidArgument(_))
    ));
}

#[test]
fn a_revert_sets_every_item_or_some_back_to_a_sync_or_an_items_commit() {
    let repo = InMemoryRepository::new();
    let db = repo.create_with("tasks").schema(&schema()).build().unwrap();
    let items = db.items();
    let page = items.create(&task(), &titled("Page")).unwrap();
    db.sync_with(&SyncOptions::new().now()).unwrap();
    let first = crate::Revision::Database(last_sync(&db));
    items.update(page, &titled("Page, again")).unwrap();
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
    let repo = InMemoryRepository::new();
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
    old.items().update(page, &titled("Page, renamed")).unwrap();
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
        past.items().update(page, &titled("No")),
        Err(Error::ReadOnly)
    ));
}

#[test]
fn a_revision_is_read_from_text() {
    use crate::Revision;
    assert_eq!(
        "abc123".parse::<Revision>().unwrap(),
        Revision::Database("abc123".into())
    );
    assert_eq!(
        "v1.0".parse::<Revision>().unwrap(),
        Revision::Database("v1.0".into())
    );
    let item: Revision = "12:3".parse().unwrap();
    assert_eq!(
        item,
        Revision::Item(crate::ItemRevisionId {
            peer: 12,
            counter: 3
        })
    );
    assert_eq!(item.to_string(), "12:3");
    assert_eq!(Revision::Database("v1".into()).to_string(), "v1");
    for text in ["", "a:b", "1:", ":1"] {
        assert!(
            matches!(text.parse::<Revision>(), Err(Error::InvalidArgument(_))),
            "{text}"
        );
    }
}

#[test]
fn a_schema_version_the_database_keeps_adds_nothing() {
    let repo = InMemoryRepository::new();
    let db = repo.create("tasks").unwrap();
    let first = db.schema().update(&schema()).unwrap();
    assert_eq!(db.schema().update(&schema()).unwrap(), first);
}

#[test]
fn a_schemas_versions_are_listed_each_after_its_parent_and_each_shown_in_full() {
    let repo = InMemoryRepository::new();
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
    let ours = InMemoryRepository::new();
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
    assert_eq!(transport.last_revision(), None);
    // None: the name of the one it lacks
    git.expect(&config, prints(""));
    assert!(matches!(
        origin.transport("tasks", None, None).unwrap(),
        Err(remote) if remote == "origin"
    ));
    git.assert_done();
}

#[test]
fn a_clones_database_reads_its_past_from_the_last_sync() {
    use crate::sync::git::scripted::{Answer, ScriptedGit, prints, tree};
    let git = ScriptedGit::default();
    let origin = super::Origin::Git(std::sync::Arc::new(git.clone()));
    let refs = format!("refs/sidedb/{:016x}", crate::sync::git::fnv1a(b"origin"));
    let listing = [
        "for-each-ref",
        "--format=%(objectname) %(refname)",
        "--",
        &refs,
    ];
    // A clone that never synced it: no history, no past
    for _ in 0..3 {
        git.expect(&["config", "--list", "-z"], prints(""));
        git.expect(&listing, prints(""));
    }
    assert_eq!(origin.log("tasks", 10, None).unwrap(), []);
    assert!(matches!(
        origin.log("tasks", 10, Some("abc123")),
        Err(Error::Transport(crate::TransportError::Revision { .. }))
    ));
    assert!(matches!(
        origin.documents_at("tasks", "abc123"),
        Err(Error::Transport(crate::TransportError::Revision { .. }))
    ));
    git.assert_done();

    // One that did: its log, and its documents at a commit of it
    let commit = "c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1";
    let synced = |git: &ScriptedGit| {
        git.expect(&["config", "--list", "-z"], prints(""));
        git.expect(
            &listing,
            prints(&format!("{commit} {refs}/sidedb/db/tasks\n")),
        );
        let store_json = git.object(b"{\"format\":1}");
        git.expect(
            &["ls-tree", "-z", commit, "--", "store.json"],
            tree(&[("store.json", &store_json)]),
        );
        git.expect(&["cat-file", "--batch"], Answer::Objects);
    };
    synced(&git);
    git.expect(
        &[
            "log",
            "--format=%H%x00%ct%x00%an%x00%ae%x00%B",
            "-z",
            "--raw",
            "--root",
            "--no-renames",
            "--no-relative",
            "--no-follow",
            "--no-show-signature",
            "--max-count=10",
            "--end-of-options",
            commit,
            "--",
            "items",
        ],
        prints(""),
    );
    assert_eq!(origin.log("tasks", 10, None).unwrap(), []);
    synced(&git);
    git.expect(
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            "--end-of-options",
            &format!("{commit}^{{commit}}"),
        ],
        prints(&format!("{commit}\n")),
    );
    git.expect(&["merge-base", "--is-ancestor", commit, commit], prints(""));
    let store_json = git.object(b"{\"format\":1}");
    git.expect(
        &["ls-tree", "-z", commit, "--", "store.json"],
        tree(&[("store.json", &store_json)]),
    );
    git.expect(&["cat-file", "--batch"], Answer::Objects);
    // An empty tree: no blob to read
    git.expect(&["ls-tree", "-r", "-z", commit, "--", "items"], tree(&[]));
    let snapshot = origin.documents_at("tasks", commit).unwrap();
    assert_eq!(
        (snapshot.commit.as_str(), snapshot.documents.len()),
        (commit, 0)
    );
    git.assert_done();
}

#[test]
fn a_database_writes_as_its_author() {
    let repo = InMemoryRepository::new();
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
    let repo = InMemoryRepository::new();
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
    let ours = InMemoryRepository::new();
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
