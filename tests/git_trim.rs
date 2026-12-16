//! History trimmed behind every replica (S7, design §4.2), on real git: the spike's *shallow snapshot, then sync*; a
//! trim held back by a replica that hasn't pushed since; a replica dropped after its time, whose edit from before the
//! trim is refused as too far behind and kept, never lost silently.

#[path = "common/git.rs"]
mod common;

use std::time::Duration;

use common::{DATA_REF, Scratch, git, transport};
use sidedb::{
    Change, FolderTransport, ItemId, Refusal, RefusedItem, Scalar, Store, SyncLimits, Value,
};

fn status(store: &Store, id: ItemId) -> Option<Value> {
    store.get(id).unwrap()?.field("status").cloned()
}

/// `count` edits to the item, each its own commit
fn edits(store: &mut Store, id: ItemId, count: usize) {
    for n in 0..count {
        store
            .put(Change::update(id).set("title", format!("edit {n}")))
            .unwrap();
    }
}

/// The size of the item's document in the remote's ref
fn remote_size(clone: &std::path::Path, bare: &std::path::Path, id: ItemId) -> u64 {
    git(
        clone,
        &[
            "fetch",
            "--quiet",
            bare.to_str().unwrap(),
            &format!("+{DATA_REF}:refs/inspect"),
        ],
    );
    let name = id.to_string();
    let path = format!("refs/inspect:items/{}/{name}.loro", &name[name.len() - 2..]);
    git(clone, &["cat-file", "-s", &path]).parse().unwrap()
}

fn no_ttl() -> SyncLimits {
    SyncLimits {
        replica_ttl: Duration::ZERO,
        ..SyncLimits::default()
    }
}

#[test]
fn a_shallow_snapshot_then_sync() {
    let scratch = Scratch::new("trim");
    let bare = scratch.bare("remote.git");
    let (clone_a, clone_b, clone_c) = (
        scratch.clone_dir("a"),
        scratch.clone_dir("b"),
        scratch.clone_dir("c"),
    );
    let (mut a, mut b) = (scratch.store("a"), scratch.store("b"));
    let id = a
        .put(
            Change::create("task")
                .set("status", "todo")
                .set_text("description", "Long-lived."),
        )
        .unwrap();
    edits(&mut a, id, 300);
    a.sync(&mut transport(&clone_a, &bare)).unwrap();
    b.sync(&mut transport(&clone_b, &bare)).unwrap();
    // a pushes once more, so its own record names a commit with all 300 edits
    a.put(Change::update(id).set("status", "in_progress"))
        .unwrap();
    a.sync(&mut transport(&clone_a, &bare)).unwrap();
    let full = remote_size(&clone_a, &bare, id);

    a.trim(id);
    a.put(Change::update(id).set("priority", "P1")).unwrap();
    let report = a.sync(&mut transport(&clone_a, &bare)).unwrap();
    assert_eq!(report.trimmed, [id]);
    let trimmed = remote_size(&clone_a, &bare, id);
    assert!(trimmed * 2 < full, "trimmed {trimmed} B against {full} B");

    // Edits after it, on a, b and a new replica, sync both ways
    let mut c = scratch.store("c");
    assert_eq!(
        c.sync(&mut transport(&clone_c, &bare)).unwrap().pulled,
        [id]
    );
    a.put(Change::update(id).insert_text("description", 0, "A: "))
        .unwrap();
    b.put(Change::update(id).set("status", "done")).unwrap();
    c.put(Change::update(id).set("title", "from c")).unwrap();
    for _ in 0..2 {
        for (store, clone) in [(&mut a, &clone_a), (&mut b, &clone_b), (&mut c, &clone_c)] {
            let report = store.sync(&mut transport(clone, &bare)).unwrap();
            assert_eq!(report.refused, []);
        }
    }
    assert_eq!(a.get(id).unwrap(), b.get(id).unwrap());
    assert_eq!(a.get(id).unwrap(), c.get(id).unwrap());
    let item = c.get(id).unwrap().unwrap();
    assert_eq!(
        item.field("description"),
        Some(&Value::Text("A: Long-lived.".into()))
    );
    assert_eq!(
        item.field("priority"),
        Some(&Value::Scalar(Scalar::from("P1")))
    );
}

