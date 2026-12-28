//! Syncing over git refs, on real git (S10): two clones of one bare repository converge, offline edits included; a
//! remote ref deleted or rewritten is merged and pushed back; a push another replica beat is pulled and pushed again;
//! documents are stored byte for byte, whatever conversions the clone's git config asks for.

#[path = "common/git.rs"]
mod common;

use std::path::Path;

use common::{
    DATA_REF, NAME, Scratch, create, create_titled, field, git, holds, item, open, open_named,
    open_without_schema, remote_head, sync, update,
};
use sidedb::{Change, Error, ItemId, LogQuery, Query, RevisionRefusal, TransportError, Value};
use sidedb::{
    Database, GitRepository, Repository, RepositoryOptions, SyncFailureKind, SyncOptions,
};

/// The tasks the database holds.
fn count(db: &Database) -> usize {
    let page = db.items().list(&Query::kind("task")).unwrap();
    page.entries.len()
}

#[test]
fn two_clones_converge_offline_edits_included() {
    let scratch = Scratch::new("converge");
    let bare = scratch.bare("remote.git");
    let clone_a = scratch.clone_of("a", &bare);
    let (a, b) = (open(&clone_a), open(&scratch.clone_of("b", &bare)));

    let first = create(
        &a,
        &Change::new().set("title", "first").set("status", "todo"),
    );
    let second = create(
        &a,
        &Change::new()
            .set("title", "second")
            .set_text("description", "Some text."),
    );
    assert_eq!(sync(&a).pushed.len(), 2);
    assert_eq!(sync(&b).pulled, [first, second]);
    assert_eq!(item(&b, second), item(&a, second));

    // a goes offline: its sync fails, and its edits wait in its database
    let unreachable = scratch.0.join("unreachable.git");
    git(
        &clone_a,
        &["remote", "set-url", "origin", unreachable.to_str().unwrap()],
    );
    update(&a, first, &Change::new().set("status", "done"));
    update(
        &a,
        second,
        &Change::new().insert_text("description", 0, "Offline. "),
    );
    let offline_new = create(&a, &Change::new().set("title", "made offline"));
    assert!(matches!(
        a.sync_with(&SyncOptions::new().now()),
        Err(Error::Transport(_))
    ));
    // b edits online meanwhile
    update(&b, second, &Change::new().set("title", "renamed by b"));
    sync(&b);

    // Back online: both converge
    git(
        &clone_a,
        &["remote", "set-url", "origin", bare.to_str().unwrap()],
    );
    sync(&a);
    sync(&b);
    for id in [first, second, offline_new] {
        assert_eq!(item(&a, id), item(&b, id), "{id}");
    }
    assert_eq!(
        field(&b, first, "status"),
        Some(Value::Scalar("done".into()))
    );
    assert_eq!(
        field(&b, second, "description"),
        Some(Value::Text("Offline. Some text.".into()))
    );
    assert_eq!(count(&b), 3);
}

#[test]
fn documents_are_stored_byte_for_byte_whatever_the_clones_conversions() {
    let scratch = Scratch::new("no-filters");
    let bare = scratch.bare("remote.git");
    let clone_a = scratch.clone_of("a", &bare);
    // a's git converts every file it stores as text, CRLF to LF, as a Windows user's config may
    git(&clone_a, &["config", "core.autocrlf", "true"]);
    std::fs::write(clone_a.join(".git/info/attributes"), "* text\n").unwrap();
    let (a, b) = (open(&clone_a), open(&scratch.clone_of("b", &bare)));

    let id = create(
        &a,
        &Change::new()
            .set("title", "one\r\ntwo")
            .set_text("description", "a\r\nb\r\n\r\n"),
    );
    sync(&a);
    assert_eq!(sync(&b).pulled, [id]);
    assert_eq!(item(&b, id), item(&a, id));
    assert_eq!(
        field(&b, id, "title"),
        Some(Value::Scalar("one\r\ntwo".into()))
    );
}

