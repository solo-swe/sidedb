//! Where a clone's database syncs from ([`Origin`]), against a scripted git.

use std::sync::Arc;

use super::Origin;
use crate::sync::git::scripted::{Answer, ScriptedGit, prints, tree};
use crate::{Author, Error};

#[test]
fn a_clones_database_syncs_through_its_ref_on_the_remote_its_configuration_names() {
    let git = ScriptedGit::default();
    let origin = Origin::Git(Arc::new(git.clone()));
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
    let git = ScriptedGit::default();
    let origin = Origin::Git(Arc::new(git.clone()));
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
            "--diff-merges=first-parent",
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
