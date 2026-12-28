use super::super::fixture_tests::{last_sync, listed_titles, schema, task, title, titled, titles};
use crate::{
    Change, CountQuery, Direction, Error, EventQuery, FieldType, HistoryQuery, InMemoryRepository,
    Item, ItemId, KindSchema, Lens, Query, Repository, Scalar, SchemaChange, SearchQuery,
    SyncOptions, Value,
};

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
        .update_latest(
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
        .update_latest(created[0], &Change::new().set("status", "done"))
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