/// What the objects of `clone`'s git folder number: `count` loose, `in-pack` packed, and `packs`.
fn objects(clone: &Path) -> (String, String, String) {
    let counted = git(clone, &["count-objects", "-v"]);
    let value = |key: &str| {
        counted
            .lines()
            .find_map(|line| line.strip_prefix(key))
            .unwrap()
            .trim()
            .to_owned()
    };
    (value("count:"), value("in-pack:"), value("packs:"))
}

/// That `clone`'s git folder holds no ref of a push's own and no temporary file: only the versions it caches.
fn nothing_left_over(clone: &Path) {
    assert_eq!(git(clone, &["for-each-ref", "refs/sidedb/push"]), "");
    for entry in std::fs::read_dir(clone.join(".git/sidedb")).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        // The databases' own folder, and the versions the pushes cached
        assert!(path.is_dir() || name.starts_with("versions-"), "{name}");
    }
}

#[test]
fn a_push_is_written_from_memory_as_one_pack_and_read_back_byte_for_byte() {
    let scratch = Scratch::new("pack");
    let bare = scratch.bare("remote.git");
    let clone_a = scratch.clone_of("a", &bare);
    // a's git converts what it stores as text: nothing it pushes goes through that
    git(&clone_a, &["config", "core.autocrlf", "true"]);
    std::fs::write(clone_a.join(".git/info/attributes"), "* text\n").unwrap();
    let a = open(&clone_a);
    // Text that reads as the stream's own commands, line ends, a mebibyte; and enough more that git keeps them as a
    // pack (fast-import unpacks fewer than 100 objects)
    let mut ids = create_titled(
        &a,
        [
            "\ndone\ncommit refs/heads/main\nget-mark :1\ndata 3\n".to_owned(),
            String::new(),
            "one\r\ntwo\r\n".to_owned(),
        ]
        .into_iter()
        .chain((0..150).map(|n| format!("document {n}"))),
    );
    ids.push(create(
        &a,
        &Change::new().set_text("description", "x".repeat(1 << 20)),
    ));
    assert_eq!(sync(&a).pushed.len(), ids.len());
    let first = remote_head(&bare);

    // One pack, no loose object, no ref of its own left, and no temporary file
    let (loose, packed, packs) = objects(&clone_a);
    assert_eq!((loose.as_str(), packs.as_str()), ("0", "1"));
    assert!(packed.parse::<usize>().unwrap() > ids.len(), "{packed}");
    nothing_left_over(&clone_a);

    // Another clone reads each back as it was
    let b = open(&scratch.clone_of("b", &bare));
    let mut pulled = sync(&b).pulled;
    pulled.sort();
    let mut want = ids.clone();
    want.sort();
    assert_eq!(pulled, want);
    for id in &ids {
        assert_eq!(item(&b, *id), item(&a, *id), "{id}");
    }

    // A later push of one, on the commit before it (b's sync recorded b there): only that document changed
    let before = remote_head(&bare);
    assert_eq!(git(&bare, &["rev-parse", &format!("{before}^")]), first);
    update(&a, ids[0], &Change::new().set("title", "changed"));
    assert_eq!(sync(&a).pushed, [ids[0]]);
    assert_eq!(git(&bare, &["rev-parse", &format!("{DATA_REF}^")]), before);
    let changed = git(
        &bare,
        &[
            "diff-tree",
            "-r",
            "--name-only",
            &before,
            DATA_REF,
            "--",
            "items",
        ],
    );
    let name = ids[0].to_string();
    assert_eq!(
        changed,
        format!("items/{}/{name}.loro", &name[name.len() - 2..])
    );
    assert_eq!(sync(&b).pulled, [ids[0]]);
    assert_eq!(item(&b, ids[0]), item(&a, ids[0]));
    nothing_left_over(&clone_a);
}