#[test]
fn a_trim_waits_for_a_replica_that_hasnt_pushed_since() {
    let scratch = Scratch::new("trim-wait");
    let bare = scratch.bare("remote.git");
    let (clone_a, clone_b) = (scratch.clone_dir("a"), scratch.clone_dir("b"));
    let (mut a, mut b) = (scratch.store("a"), scratch.store("b"));
    let id = a.put(Change::create("task").set("status", "todo")).unwrap();
    edits(&mut a, id, 50);
    a.sync(&mut transport(&clone_a, &bare)).unwrap();
    // b is recorded with what it pulled now, then goes quiet and edits offline
    b.sync(&mut transport(&clone_b, &bare)).unwrap();
    b.put(Change::update(id).set("status", "blocked")).unwrap();

    edits(&mut a, id, 200);
    a.sync(&mut transport(&clone_a, &bare)).unwrap();
    a.trim(id);
    a.put(Change::update(id).set("priority", "P2")).unwrap();
    assert_eq!(
        a.sync(&mut transport(&clone_a, &bare)).unwrap().trimmed,
        [id]
    );

    // b's edit is anchored where its record says: the trim kept history from there, so it merges
    let report = b.sync(&mut transport(&clone_b, &bare)).unwrap();
    assert_eq!(report.refused, []);
    a.sync(&mut transport(&clone_a, &bare)).unwrap();
    assert_eq!(a.get(id).unwrap(), b.get(id).unwrap());
    assert_eq!(status(&a, id), Some(Value::Scalar("blocked".into())));
}

#[test]
fn an_edit_from_before_the_trim_is_refused_as_too_far_behind() {
    let scratch = Scratch::new("trim-behind");
    let bare = scratch.bare("remote.git");
    let (clone_a, clone_c) = (scratch.clone_dir("a"), scratch.clone_dir("c"));
    let (mut a, mut c) = (scratch.store("a"), scratch.store("c"));
    let id = a.put(Change::create("task").set("status", "todo")).unwrap();
    edits(&mut a, id, 50);
    a.sync(&mut transport(&clone_a, &bare)).unwrap();
    c.sync(&mut transport(&clone_c, &bare)).unwrap();
    edits(&mut a, id, 50);
    a.sync(&mut transport(&clone_a, &bare)).unwrap();
    // c edits offline, anchored at what it pulled
    c.put(Change::update(id).set("status", "blocked")).unwrap();

    // a's sync drops every replica it hasn't heard from within the ttl: c no longer holds the trim back
    a.trim(id);
    a.put(Change::update(id).set("priority", "P1")).unwrap();
    let report = a
        .sync_with(&mut transport(&clone_a, &bare), no_ttl())
        .unwrap();
    assert_eq!(report.trimmed, [id]);
    assert_eq!(report.dropped_replicas, [c.replica()]);
    let pushed = git(&bare, &["rev-parse", DATA_REF]);

    let report = c.sync(&mut transport(&clone_c, &bare)).unwrap();
    assert_eq!(
        report.refused,
        [RefusedItem {
            item: id,
            reason: Refusal::TooFarBehind
        }]
    );
    assert_eq!(report.pushed, []);
    // Nothing lost: c keeps its edit, and the remote keeps a's, untouched
    assert_eq!(status(&c, id), Some(Value::Scalar("blocked".into())));
    assert_eq!(git(&bare, &["rev-parse", DATA_REF]), pushed);
    let item = a.get(id).unwrap().unwrap();
    assert_eq!(
        item.field("priority"),
        Some(&Value::Scalar(Scalar::from("P1")))
    );
}

#[test]
fn a_document_past_the_history_limit_is_trimmed_without_asking() {
    let scratch = Scratch::new("trim-size");
    let bare = scratch.bare("remote.git");
    let clone_a = scratch.clone_dir("a");
    let mut a = scratch.store("a");
    let id = a.put(Change::create("task").set("status", "todo")).unwrap();
    edits(&mut a, id, 300);
    let small = SyncLimits {
        history_bytes: 1024,
        ..SyncLimits::default()
    };
    // The first push goes to an empty remote: a's record holds no commit yet, so nothing can be trimmed; nor at the
    // second, whose record names the first push's parent, none
    for status in ["started", "done"] {
        assert_eq!(
            a.sync_with(&mut transport(&clone_a, &bare), small)
                .unwrap()
                .trimmed,
            []
        );
        a.put(Change::update(id).set("status", status)).unwrap();
    }
    let report = a.sync_with(&mut transport(&clone_a, &bare), small).unwrap();
    assert_eq!(report.trimmed, [id]);
    // A sync with nothing to push trims nothing
    assert_eq!(
        a.sync_with(&mut transport(&clone_a, &bare), small)
            .unwrap()
            .trimmed,
        []
    );
}

#[test]
fn a_folder_keeps_no_history_so_its_items_are_never_trimmed() {
    let scratch = Scratch::new("trim-folder");
    let mut folder = FolderTransport::new(scratch.0.join("shared"));
    let mut a = scratch.store("a");
    let id = a.put(Change::create("task").set("status", "todo")).unwrap();
    edits(&mut a, id, 50);
    a.sync(&mut folder).unwrap();
    a.trim(id);
    a.put(Change::update(id).set("status", "done")).unwrap();
    assert_eq!(a.sync(&mut folder).unwrap().trimmed, []);
}
