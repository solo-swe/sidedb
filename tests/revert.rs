//! Going back in time on real git (design §4.5): a replica sets the database back to a tag while another edits the
//! same items; both sync and converge, and the revert is undone in turn.

#[path = "common/git.rs"]
mod common;

use common::{DATA_REF, Scratch, create, field, git, item, open, sync, update};
use sidedb::{Change, HistoryQuery, Revision, Value};
use sidedb::{Database, Items};

#[test]
fn a_revert_to_a_tag_merges_with_concurrent_edits_and_can_be_undone() {
    let scratch = Scratch::new("revert");
    let remote = scratch.bare("remote.git");
    let (clone_a, clone_b) = (
        scratch.clone_of("a", &remote),
        scratch.clone_of("b", &remote),
    );
    let (a, b) = (open(&clone_a), open(&clone_b));

    let task = create(
        &a,
        &Change::new()
            .set("title", "Sign-in page")
            .set_text("description", "The page signs people in."),
    );
    let other = create(&a, &Change::new().set("title", "Other"));
    sync(&a);
    // The point to go back to, tagged in the clone as the design advises before a risky change
    git(
        &clone_a,
        &["tag", "before", &git(&remote, &["rev-parse", DATA_REF])],
    );

    // After the tag: A renames, creates an item; B pulls and appends to the description
    update(&a, task, &Change::new().set("title", "Log-in page"));
    let created = create(&a, &Change::new().set("title", "New since"));
    sync(&a);
    sync(&b);

    // A goes back to the tag while B, concurrently, edits the end of the description
    let report = a.revert(&Revision::Database("before".into())).unwrap();
    assert_eq!(report.changed, [task]);
    assert_eq!(report.deleted, [created]);
    assert_eq!(report.unchanged, [other]);
    update(
        &b,
        task,
        &Change::new().insert_text("description", 25, " Fast."),
    );

    // Both sync, in either order, until they agree
    for _ in 0..2 {
        sync(&a);
        sync(&b);
    }
    for db in [&a, &b] {
        assert_eq!(
            field(db, task, "title"),
            Some(Value::Scalar("Sign-in page".into()))
        );
        assert_eq!(
            field(db, task, "description"),
            Some(Value::Text("The page signs people in. Fast.".into()))
        );
        assert!(item(db, created).is_deleted());
    }
    assert_eq!(item(&a, task), item(&b, task));

    // Undone: B goes back to the commit before A's revert reached the item
    let history = b.items().history(task, &HistoryQuery::new()).unwrap();
    let commits = history.revisions.entries;
    let revert = commits
        .iter()
        .position(|c| {
            c.message
                .as_deref()
                .is_some_and(|m| m.starts_with("revert to "))
        })
        .unwrap();
    let before_revert = commits[..revert]
        .iter()
        .rev()
        .find(|c| c.peer == commits[revert].peer)
        .unwrap()
        .id;
    b.items()
        .revert(&[task], &Revision::Item(before_revert))
        .unwrap();
    sync(&b);
    sync(&a);
    assert_eq!(
        field(&a, task, "title"),
        Some(Value::Scalar("Log-in page".into()))
    );
    assert_eq!(item(&a, task), item(&b, task));
}