#[test]
fn a_sync_right_after_a_push_reads_and_imports_nothing_of_it() {
    let scratch = Scratch::new("after-push");
    let bare = scratch.bare("remote.git");
    let clone = scratch.clone_of("a", &bare);
    let ids = create_titled(&open(&clone), (0..50).map(|n| format!("task {n}")));
    // A handle per sync, as an application or the sidedb command opens one
    assert_eq!(sync(&open(&clone)).pushed.len(), ids.len());
    // The versions of what it pushed are kept on the clone: the next sync reads none of its blobs back
    let cache = std::fs::read_dir(clone.join(".git/sidedb"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| {
            path.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("versions-")
        })
        .unwrap();
    let pushed = git(
        &bare,
        &["ls-tree", "-r", "--object-only", DATA_REF, "--", "items"],
    );
    let cached = std::fs::read_to_string(&cache).unwrap();
    for blob in pushed.lines() {
        assert!(cached.contains(blob), "{blob} isn't in the cache");
    }
    // ...and the sync right after brings nothing in and pushes nothing
    let a = open(&clone);
    let report = sync(&a);
    assert_eq!((report.pulled.len(), report.pushed.len()), (0, 0));
    assert_eq!(count(&a), ids.len());
}

#[test]
fn a_sync_runs_none_of_the_clones_hooks_and_is_committed_by_sidedb() {
    let scratch = Scratch::new("hooks");
    let bare = scratch.bare("remote.git");
    let clone = scratch.clone_of("a", &bare);
    // A hook that refuses every push, as a project's may refuse pushes it doesn't expect
    let hook = clone.join(".git/hooks/pre-push");
    std::fs::write(&hook, "#!/bin/sh\necho refused by the hook >&2\nexit 1\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let a = open(&clone);
    let id = create(&a, &Change::new().set("title", "T"));
    assert_eq!(sync(&a).pushed, [id]);
    drop(a);
    // The clone has no git user: committed by sidedb, and authored by it too
    let by = |bare: &Path| {
        git(
            bare,
            &["log", "-1", "--format=%an <%ae>|%cn <%ce>", DATA_REF],
        )
        .trim()
        .to_owned()
    };
    assert_eq!(
        by(&bare),
        "sidedb <sidedb@sidedb.invalid>|sidedb <sidedb@sidedb.invalid>"
    );
    // Once it has one, authored by its git user, and still committed by sidedb
    git(&clone, &["config", "user.name", "Ada"]);
    git(&clone, &["config", "user.email", "ada@example.com"]);
    let a = open(&clone);
    update(&a, id, &Change::new().set("title", "T2"));
    sync(&a);
    assert_eq!(
        by(&bare),
        "Ada <ada@example.com>|sidedb <sidedb@sidedb.invalid>"
    );
    // The hook is there and runs for any other push: of the same commit, which the clone wrote
    let commit = remote_head(&bare);
    let refused = std::process::Command::new("git")
        .current_dir(&clone)
        .args([
            "push",
            bare.to_str().unwrap(),
            &format!("{}:refs/other", commit.trim()),
        ])
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&refused.stderr);
    assert!(
        !refused.status.success() && said.contains("refused by the hook"),
        "{said}"
    );
}

#[test]
fn a_failed_sync_says_whether_the_remote_refused_or_wasnt_reached() {
    let scratch = Scratch::new("failure-kinds");
    // A host that takes no refs but its own kinds
    let picky = scratch.bare("picky.git");
    git(&picky, &["config", "receive.hideRefs", "refs/sidedb"]);
    // One whose hook declines every push
    let strict = scratch.bare("strict.git");
    let hook = strict.join("hooks").join("pre-receive");
    std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
    std::fs::write(&hook, "#!/bin/sh\necho not here >&2\nexit 1\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let cases = [
        ("picky", picky, SyncFailureKind::Refused),
        ("strict", strict, SyncFailureKind::Refused),
        (
            "gone",
            scratch.0.join("gone.git"),
            SyncFailureKind::Unreachable,
        ),
    ];
    for (name, remote, kind) in cases {
        let clone = scratch.clone_of(name, &remote);
        // Without the branch it would get instead (ADR-018)
        git(&clone, &["config", "sidedb.tasks.place", "ref"]);
        let db = open(&clone);
        create(&db, &Change::new().set("title", "T"));
        match db.sync_with(&SyncOptions::new().now()) {
            Err(Error::Transport(failure)) => {
                assert_eq!(failure.failure_kind(), kind, "{failure}");
            }
            other => panic!("{name}: {other:?}"),
        }
        let status = db.status().unwrap().status;
        assert_eq!(status.last_failure.unwrap().kind, kind, "{name}");
        assert!(status.pending_writes, "{name}: the write is kept");
    }
}

#[test]
fn a_remote_that_goes_silent_fails_the_sync_after_the_users_own_limit() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    // It takes each connection, and never says a word
    std::thread::spawn(move || listener.incoming().collect::<Vec<_>>());
    let scratch = Scratch::new("silent");
    let clone = scratch.clone_dir("a");
    let url = format!("http://{address}/x.git");
    git(&clone, &["remote", "add", "origin", &url]);
    git(&clone, &["config", "http.lowSpeedLimit", "1"]);
    git(&clone, &["config", "http.lowSpeedTime", "1"]);
    let db = open(&clone);
    create(&db, &Change::new().set("title", "T"));
    match db.sync_with(&SyncOptions::new().now()) {
        Err(Error::Transport(failure)) => {
            assert_eq!(failure.failure_kind(), SyncFailureKind::Unreachable);
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_remote_asking_for_credentials_fails_the_sync_without_prompting() {
    use std::io::{Read, Write};
    // A server that asks every request for credentials
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut request = [0; 4096];
            let _ = stream.read(&mut request);
            let _ = stream.write_all(
                b"HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Basic realm=\"sidedb\"\r\n\
                  Content-Length: 0\r\nConnection: close\r\n\r\n",
            );
        }
    });
    let scratch = Scratch::new("credentials");
    let remote = format!("http://{address}/remote.git");
    let clone = scratch.clone_of("a", Path::new(&remote));
    // A program that would ask the user, as a desktop's askpass dialog does: it only leaves a mark here
    let asked = scratch.0.join("asked");
    let askpass = scratch.0.join("askpass.sh");
    std::fs::write(
        &askpass,
        format!(
            "#!/bin/sh\necho asked > '{}'\necho secret\n",
            asked.display()
        ),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&askpass, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    git(
        &clone,
        &["config", "core.askPass", askpass.to_str().unwrap()],
    );
    let a = open(&clone);
    create(&a, &Change::new().set("title", "T"));
    // It fails at once, saying why, instead of waiting at the terminal or in a dialog for a user name
    match a.sync_with(&SyncOptions::new().now()) {
        Err(Error::Transport(TransportError::Git { stderr, .. })) => {
            assert!(stderr.contains("terminal prompts disabled"), "{stderr}");
        }
        other => panic!("{other:?}"),
    }
    assert!(!asked.exists(), "the askpass program ran");
}

#[test]
fn a_database_is_kept_out_of_the_working_tree_one_per_name() {
    let scratch = Scratch::new("in-repository");
    let clone = scratch.clone_dir("clone");
    let id = create(&open(&clone), &Change::new().set("title", "kept"));
    // Nothing in the working tree, nothing for git to commit, and no name that says what it is
    assert_eq!(git(&clone, &["status", "--porcelain", "--ignored"]), "");
    let mut kept = Vec::new();
    let mut folders = vec![clone.join(".git").join("sidedb")];
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            kept.push(path.file_name().unwrap().to_string_lossy().into_owned());
            if path.is_dir() {
                folders.push(path);
            }
        }
    }
    assert!(
        kept.iter()
            .all(|name| !name.contains("tasks") && !name.contains("sqlite")),
        "{kept:?}"
    );
    // Found again from any folder in the clone, and from a worktree of it
    let deeper = clone.join("a").join("b");
    std::fs::create_dir_all(&deeper).unwrap();
    assert!(holds(&open(&deeper), id));
    // The test's own commit, for the worktree: its git user given here, as the clone has none
    git(
        &clone,
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.invalid",
            "commit",
            "--allow-empty",
            "--quiet",
            "-m",
            "first",
        ],
    );
    let worktree = scratch.0.join("worktree");
    git(
        &clone,
        &["worktree", "add", "--quiet", worktree.to_str().unwrap()],
    );
    assert!(holds(&open(&worktree), id));
    // Another name is another database
    assert!(!holds(&open_named(&clone, "notes"), id));
    // Outside a clone, git's refusal
    let outside = scratch.0.join("not-a-clone");
    std::fs::create_dir_all(&outside).unwrap();
    assert!(matches!(
        GitRepository::open(&RepositoryOptions::new(&outside)),
        Err(Error::Transport(TransportError::Git { .. }))
    ));
}

