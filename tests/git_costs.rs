//! A sync's cost follows its change, not the store (design §3.2, S10): counted in what it writes to the remote (the
//! git objects a push adds), never in how long it takes, so the machine's speed can't fail it. The timings are
//! measured by hand: `cargo bench --bench sync`.

#[path = "common/git.rs"]
mod common;

use std::path::Path;

use common::{DATA_REF, Scratch, git, transport};
use sidedb::{Change, ItemId};

const ITEMS: usize = 300;

/// The objects the remote's ref holds that `before` didn't: what the last push wrote.
fn objects_added(bare: &Path, before: &str) -> usize {
    git(bare, &["rev-list", "--objects", DATA_REF, "--not", before])
        .lines()
        .count()
}

fn remote_head(bare: &Path) -> String {
    git(bare, &["rev-parse", DATA_REF])
}

#[test]
fn a_push_writes_objects_for_its_change_not_the_store() {
    let scratch = Scratch::new("costs");
    let bare = scratch.bare("remote.git");
    let (clone_a, clone_b) = (scratch.clone_dir("a"), scratch.clone_dir("b"));
    let (mut a, mut b) = (scratch.store("a"), scratch.store("b"));
    let (mut to_a, mut to_b) = (transport(&clone_a, &bare), transport(&clone_b, &bare));

    let changes: Vec<Change> = (0..ITEMS)
        .map(|n| Change::create("task").set("title", format!("Item {n}")))
        .collect();
    let ids: Vec<ItemId> = a.put_all(changes).unwrap();
    assert_eq!(a.sync(&mut to_a).unwrap().pushed.len(), ITEMS);
    assert_eq!(b.sync(&mut to_b).unwrap().pulled.len(), ITEMS);

    for count in [1, 20, ITEMS] {
        let before = remote_head(&bare);
        let changes: Vec<Change> = ids[..count]
            .iter()
            .map(|id| Change::update(*id).set("status", format!("s{count}")))
            .collect();
        a.put_all(changes).unwrap();
        assert_eq!(a.sync(&mut to_a).unwrap().pushed.len(), count);
        // A blob per changed item, the trees on their paths (the root, `items`, and at most one folder per item),
        // the commit, and the replicas file when it changed
        let added = objects_added(&bare, &before);
        let most = 2 * count + 4;
        assert!(
            added <= most,
            "{count} changed of {ITEMS}: {added} objects, more than {most}"
        );
        assert!(added > count, "{count} changed: only {added} objects");
        assert_eq!(b.sync(&mut to_b).unwrap().pulled.len(), count);
    }
}

#[test]
fn a_sync_with_nothing_new_writes_nothing() {
    let scratch = Scratch::new("quiet");
    let bare = scratch.bare("remote.git");
    let clone = scratch.clone_dir("a");
    let mut store = scratch.store("a");
    let mut to_remote = transport(&clone, &bare);
    store
        .put(Change::create("task").set("title", "One"))
        .unwrap();
    store.sync(&mut to_remote).unwrap();
    let before = remote_head(&bare);

    let report = store.sync(&mut to_remote).unwrap();
    assert!(report.pulled.is_empty() && report.pushed.is_empty());
    assert_eq!(remote_head(&bare), before);
}
