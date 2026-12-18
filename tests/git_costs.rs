//! A sync's cost follows its change, not the database (design §3.2, S10): counted in what it writes to the remote (the
//! git objects a push adds), never in how long it takes, so the machine's speed can't fail it. The timings are
//! measured by hand: `cargo bench --bench sync`.

#[path = "common/git.rs"]
mod common;

use std::path::Path;

use common::{DATA_REF, Scratch, create, create_titled, git, open, remote_head, set_all, sync};
use sidedb::{Change, ItemId};

const ITEMS: usize = 300;

/// The objects the remote's ref holds that `before` didn't: what the last push wrote.
fn objects_added(bare: &Path, before: &str) -> usize {
    git(bare, &["rev-list", "--objects", DATA_REF, "--not", before])
        .lines()
        .count()
}

#[test]
fn a_push_writes_objects_for_its_change_not_the_database() {
    let scratch = Scratch::new("costs");
    let bare = scratch.bare("remote.git");
    let (a, b) = (
        open(&scratch.clone_of("a", &bare)),
        open(&scratch.clone_of("b", &bare)),
    );

    let ids: Vec<ItemId> = create_titled(&a, (0..ITEMS).map(|n| format!("Item {n}")));
    assert_eq!(sync(&a).pushed.len(), ITEMS);
    assert_eq!(sync(&b).pulled.len(), ITEMS);

    for count in [1, 20, ITEMS] {
        let before = remote_head(&bare);
        set_all(&a, &ids[..count], "status", &format!("s{count}"));
        assert_eq!(sync(&a).pushed.len(), count);
        // A blob per changed item, the trees on their paths (the root, `items`, and at most one folder per item),
        // the commit, and the replicas file when it changed
        let added = objects_added(&bare, &before);
        let most = 2 * count + 4;
        assert!(
            added <= most,
            "{count} changed of {ITEMS}: {added} objects, more than {most}"
        );
        assert!(added > count, "{count} changed: only {added} objects");
        assert_eq!(sync(&b).pulled.len(), count);
    }
}

#[test]
fn a_sync_with_nothing_new_writes_nothing() {
    let scratch = Scratch::new("quiet");
    let bare = scratch.bare("remote.git");
    let a = open(&scratch.clone_of("a", &bare));
    create(&a, &Change::new().set("title", "One"));
    sync(&a);
    let before = remote_head(&bare);

    let report = sync(&a);
    assert!(report.pulled.is_empty() && report.pushed.is_empty());
    assert_eq!(remote_head(&bare), before);
}