#[test]
fn a_database_syncs_by_its_name_through_origin_or_the_remote_git_config_names() {
    let scratch = Scratch::new("by-name");
    let (origin, other) = (scratch.bare("origin.git"), scratch.bare("other.git"));
    let a = scratch.clone_of("a", &origin);
    let b = scratch.clone_dir("b");
    git(&b, &["remote", "add", "elsewhere", other.to_str().unwrap()]);
    git(&b, &["config", "sidedb.tasks.remote", "elsewhere"]);
    for clone in [&a, &b] {
        let db = open(clone);
        create(&db, &Change::new().set("title", "by name"));
        sync(&db);
    }
    // Each pushed to its own remote, at the ref named after the database
    for remote in [&origin, &other] {
        let refs = git(remote, &["for-each-ref", "--format=%(refname)"]);
        assert_eq!(refs, DATA_REF);
    }
    // The clone's copy of what it synced is read without the network
    std::fs::rename(&other, scratch.0.join("gone.git")).unwrap();
    let log = open(&b).log(&LogQuery::new().limit(10)).unwrap();
    assert_eq!((log.entries.len(), log.next), (1, None));
    assert_eq!(log.entries[0].items.len(), 1);
}

#[test]
fn a_log_is_read_a_page_at_a_time_whatever_is_synced_between() {
    let scratch = Scratch::new("log-pages");
    let bare = scratch.bare("remote.git");
    let clone = scratch.clone_of("a", &bare);
    let db = open(&clone);
    for title in ["1", "2", "3"] {
        create(&db, &Change::new().set("title", title));
        sync(&db);
    }
    let whole = db.log(&LogQuery::new()).unwrap().entries;
    assert_eq!(whole.len(), 3);
    let two = LogQuery::new().limit(2);
    let first = db.log(&two).unwrap();
    assert_eq!(first.entries, whole[..2]);
    create(&db, &Change::new().set("title", "between"));
    sync(&db);
    let last = db.log(&two.after(first.next.unwrap())).unwrap();
    assert_eq!((last.entries.as_slice(), last.next), (&whole[2..], None));

    // A commit of the clone's own, in no database's history
    git(&clone, &["config", "user.name", "Ada"]);
    git(&clone, &["config", "user.email", "ada@example.com"]);
    git(
        &clone,
        &["commit", "--quiet", "--allow-empty", "-m", "code"],
    );
    let head = git(&clone, &["rev-parse", "HEAD"]);
    let outside = format!("log.{head}").parse().unwrap();
    assert!(matches!(
        db.log(&LogQuery::new().after(outside)),
        Err(Error::Transport(TransportError::Revision {
            reason: RevisionRefusal::OutsideHistory { .. },
            ..
        }))
    ));
}

