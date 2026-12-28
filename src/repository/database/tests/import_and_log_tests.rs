use super::super::fixture_tests::{schema, task, titled, titles};
use crate::repository::tests::repository_without_sqlite;
use crate::{Author, Direction, Error, LogQuery, Order, Query, Repository, SyncOptions, Value};

#[test]
fn an_import_writes_every_line_in_one_transaction_or_none() {
    let repo = repository_without_sqlite();
    let db = repo.create_with("tasks").schema(&schema()).build().unwrap();
    let items = db.items();
    let page = items.create(&task(), &titled("Sign-in page")).unwrap();
    let read = items.show(&[page]).unwrap().next().unwrap().unwrap();
    let read_at = read.version();
    let lines = format!(
        "{{\"create\": \"task\", \"ops\": [{{\"op\": \"set\", \"field\": \"title\", \"value\": \"Form\"}}, {{\"op\": \"link\", \"rel\": \"depends_on\", \"target\": \"{page}\"}}]}}

{{\"update\": \"{page}\", \"read_at\": \"{read_at}\", \"ops\":[{{\"op\": \"set\", \"field\": \"status\", \"value\": \"done\"}}], \"message\": \"shipped\"}}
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
    let updated = items.show(&[page]).unwrap().next().unwrap().unwrap();
    assert_eq!(updated.field("status"), Some(&Value::Scalar("done".into())));

    // A line that isn't a change, or one the schema refuses: nothing is written
    let before = items.list(&Query::all()).unwrap().entries.len();
    let malformed = "{\"create\": \"task\"}\n\n{\"create\": \"task\", \"update\": \"x\"}\n";
    assert!(matches!(
        items.import(&mut malformed.as_bytes()),
        Err(Error::MalformedChange { line: Some(3), .. })
    ));
    let refused = "{\"create\": \"task\"}\n{\"create\": \"bug\"}\n";
    assert!(items.import(&mut refused.as_bytes()).is_err());
    // Nor when an update disagrees with what was written since the version it names
    let late = lines.replace("done", "todo");
    assert!(matches!(
        items.import(&mut late.as_bytes()),
        Err(Error::Conflict { item, .. }) if item == page
    ));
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
    let repo = repository_without_sqlite().with_author(Author::new("Ada"));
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
    let repo = repository_without_sqlite();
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
