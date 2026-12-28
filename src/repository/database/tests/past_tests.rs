use std::sync::Arc;

use super::super::fixture_tests::{last_sync, listed_titles, schema, task, titled};
use crate::store::FakeDriver;
use crate::{
    Error, EventQuery, HistoryQuery, InMemoryRepository, Query, Repository, SearchQuery, Settings,
    SyncMode, SyncOptions,
};

#[test]
fn the_past_is_read_as_a_sync_left_it_and_never_written() {
    let driver = Arc::new(FakeDriver::default());
    let repo = InMemoryRepository::on(driver.clone());
    let db = repo.create_with("tasks").schema(&schema()).build().unwrap();
    let page = db
        .items()
        .create(&task(), &titled("Page").set("status", "done"))
        .unwrap();
    db.sync_with(&SyncOptions::new().now()).unwrap();
    let first: crate::Revision = last_sync(&db)[..8].parse().unwrap();
    db.items()
        .update_latest(page, &titled("Page, again"))
        .unwrap();
    db.items().create(&task(), &titled("Form")).unwrap();
    db.sync_with(&SyncOptions::new().now()).unwrap();

    let past = db.at(&first).unwrap();
    assert_eq!(
        listed_titles(&past.items().list(&Query::all()).unwrap()),
        ["Page"]
    );
    driver.script(|answers| answers.searches.push_back(vec![page]));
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