#[test]
fn a_remote_ref_deleted_is_pushed_back() {
    let scratch = Scratch::new("deleted");
    let bare = scratch.bare("remote.git");
    let a = open(&scratch.clone_of("a", &bare));
    let id = create(&a, &Change::new().set("title", "kept"));
    sync(&a);
    git(&bare, &["update-ref", "-d", DATA_REF]);

    assert_eq!(sync(&a).pushed, [id]);
    let b = open(&scratch.clone_of("b", &bare));
    sync(&b);
    assert_eq!(item(&b, id), item(&a, id));
}

#[test]
fn a_remote_ref_rewritten_is_merged_and_pushed_back() {
    let scratch = Scratch::new("rewritten");
    let bare = scratch.bare("remote.git");
    let elsewhere = scratch.bare("elsewhere.git");
    let a = open(&scratch.clone_of("a", &bare));
    let c = open(&scratch.clone_of("c", &elsewhere));
    let ours = create(&a, &Change::new().set("title", "ours"));
    sync(&a);

    // Another history entirely, forced over the remote ref
    let theirs = create(&c, &Change::new().set("title", "theirs"));
    sync(&c);
    let unrelated = remote_head(&elsewhere);
    git(
        &elsewhere,
        &[
            "push",
            "--quiet",
            "--force",
            bare.to_str().unwrap(),
            &format!("{unrelated}:{DATA_REF}"),
        ],
    );

    let report = sync(&a);
    assert_eq!(report.pulled, [theirs]);
    assert_eq!(report.pushed, [ours]);
    let b = open(&scratch.clone_of("b", &bare));
    sync(&b);
    assert!(holds(&b, ours) && holds(&b, theirs));
}

