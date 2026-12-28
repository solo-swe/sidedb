//! Syncing through a branch (ADR-018), on real git: a server that takes only branches and tags, from the start or after
//! a first sync; a clone that knows only the ref; two clones that make the branch at once; and a name that is taken.

#[path = "common/git.rs"]
mod common;

use std::path::{Path, PathBuf};

use common::{DATA_REF, NAME, Scratch, create, field, git, holds, item, open, sync, update};
use sidedb::{
    Change, Error, GitRepository, LogQuery, Repository, RepositoryOptions, SyncFailureKind,
    SyncOptions, SyncReport, TransportError, Value,
};

const BRANCH: &str = "refs/heads/sidedb/db/tasks";

fn titled(title: &str) -> Change {
    Change::new().set("title", title)
}

/// Has the server refuse every ref but branches and tags from now on.
fn take_only_branches_and_tags(bare: &Path) {
    let hook = bare.join("hooks").join("update");
    std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
    let script = "#!/bin/sh\ncase \"$1\" in\nrefs/heads/*|refs/tags/*) exit 0 ;;\nesac\n\
                  echo only branches and tags >&2\nexit 1\n";
    write_program(&hook, script);
}

fn write_program(path: &Path, script: &str) {
    std::fs::write(path, script).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
}

fn picky_remote(scratch: &Scratch) -> PathBuf {
    let bare = scratch.bare("remote.git");
    take_only_branches_and_tags(&bare);
    bare
}

fn refs(repository: &Path) -> Vec<String> {
    let listed = git(repository, &["for-each-ref", "--format=%(refname)"]);
    listed.lines().map(str::to_owned).collect()
}

fn brought_nothing(report: &SyncReport) -> bool {
    report.pulled.is_empty() && report.pushed.is_empty() && report.deferred.is_empty()
}

#[test]
fn clones_of_a_host_that_takes_only_branches_share_a_database_without_being_told() {
    let scratch = Scratch::new("branch-start");
    let bare = picky_remote(&scratch);
    let a = open(&scratch.clone_of("a", &bare));
    let first = create(&a, &titled("first"));
    let synced = a.sync_with(&SyncOptions::new().now().message("by hand"));
    assert_eq!(synced.unwrap().unwrap().pushed, [first]);
    assert_eq!(refs(&bare), [BRANCH]);
    assert!(!a.status().unwrap().status.pending_writes);
    let message = git(&bare, &["log", "-1", "--format=%B", BRANCH]);
    assert_eq!(message, "by hand\n\n[skip ci]");
    assert_eq!(
        a.log(&LogQuery::new()).unwrap().entries[0].message,
        "by hand"
    );
    assert!(brought_nothing(&sync(&a)));

    let clone_b = scratch.clone_of("b", &bare);
    let repo = GitRepository::open(&RepositoryOptions::new(&clone_b)).unwrap();
    let shared: Vec<String> = repo
        .databases(false)
        .unwrap()
        .map(|summary| summary.unwrap().name)
        .collect();
    assert_eq!(shared, [NAME]);
    let b = open(&clone_b);
    assert_eq!(sync(&b).pulled, [first]);
    let second = create(&b, &titled("second"));
    sync(&b);
    assert_eq!(sync(&a).pulled, [second]);
    assert_eq!(item(&a, second), item(&b, second));
    assert_eq!(refs(&bare), [BRANCH]);
}

#[test]
fn a_database_moves_to_the_branch_when_its_host_begins_refusing_the_ref() {
    let scratch = Scratch::new("branch-moved");
    let bare = scratch.bare("remote.git");
    let a = open(&scratch.clone_of("a", &bare));
    let b = open(&scratch.clone_of("b", &bare));
    let first = create(&a, &titled("first"));
    sync(&a);
    sync(&b);
    take_only_branches_and_tags(&bare);
    let at_the_ref = git(&bare, &["rev-parse", DATA_REF]);

    update(&b, first, &Change::new().set("status", "done"));
    assert_eq!(sync(&b).pushed, [first]);
    git(&bare, &["merge-base", "--is-ancestor", &at_the_ref, BRANCH]);
    let second = create(&a, &titled("second"));
    let report = sync(&a);
    assert_eq!((report.pulled, report.pushed), (vec![first], vec![second]));
    assert_eq!(sync(&b).pulled, [second]);
    assert_eq!(item(&a, first), item(&b, first));
    assert_eq!(git(&bare, &["rev-parse", DATA_REF]), at_the_ref);

    // Its history goes on, from before the move
    let syncs = a.log(&LogQuery::new()).unwrap().entries;
    let items: Vec<_> = syncs.into_iter().map(|sync| sync.items).collect();
    let b_joined = vec![];
    assert_eq!(items, [vec![second], vec![first], b_joined, vec![first]]);
    let before = git(&bare, &["rev-parse", BRANCH]);
    assert!(brought_nothing(&sync(&a)) && brought_nothing(&sync(&b)));
    assert_eq!(git(&bare, &["rev-parse", BRANCH]), before);
}

