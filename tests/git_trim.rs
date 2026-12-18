//! History trimmed behind every replica (S7, design §4.2), on real git: the spike's *shallow snapshot, then sync*; a
//! trim held back by a replica that hasn't pushed since; and a document past the history limit, trimmed without being
//! asked. What a replica dropped after its time does, its edit from before the trim refused as too far behind and
//! kept, is the sync's own (`src/store/sync/tests.rs`): no application sets that time.

#[path = "common/git.rs"]
mod common;

use std::path::Path;

use common::{DATA_REF, Scratch, create, field, git, item, open, sync, update};
use sidedb::api::{Database, Items, LoroSqliteDatabase};
use sidedb::{Change, ItemId, Scalar, Value};

/// `count` edits to the item, each its own commit
fn edits(db: &LoroSqliteDatabase, id: ItemId, count: usize) {
    for n in 0..count {
        update(db, id, &Change::new().set("title", format!("edit {n}")));
    }
}

/// The size of the item's document in the remote's ref
fn remote_size(clone: &Path, bare: &Path, id: ItemId) -> u64 {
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

#[test]
fn a_shallow_snapshot_then_sync() {
    let scratch = Scratch::new("trim");
    let bare = scratch.bare("remote.git");
    let clone_a = scratch.clone_of("a", &bare);
    let (a, b) = (open(&clone_a), open(&scratch.clone_of("b", &bare)));
    let id = create(
        &a,
        &Change::new()
            .set("status", "todo")
            .set_text("description", "Long-lived."),
    );
    edits(&a, id, 300);
    sync(&a);
    sync(&b);
    // a pushes once more, so its own record names a commit with all 300 edits
    update(&a, id, &Change::new().set("status", "in_progress"));
    sync(&a);
    let full = remote_size(&clone_a, &bare, id);

    a.items().trim(id).unwrap();
    update(&a, id, &Change::new().set("priority", "P1"));
    assert_eq!(sync(&a).trimmed, [id]);
    let trimmed = remote_size(&clone_a, &bare, id);
    assert!(trimmed * 2 < full, "trimmed {trimmed} B against {full} B");

    // Edits after it, on a, b and a new replica, sync both ways
    let c = open(&scratch.clone_of("c", &bare));
    assert_eq!(sync(&c).pulled, [id]);
    update(&a, id, &Change::new().insert_text("description", 0, "A: "));
    update(&b, id, &Change::new().set("status", "done"));
    update(&c, id, &Change::new().set("title", "from c"));
    for _ in 0..2 {
        for db in [&a, &b, &c] {
            assert_eq!(sync(db).refused, []);
        }
    }
    assert_eq!(item(&a, id), item(&b, id));
    assert_eq!(item(&a, id), item(&c, id));
    assert_eq!(
        field(&c, id, "description"),
        Some(Value::Text("A: Long-lived.".into()))
    );
    assert_eq!(
        field(&c, id, "priority"),
        Some(Value::Scalar(Scalar::from("P1")))
    );
}

#[test]
fn a_trim_waits_for_a_replica_that_hasnt_pushed_since() {
    let scratch = Scratch::new("trim-wait");
    let bare = scratch.bare("remote.git");
    let (a, b) = (
        open(&scratch.clone_of("a", &bare)),
        open(&scratch.clone_of("b", &bare)),
    );
    let id = create(&a, &Change::new().set("status", "todo"));
    edits(&a, id, 50);
    sync(&a);
    // b is recorded with what it pulled now, then goes quiet and edits offline
    sync(&b);
    update(&b, id, &Change::new().set("status", "blocked"));

    edits(&a, id, 200);
    sync(&a);
    a.items().trim(id).unwrap();
    update(&a, id, &Change::new().set("priority", "P2"));
    assert_eq!(sync(&a).trimmed, [id]);

    // b's edit is anchored where its record says: the trim kept history from there, so it merges
    assert_eq!(sync(&b).refused, []);
    sync(&a);
    assert_eq!(item(&a, id), item(&b, id));
    assert_eq!(
        field(&a, id, "status"),
        Some(Value::Scalar("blocked".into()))
    );
}

/// `len` characters no compression shortens much, the same each run.
fn incompressible(len: usize) -> String {
    const LETTERS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+-";
    let mut state: u64 = 0x9e37_79b9_7f4a_7c15;
    (0..len)
        .map(|_| {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            char::from(LETTERS[usize::try_from(state >> 58).unwrap()])
        })
        .collect()
}

#[test]
fn a_document_past_the_history_limit_is_trimmed_without_asking() {
    let scratch = Scratch::new("trim-size");
    let bare = scratch.bare("remote.git");
    let a = open(&scratch.clone_of("a", &bare));
    // Past the history limit, 1 MiB, by its text alone
    let id = create(
        &a,
        &Change::new()
            .set("status", "todo")
            .set_text("description", incompressible(2 << 20)),
    );
    // The first push goes to an empty remote: a's record holds no commit yet, so nothing can be trimmed; nor at the
    // second, whose record names the first push's parent, none
    for status in ["started", "done"] {
        assert_eq!(sync(&a).trimmed, []);
        update(&a, id, &Change::new().set("status", status));
    }
    assert_eq!(sync(&a).trimmed, [id]);
    // A sync with nothing to push trims nothing
    assert_eq!(sync(&a).trimmed, []);
}