/// A program for `remote.<name>.receivepack` that, the first time it runs, moves the bare remote's data ref to
/// `staged` before the push it serves reaches it, as a replica that pushed first would; then serves the push.
#[cfg(unix)]
fn racing_receive_pack(scratch: &Scratch, bare: &Path, staged: &str) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let once = scratch.0.join("race-once");
    std::fs::write(&once, "").unwrap();
    let program = scratch.0.join("racing-receive-pack");
    std::fs::write(
        &program,
        format!(
            "#!/bin/sh\nif [ -e '{once}' ]; then\n  rm '{once}'\n  git --git-dir='{bare}' update-ref {DATA_REF} {staged}\nfi\nexec git receive-pack \"$@\"\n",
            once = once.display(),
            bare = bare.display(),
        ),
    )
    .unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    program
}

#[cfg(unix)]
#[test]
fn a_push_another_replica_beat_is_refused_and_the_sync_pulls_and_pushes_again() {
    let scratch = Scratch::new("conflict");
    let bare = scratch.bare("remote.git");
    let clone_b = scratch.clone_of("b", &bare);
    let (a, b) = (open(&scratch.clone_of("a", &bare)), open(&clone_b));
    let id = create(&a, &Change::new().set("title", "shared"));
    sync(&a);
    sync(&b);

    // a's push, kept aside, and the remote put back as it was: it lands while b pushes, after b fetched
    let before = remote_head(&bare);
    update(&a, id, &Change::new().set("status", "a was first"));
    sync(&a);
    let staged = remote_head(&bare);
    git(&bare, &["update-ref", DATA_REF, &before]);
    let program = racing_receive_pack(&scratch, &bare, &staged);
    git(
        &clone_b,
        &[
            "config",
            "remote.origin.receivepack",
            program.to_str().unwrap(),
        ],
    );

    // b's push is refused, as the remote moved since b fetched; its sync pulls a's change and pushes again
    let new = create(&b, &Change::new().set("title", "b's"));
    let report = sync(&b);
    assert_eq!(report.pushed, [new]);
    assert_eq!(
        field(&b, id, "status"),
        Some(Value::Scalar("a was first".into()))
    );
    assert!(!scratch.0.join("race-once").exists(), "the race didn't run");
    git(&bare, &["merge-base", "--is-ancestor", &staged, DATA_REF]);
    sync(&a);
    assert_eq!(item(&a, new), item(&b, new));
}