#[test]
fn what_a_clone_that_knows_only_the_ref_writes_is_taken_into_the_branch() {
    let scratch = Scratch::new("branch-strays");
    let bare = scratch.bare("remote.git");
    let clone_a = scratch.clone_of("a", &bare);
    let a = open(&clone_a);
    let shared = create(&a, &titled("shared"));
    sync(&a);
    // The older clone sees a remote that has the ref alone, copied from and to the real one
    let refs_only = scratch.bare("refs-only.git");
    let data_ref = format!("{DATA_REF}:{DATA_REF}");
    let copy = |from: &Path, to: &Path| {
        git(from, &["push", "--quiet", to.to_str().unwrap(), &data_ref]);
    };
    copy(&bare, &refs_only);
    let old = open(&scratch.clone_of("old", &refs_only));
    sync(&old);

    git(&clone_a, &["config", "sidedb.tasks.place", "branch"]);
    update(&a, shared, &Change::new().set("status", "on the branch"));
    assert_eq!(sync(&a).pushed, [shared]);
    update(&old, shared, &Change::new().set("priority", 1));
    let theirs = create(&old, &titled("theirs"));
    sync(&old);
    copy(&refs_only, &bare);

    let report = sync(&a);
    assert_eq!((report.pulled.len(), report.refused.len()), (2, 0));
    assert_eq!(field(&a, shared, "priority"), Some(Value::Scalar(1.into())));
    let on_the_branch = Some(Value::Scalar("on the branch".into()));
    assert_eq!(field(&a, shared, "status"), on_the_branch);
    git(&bare, &["merge-base", "--is-ancestor", DATA_REF, BRANCH]);
    let replicas = git(&bare, &["show", &format!("{BRANCH}:replicas")]);
    assert_eq!(replicas.lines().count(), 2, "{replicas}");
    let latest = &a.log(&LogQuery::new().limit(1)).unwrap().entries[0];
    assert_eq!(latest.items.len(), 2, "what it took in");

    // Taken in once: the next syncs find nothing new, there or in a new clone
    let before = git(&bare, &["rev-parse", BRANCH]);
    assert!(brought_nothing(&sync(&a)));
    assert_eq!(git(&bare, &["rev-parse", BRANCH]), before);
    let b = open(&scratch.clone_of("b", &bare));
    sync(&b);
    assert!(holds(&b, theirs));
    assert_eq!(item(&b, shared), item(&a, shared));
}

#[cfg(unix)]
#[test]
fn two_clones_that_make_the_branch_at_once_both_get_their_changes_in() {
    let scratch = Scratch::new("branch-race");
    let bare = picky_remote(&scratch);
    let a = open(&scratch.clone_of("a", &bare));
    let from_a = create(&a, &titled("from a"));
    sync(&a);
    let staged = git(&bare, &["rev-parse", BRANCH]);
    git(&bare, &["update-ref", "-d", BRANCH]);

    // a's branch lands while b's sync has its push to the ref refused
    let clone_b = scratch.clone_of("b", &bare);
    let once = scratch.0.join("race-once");
    std::fs::write(&once, "").unwrap();
    let program = scratch.0.join("racing-receive-pack");
    let script = format!(
        "#!/bin/sh\nif [ -e '{once}' ]; then\n  rm '{once}'\n  git --git-dir='{bare}' update-ref {BRANCH} {staged}\nfi\nexec git receive-pack \"$@\"\n",
        once = once.display(),
        bare = bare.display(),
    );
    write_program(&program, &script);
    let program = program.to_str().unwrap();
    git(&clone_b, &["config", "remote.origin.receivepack", program]);
    let b = open(&clone_b);
    let from_b = create(&b, &titled("from b"));
    let report = sync(&b);
    assert!(!once.exists(), "the race didn't run");
    assert_eq!((report.pulled, report.pushed), (vec![from_a], vec![from_b]));
    git(&bare, &["merge-base", "--is-ancestor", &staged, BRANCH]);
    assert_eq!(sync(&a).pulled, [from_b]);
}

#[test]
fn a_name_that_is_taken_fails_the_sync_and_keeps_the_write() {
    let scratch = Scratch::new("branch-taken");
    let bare = picky_remote(&scratch);
    let code = scratch.clone_of("code", &bare);
    let commit = [
        "-c",
        "user.name=t",
        "-c",
        "user.email=t@example.invalid",
        "commit",
        "--allow-empty",
        "--quiet",
        "-m",
        "code",
    ];
    git(&code, &commit);
    let remote = bare.to_str().unwrap();
    let clone = scratch.clone_of("a", &bare);
    let a = open(&clone);
    create(&a, &titled("kept here"));
    let failure = || match a.sync_with(&SyncOptions::new().now()) {
        Err(Error::Transport(failure)) => failure,
        other => panic!("{other:?}"),
    };

    // A branch in the way: git makes none below it
    git(
        &code,
        &["push", "--quiet", remote, "HEAD:refs/heads/sidedb"],
    );
    let refused = failure();
    assert_eq!(refused.failure_kind(), SyncFailureKind::Refused);
    assert!(
        refused.to_string().contains("only branches and tags"),
        "{refused}"
    );
    git(&clone, &["config", "sidedb.tasks.place", "branch"]);
    let refused = failure();
    assert_eq!(refused.failure_kind(), SyncFailureKind::Refused);
    assert!(refused.to_string().contains("remote rejected"), "{refused}");
    git(&bare, &["update-ref", "-d", "refs/heads/sidedb"]);

    // Someone's own branch of the database's name: never written over
    let theirs = format!("HEAD:{BRANCH}");
    git(&code, &["push", "--quiet", remote, &theirs]);
    let before = git(&bare, &["rev-parse", BRANCH]);
    assert!(matches!(failure(), TransportError::Revision { .. }));
    assert_eq!(git(&bare, &["rev-parse", BRANCH]), before);
    assert!(a.status().unwrap().status.pending_writes);
}
