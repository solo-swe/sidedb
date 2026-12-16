//! Going back in time on real git (design §4.5): a replica sets the database back to a tag while another edits the
//! same items; both sync and converge, and the revert is undone in turn.

#[path = "common/git.rs"]
mod common;

use common::{DATA_REF, Scratch, git, transport};
use sidedb::{Change, GitRepository, Item, ItemId, RefSource, Scalar, Store, Value};

fn title(store: &Store, id: ItemId) -> Option<Scalar> {
    match store.get(id).unwrap().unwrap().field("title") {
        Some(Value::Scalar(s)) => Some(s.clone()),
        _ => None,
    }
}

fn text(item: &Item, field: &str) -> String {
    match item.field(field) {
        Some(Value::Text(t)) => t.clone(),
        _ => String::new(),
    }
}

#[test]
fn a_revert_to_a_tag_merges_with_concurrent_edits_and_can_be_undone() {
    let scratch = Scratch::new("revert");
    let remote = scratch.bare("remote.git");
    let (clone_a, clone_b) = (scratch.clone_dir("a"), scratch.clone_dir("b"));
    let (mut a, mut b) = (scratch.store("a"), scratch.store("b"));
    let (mut to_a, mut to_b) = (transport(&clone_a, &remote), transport(&clone_b, &remote));

    let task = a
        .put(
            Change::create("task")
                .set("title", "Sign-in page")
                .set_text("description", "The page signs people in."),
        )
        .unwrap();
    let other = a.put(Change::create("task").set("title", "Other")).unwrap();
    a.sync(&mut to_a).unwrap();
    // The point to go back to, tagged as the design advises before a risky change
    git(&remote, &["tag", "before", DATA_REF]);

    // After the tag: A renames, creates an item; B pulls and appends to the description
    a.put(Change::update(task).set("title", "Log-in page"))
        .unwrap();
    let created = a
        .put(Change::create("task").set("title", "New since"))
        .unwrap();
    a.sync(&mut to_a).unwrap();
    b.sync(&mut to_b).unwrap();

    // A goes back to the tag while B, concurrently, edits the end of the description
    let repository =
        GitRepository::new(&clone_a, RefSource::Remote(remote.to_str().unwrap().into()));
    let database = repository
        .databases()
        .unwrap()
        .into_iter()
        .find(|d| d.data_ref() == DATA_REF)
        .unwrap();
    let past = repository
        .past_state(&repository.database_at(&database, "before").unwrap())
        .unwrap();
    let report = a.revert_to(&past, None).unwrap();
    assert_eq!(report.changed, [task]);
    assert_eq!(report.deleted, [created]);
    assert_eq!(report.unchanged, [other]);
    b.put(Change::update(task).insert_text("description", 25, " Fast."))
        .unwrap();

    // Both sync, in either order, until they agree
    for _ in 0..2 {
        a.sync(&mut to_a).unwrap();
        b.sync(&mut to_b).unwrap();
    }
    for store in [&a, &b] {
        assert_eq!(title(store, task), Some("Sign-in page".into()));
        let item = store.get(task).unwrap().unwrap();
        assert_eq!(
            text(&item, "description"),
            "The page signs people in. Fast."
        );
        assert!(store.get(created).unwrap().unwrap().is_deleted());
    }
    assert_eq!(a.get(task).unwrap(), b.get(task).unwrap());

    // Undone: B goes back to the commit before A's revert reached the item
    let commits = b.history(task).unwrap().unwrap().commits;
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
    b.revert_item(task, before_revert).unwrap();
    b.sync(&mut to_b).unwrap();
    a.sync(&mut to_a).unwrap();
    assert_eq!(title(&a, task), Some("Log-in page".into()));
    assert_eq!(a.get(task).unwrap(), b.get(task).unwrap());
}