#[test]
fn a_sync_with_nothing_new_writes_nothing() {
    let scratch = Scratch::new("quiet");
    let bare = scratch.bare("remote.git");
    let clone_a = scratch.clone_of("a", &bare);
    let a = open(&clone_a);
    create(&a, &Change::new().set("title", "T"));
    sync(&a);
    let remote_before = remote_head(&bare);
    let objects_before = git(&clone_a, &["count-objects", "-v"]);

    let report = sync(&a);
    assert!(report.pulled.is_empty() && report.pushed.is_empty());
    assert_eq!(remote_head(&bare), remote_before);
    assert_eq!(git(&clone_a, &["count-objects", "-v"]), objects_before);
}

/// Pushes a commit on the remote's data ref whose `store.json` is `json`, as a later sidedb would; returns it
fn rewrite_store_json(scratch: &Scratch, clone_a: &Path, bare: &Path, json: &[u8]) -> String {
    let remote = bare.to_str().unwrap();
    git(
        clone_a,
        &[
            "fetch",
            "--quiet",
            remote,
            &format!("+{DATA_REF}:refs/later"),
        ],
    );
    let index = scratch.0.join("later-index");
    let run = |args: &[&str], input: &[u8]| {
        use std::io::Write;
        let mut child = std::process::Command::new("git")
            .current_dir(clone_a)
            .env("GIT_INDEX_FILE", &index)
            .args(args)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(input).unwrap();
        String::from_utf8(child.wait_with_output().unwrap().stdout)
            .unwrap()
            .trim()
            .to_owned()
    };
    let blob = run(&["hash-object", "-w", "--stdin"], json);
    run(&["read-tree", "refs/later"], b"");
    run(
        &[
            "update-index",
            "--cacheinfo",
            &format!("100644,{blob},store.json"),
        ],
        b"",
    );
    let tree = run(&["write-tree"], b"");
    let commit = git(
        clone_a,
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.invalid",
            "commit-tree",
            &tree,
            "-p",
            "refs/later",
            "-m",
            "later",
        ],
    );
    git(
        clone_a,
        &["push", "--quiet", remote, &format!("{commit}:{DATA_REF}")],
    );
    commit
}

#[test]
fn a_store_of_a_later_format_is_neither_read_nor_written() {
    let scratch = Scratch::new("format");
    let bare = scratch.bare("remote.git");
    let clone_a = scratch.clone_of("a", &bare);
    let a = open(&clone_a);
    create(&a, &Change::new().set("title", "T"));
    sync(&a);
    let commit = rewrite_store_json(&scratch, &clone_a, &bare, br#"{"format":2,"fan_out":2}"#);

    create(&a, &Change::new().set("title", "not pushed"));
    let error = a.sync_with(&SyncOptions::new().now()).unwrap_err();
    assert!(
        matches!(
            error,
            Error::Transport(TransportError::UnsupportedStore { found: 2, .. })
        ),
        "{error}"
    );
    assert_eq!(remote_head(&bare), commit);
}

#[test]
fn a_remote_store_a_later_loro_wrote_is_pulled_from_and_never_pushed_to() {
    let scratch = Scratch::new("later-loro");
    let bare = scratch.bare("remote.git");
    let clone_a = scratch.clone_of("a", &bare);
    let a = open(&clone_a);
    let id = create(&a, &Change::new().set("title", "T"));
    sync(&a);
    let commit = rewrite_store_json(
        &scratch,
        &clone_a,
        &bare,
        br#"{"format":1,"fan_out":2,"loro":"99.0.0"}"#,
    );

    // Read: a new replica with nothing to push pulls the item; its own record isn't written
    let b = open_without_schema(&scratch.clone_of("b", &bare), NAME);
    assert_eq!(sync(&b).pulled, [id]);
    assert_eq!(remote_head(&bare), commit);
    // Never written: a change is refused at the push, and stays here
    update(&b, id, &Change::new().set("status", "kept here"));
    let error = b.sync_with(&SyncOptions::new().now()).unwrap_err();
    assert!(
        matches!(&error, Error::Transport(TransportError::NewerDocumentFormat { found, .. }) if found == "99.0.0"),
        "{error}"
    );
    assert_eq!(remote_head(&bare), commit);
    assert_eq!(
        field(&b, id, "status"),
        Some(Value::Scalar("kept here".into()))
    );
}

#[test]
fn a_database_name_no_ref_can_hold_is_refused() {
    let scratch = Scratch::new("names");
    let clone = scratch.clone_dir("a");
    let repo = GitRepository::open(&RepositoryOptions::new(&clone)).unwrap();
    for bad in ["bad..name", "with space", "ends.lock", "a/../b"] {
        assert!(repo.create(bad).is_err(), "{bad:?}");
    }
    // A database's ref is under sidedb's own namespace, whatever its name: never a branch or a tag
    repo.create("main").unwrap();
    assert_eq!(repo.database("main").unwrap().name(), "main");
}

#[test]
fn files_in_the_ref_that_arent_items_are_left_alone() {
    let scratch = Scratch::new("strays");
    let bare = scratch.bare("remote.git");
    let clone_a = scratch.clone_of("a", &bare);
    let a = open(&clone_a);
    let id = create(&a, &Change::new().set("title", "T"));
    sync(&a);
    // Someone commits stray files into the ref's tree
    let remote = bare.to_str().unwrap();
    git(
        &clone_a,
        &[
            "fetch",
            "--quiet",
            remote,
            &format!("{DATA_REF}:refs/stray"),
        ],
    );
    // The empty blob: git's stdin is closed
    let blob = git(&clone_a, &["hash-object", "-w", "--stdin"]);
    let index = scratch.0.join("stray-index");
    let index = index.to_str().unwrap();
    let with_index = |args: &[&str]| {
        let output = std::process::Command::new("git")
            .current_dir(&clone_a)
            .env("GIT_INDEX_FILE", index)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    };
    with_index(&["read-tree", "refs/stray"]);
    let item_path = format!("items/zz/{id}.loro");
    for path in [
        "notes.txt",
        "items/README.loro",
        "items/zz/not-an-id.loro",
        item_path.as_str(),
    ] {
        with_index(&[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("100644,{blob},{path}"),
        ]);
    }
    let tree = with_index(&["write-tree"]);
    let commit = git(
        &clone_a,
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.invalid",
            "commit-tree",
            &tree,
            "-p",
            "refs/stray",
            "-m",
            "stray",
        ],
    );
    git(
        &clone_a,
        &["push", "--quiet", remote, &format!("{commit}:{DATA_REF}")],
    );

    // Another replica takes the item and nothing of the stray files
    let b = open(&scratch.clone_of("b", &bare));
    let report = sync(&b);
    assert_eq!((report.pulled, report.refused), (vec![id], vec![]));
    assert_eq!(
        b.items()
            .list(&Query::all())
            .unwrap()
            .into_iter()
            .map(|item| item.id())
            .collect::<Vec<ItemId>>(),
        [id]
    );
    // A sync keeps them: it builds on the tree it fetched
    update(&a, id, &Change::new().set("status", "kept"));
    sync(&a);
    let files = git(
        &clone_a,
        &["ls-tree", "-r", "--name-only", &remote_head(&bare)],
    );
    assert!(files.lines().any(|f| f == "notes.txt"), "{files}");
}
