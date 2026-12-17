//! The git-ref transport on real git (S10): two clones of one bare repository converge, offline edits included; a
//! remote ref deleted or rewritten is merged and pushed back; a push another replica beat is pulled and pushed again;
//! documents are stored byte for byte, whatever conversions the clone's git config asks for.

#[path = "common/git.rs"]
mod common;

use common::{DATA_REF, Scratch, git, transport};
use sidedb::{
    Change, GitTransport, ItemId, Query, ReplicaRecord, Transport, TransportError, Value, Version,
};

fn status(store: &sidedb::Store, id: sidedb::ItemId) -> Option<Value> {
    store.get(id).unwrap()?.field("status").cloned()
}

#[test]
fn two_clones_converge_offline_edits_included() {
    let scratch = Scratch::new("converge");
    let bare = scratch.bare("remote.git");
    let (clone_a, clone_b) = (scratch.clone_dir("a"), scratch.clone_dir("b"));
    let (mut a, mut b) = (scratch.store("a"), scratch.store("b"));
    let (mut to_a, mut to_b) = (transport(&clone_a, &bare), transport(&clone_b, &bare));

    let first = a
        .put(
            Change::create("task")
                .set("title", "first")
                .set("status", "todo"),
        )
        .unwrap();
    let second = a
        .put(
            Change::create("task")
                .set("title", "second")
                .set_text("description", "Some text."),
        )
        .unwrap();
    assert_eq!(a.sync(&mut to_a).unwrap().pushed.len(), 2);
    assert_eq!(b.sync(&mut to_b).unwrap().pulled, [first, second]);
    assert_eq!(b.get(second).unwrap(), a.get(second).unwrap());

    // a goes offline: its sync fails, and its edits wait in its store
    let mut offline = transport(&clone_a, &scratch.0.join("unreachable.git"));
    a.put(Change::update(first).set("status", "done")).unwrap();
    a.put(Change::update(second).insert_text("description", 0, "Offline. "))
        .unwrap();
    let offline_new = a
        .put(Change::create("task").set("title", "made offline"))
        .unwrap();
    assert!(matches!(
        a.sync(&mut offline),
        Err(sidedb::Error::Transport(_))
    ));
    // b edits online meanwhile
    b.put(Change::update(second).set("title", "renamed by b"))
        .unwrap();
    b.sync(&mut to_b).unwrap();

    // Back online: both converge
    a.sync(&mut to_a).unwrap();
    b.sync(&mut to_b).unwrap();
    for id in [first, second, offline_new] {
        assert_eq!(a.get(id).unwrap(), b.get(id).unwrap(), "{id}");
    }
    assert_eq!(status(&b, first), Some(Value::Scalar("done".into())));
    let description = b
        .get(second)
        .unwrap()
        .unwrap()
        .field("description")
        .cloned();
    assert_eq!(description, Some(Value::Text("Offline. Some text.".into())));
    assert_eq!(b.query(&Query::kind("task")).unwrap().len(), 3);
}

#[test]
fn documents_are_stored_byte_for_byte_whatever_the_clones_conversions() {
    let scratch = Scratch::new("no-filters");
    let bare = scratch.bare("remote.git");
    let (clone_a, clone_b) = (scratch.clone_dir("a"), scratch.clone_dir("b"));
    // a's git converts every file it stores as text, CRLF to LF, as a Windows user's config may
    git(&clone_a, &["config", "core.autocrlf", "true"]);
    std::fs::write(clone_a.join(".git/info/attributes"), "* text\n").unwrap();
    let (mut a, mut b) = (scratch.store("a"), scratch.store("b"));
    let (mut to_a, mut to_b) = (transport(&clone_a, &bare), transport(&clone_b, &bare));

    let id = a
        .put(
            Change::create("task")
                .set("title", "one\r\ntwo")
                .set_text("description", "a\r\nb\r\n\r\n"),
        )
        .unwrap();
    a.sync(&mut to_a).unwrap();
    assert_eq!(b.sync(&mut to_b).unwrap().pulled, [id]);
    assert_eq!(b.get(id).unwrap(), a.get(id).unwrap());
    let title = b.get(id).unwrap().unwrap().field("title").cloned();
    assert_eq!(title, Some(Value::Scalar("one\r\ntwo".into())));
}

/// What the objects of `clone`'s git folder number: `count` loose, `in-pack` packed, and `packs`.
fn objects(clone: &std::path::Path) -> (String, String, String) {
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

#[test]
fn a_push_is_written_from_memory_as_one_pack_and_read_back_byte_for_byte() {
    let scratch = Scratch::new("pack");
    let bare = scratch.bare("remote.git");
    let (clone_a, clone_b) = (scratch.clone_dir("a"), scratch.clone_dir("b"));
    // a's git converts what it stores as text: nothing it pushes goes through that
    git(&clone_a, &["config", "core.autocrlf", "true"]);
    std::fs::write(clone_a.join(".git/info/attributes"), "* text\n").unwrap();
    // Bytes framed by their length: ones that read as the stream's own commands, every byte value, none, line ends,
    // one of a mebibyte; and enough more that git keeps them as a pack (fast-import unpacks fewer than 100 objects)
    let mut documents: Vec<(ItemId, Vec<u8>)> = [
        b"\ndone\ncommit refs/heads/main\nget-mark :1\ndata 3\n".to_vec(),
        Vec::new(),
        (0..=255).collect(),
        b"one\r\ntwo\r\n".to_vec(),
        vec![b'x'; 1 << 20],
    ]
    .into_iter()
    .chain((0..150).map(|n| format!("document {n}").into_bytes()))
    .enumerate()
    .map(|(n, bytes)| {
        let id: ItemId = format!("0190f0e0-1111-7000-8000-{n:012x}").parse().unwrap();
        (id, bytes)
    })
    .collect();
    // An empty version: these aren't documents, and the transport takes them as they are
    let version = Version::from_bytes(&[0]).unwrap();
    let record = ReplicaRecord {
        replica: scratch.store("a").replica(),
        time: 0,
        merged_all: true,
        forget_before: 0,
    };
    let mut to_a = transport(&clone_a, &bare);
    assert_eq!(to_a.list().unwrap().len(), 0);
    for (id, bytes) in &documents {
        to_a.store(*id, bytes, &version, None).unwrap();
    }
    to_a.finish(&record).unwrap();
    let first = git(&bare, &["rev-parse", DATA_REF]);

    // One pack, no loose object, no ref of its own left, and no temporary file
    let (loose, packed, packs) = objects(&clone_a);
    assert_eq!((loose.as_str(), packs.as_str()), ("0", "1"));
    assert!(
        packed.parse::<usize>().unwrap() > documents.len(),
        "{packed}"
    );
    assert_eq!(git(&clone_a, &["for-each-ref", "refs/sidedb/push"]), "");
    if let Ok(entries) = std::fs::read_dir(clone_a.join(".git/sidedb")) {
        for entry in entries {
            let name = entry.unwrap().file_name().to_string_lossy().into_owned();
            assert!(name.starts_with("versions-"), "{name}");
        }
    }

    // Another clone reads each back byte for byte
    let read_back = |documents: &[(ItemId, Vec<u8>)]| {
        let mut to_b = transport(&clone_b, &bare);
        let listed: Vec<ItemId> = to_b.list().unwrap().into_iter().map(|i| i.id).collect();
        let mut ids: Vec<ItemId> = documents.iter().map(|(id, _)| *id).collect();
        ids.sort();
        assert_eq!(listed, ids);
        for (id, bytes) in documents {
            assert_eq!(&to_b.fetch(*id).unwrap(), bytes, "{id}");
        }
    };
    read_back(&documents);

    // A later push of one: on the first commit, the other documents kept as they were
    let mut to_a = transport(&clone_a, &bare);
    to_a.list().unwrap();
    let (id, _) = documents[0];
    to_a.store(id, b"changed", &version, Some(&version))
        .unwrap();
    to_a.finish(&record).unwrap();
    assert_eq!(git(&bare, &["rev-parse", &format!("{DATA_REF}^")]), first);
    documents[0].1 = b"changed".to_vec();
    read_back(&documents);
    assert_eq!(git(&clone_a, &["for-each-ref", "refs/sidedb/push"]), "");
}

#[test]
fn a_sync_right_after_a_push_reads_and_imports_nothing_of_it() {
    let scratch = Scratch::new("after-push");
    let bare = scratch.bare("remote.git");
    let clone = scratch.clone_dir("a");
    let mut a = scratch.store("a");
    let changes: Vec<Change> = (0..50)
        .map(|n| Change::create("task").set("title", format!("task {n}")))
        .collect();
    let ids = a.put_all(changes).unwrap();
    // A transport per sync, as an application or the sidedb command opens one
    assert_eq!(
        a.sync(&mut transport(&clone, &bare)).unwrap().pushed.len(),
        ids.len()
    );
    // The versions of what it pushed are kept on the clone: the next transport reads none of its blobs back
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
    let report = a.sync(&mut transport(&clone, &bare)).unwrap();
    assert_eq!((report.pulled.len(), report.pushed.len()), (0, 0));
    assert_eq!(a.query(&Query::kind("task")).unwrap().len(), ids.len());
}

#[test]
fn a_sync_runs_none_of_the_clones_hooks_and_is_committed_by_sidedb() {
    let scratch = Scratch::new("hooks");
    let bare = scratch.bare("remote.git");
    let clone = scratch.clone_dir("a");
    // A hook that refuses every push, as a project's may refuse pushes it doesn't expect
    let hook = clone.join(".git/hooks/pre-push");
    std::fs::write(&hook, "#!/bin/sh\necho refused by the hook >&2\nexit 1\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let mut a = scratch.store("a");
    let id = a.put(Change::create("task").set("title", "T")).unwrap();
    assert_eq!(a.sync(&mut transport(&clone, &bare)).unwrap().pushed, [id]);
    // The clone has no git user: committed by sidedb, and authored by it too
    let by = |bare: &std::path::Path| {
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
    a.put(Change::update(id).set("title", "T2")).unwrap();
    a.sync(&mut transport(&clone, &bare)).unwrap();
    assert_eq!(
        by(&bare),
        "Ada <ada@example.com>|sidedb <sidedb@sidedb.invalid>"
    );
    // The hook is there and runs for any other push: of the same commit, which the clone wrote
    let commit = git(&bare, &["rev-parse", DATA_REF]);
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
    let clone = scratch.clone_dir("a");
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
    let mut a = scratch.store("a");
    a.put(Change::create("task").set("title", "T")).unwrap();
    let remote = format!("http://{address}/remote.git");
    let mut transport = GitTransport::new(&clone, &remote, DATA_REF).unwrap();
    // It fails at once, saying why, instead of waiting at the terminal or in a dialog for a user name
    match a.sync(&mut transport) {
        Err(sidedb::Error::Transport(TransportError::Git { stderr, .. })) => {
            assert!(stderr.contains("terminal prompts disabled"), "{stderr}");
        }
        other => panic!("{other:?}"),
    }
    assert!(!asked.exists(), "the askpass program ran");
}

#[test]
fn a_store_opened_in_a_repository_is_kept_out_of_the_working_tree_one_per_name() {
    let scratch = Scratch::new("in-repository");
    let clone = scratch.clone_dir("clone");
    let id = {
        let mut store =
            sidedb::Store::open_in_repository(&clone, "tasks", common::schema()).unwrap();
        store
            .put(Change::create("task").set("title", "kept"))
            .unwrap()
    };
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
    let again = sidedb::Store::open_in_repository(&deeper, "tasks", common::schema()).unwrap();
    assert!(again.get(id).unwrap().is_some());
    drop(again);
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
    let from_worktree =
        sidedb::Store::open_in_repository(&worktree, "tasks", common::schema()).unwrap();
    assert!(from_worktree.get(id).unwrap().is_some());
    // Another name is another store
    let other = sidedb::Store::open_in_repository(&clone, "notes", common::schema()).unwrap();
    assert_eq!(other.get(id).unwrap(), None);
    // Outside a clone, git's refusal
    let outside = scratch.0.join("not-a-clone");
    std::fs::create_dir_all(&outside).unwrap();
    assert!(matches!(
        sidedb::Store::open_in_repository(&outside, "tasks", common::schema()),
        Err(sidedb::Error::Transport(TransportError::Git { .. }))
    ));
}

#[test]
fn a_database_syncs_by_its_name_through_origin_or_the_remote_git_config_names() {
    let scratch = Scratch::new("by-name");
    let (origin, other) = (scratch.bare("origin.git"), scratch.bare("other.git"));
    let (a, b) = (scratch.clone_dir("a"), scratch.clone_dir("b"));
    git(&a, &["remote", "add", "origin", origin.to_str().unwrap()]);
    git(&b, &["remote", "add", "elsewhere", other.to_str().unwrap()]);
    git(&b, &["config", "sidedb.tasks.remote", "elsewhere"]);
    let sync = |clone: &std::path::Path| {
        let mut store =
            sidedb::Store::open_in_repository(clone, "tasks", common::schema()).unwrap();
        store
            .put(Change::create("task").set("title", "by name"))
            .unwrap();
        let mut transport = GitTransport::for_database(clone, "tasks").unwrap();
        store.sync(&mut transport).unwrap();
    };
    sync(&a);
    sync(&b);
    // Each pushed to its own remote, at the ref named after the database
    for remote in [&origin, &other] {
        let refs = git(remote, &["for-each-ref", "--format=%(refname)"]);
        assert_eq!(refs, "refs/sidedb/db/tasks");
    }
    // The clone's copy of what it synced is found by name, without the network
    let synced = sidedb::GitRepository::last_sync_of(&b, "tasks").unwrap();
    assert_eq!(
        synced.source(),
        &sidedb::RefSource::LastSync("elsewhere".into())
    );
    assert_eq!(synced.database("tasks").unwrap().unwrap().items(), 1);
    assert_eq!(synced.database("notes").unwrap(), None);
}

#[test]
fn a_remote_ref_deleted_is_pushed_back() {
    let scratch = Scratch::new("deleted");
    let bare = scratch.bare("remote.git");
    let clone_a = scratch.clone_dir("a");
    let mut a = scratch.store("a");
    let mut to_a = transport(&clone_a, &bare);
    let id = a.put(Change::create("task").set("title", "kept")).unwrap();
    a.sync(&mut to_a).unwrap();
    git(&bare, &["update-ref", "-d", DATA_REF]);

    assert_eq!(a.sync(&mut to_a).unwrap().pushed, [id]);
    let (clone_b, mut b) = (scratch.clone_dir("b"), scratch.store("b"));
    b.sync(&mut transport(&clone_b, &bare)).unwrap();
    assert_eq!(b.get(id).unwrap(), a.get(id).unwrap());
}

#[test]
fn a_remote_ref_rewritten_is_merged_and_pushed_back() {
    let scratch = Scratch::new("rewritten");
    let bare = scratch.bare("remote.git");
    let elsewhere = scratch.bare("elsewhere.git");
    let (clone_a, clone_c) = (scratch.clone_dir("a"), scratch.clone_dir("c"));
    let (mut a, mut c) = (scratch.store("a"), scratch.store("c"));
    let ours = a.put(Change::create("task").set("title", "ours")).unwrap();
    a.sync(&mut transport(&clone_a, &bare)).unwrap();

    // Another history entirely, forced over the remote ref
    let theirs = c
        .put(Change::create("task").set("title", "theirs"))
        .unwrap();
    c.sync(&mut transport(&clone_c, &elsewhere)).unwrap();
    let unrelated = git(&elsewhere, &["rev-parse", DATA_REF]);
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

    let report = a.sync(&mut transport(&clone_a, &bare)).unwrap();
    assert_eq!(report.pulled, [theirs]);
    assert_eq!(report.pushed, [ours]);
    let (clone_b, mut b) = (scratch.clone_dir("b"), scratch.store("b"));
    b.sync(&mut transport(&clone_b, &bare)).unwrap();
    assert!(b.get(ours).unwrap().is_some() && b.get(theirs).unwrap().is_some());
}

#[test]
fn a_push_another_replica_beat_is_a_conflict_and_the_sync_pushes_again() {
    let scratch = Scratch::new("conflict");
    let bare = scratch.bare("remote.git");
    let (clone_a, clone_b) = (scratch.clone_dir("a"), scratch.clone_dir("b"));
    let (mut a, mut b) = (scratch.store("a"), scratch.store("b"));
    let id = a
        .put(Change::create("task").set("title", "shared"))
        .unwrap();
    a.sync(&mut transport(&clone_a, &bare)).unwrap();
    b.sync(&mut transport(&clone_b, &bare)).unwrap();

    // b lists, then a pushes, then b stores and finishes on the tree it listed
    let mut to_b = transport(&clone_b, &bare);
    let listed = to_b.list().unwrap();
    a.put(Change::update(id).set("status", "a was first"))
        .unwrap();
    a.sync(&mut transport(&clone_a, &bare)).unwrap();
    let new = b.put(Change::create("task").set("title", "b's")).unwrap();
    assert!(listed.iter().all(|item| item.id != new));
    // What b's sync would store, by hand: a document and a version for a new item
    to_b.store(new, b"placeholder", &listed[0].version, None)
        .unwrap();
    let record = ReplicaRecord {
        replica: b.replica(),
        time: 0,
        merged_all: true,
        forget_before: 0,
    };
    assert!(matches!(
        to_b.finish(&record),
        Err(TransportError::Conflict)
    ));

    // The store's sync pulls a's change and pushes again
    let report = b.sync(&mut transport(&clone_b, &bare)).unwrap();
    assert_eq!(report.pushed, [new]);
    assert_eq!(status(&b, id), Some(Value::Scalar("a was first".into())));
    a.sync(&mut transport(&clone_a, &bare)).unwrap();
    assert_eq!(a.get(new).unwrap(), b.get(new).unwrap());
}

#[test]
fn a_sync_with_nothing_new_writes_nothing() {
    let scratch = Scratch::new("quiet");
    let bare = scratch.bare("remote.git");
    let clone_a = scratch.clone_dir("a");
    let mut a = scratch.store("a");
    let mut to_a = transport(&clone_a, &bare);
    a.put(Change::create("task").set("title", "T")).unwrap();
    a.sync(&mut to_a).unwrap();
    let remote_before = git(&bare, &["rev-parse", DATA_REF]);
    let objects_before = git(&clone_a, &["count-objects", "-v"]);

    let report = a.sync(&mut to_a).unwrap();
    assert!(report.pulled.is_empty() && report.pushed.is_empty());
    assert_eq!(git(&bare, &["rev-parse", DATA_REF]), remote_before);
    assert_eq!(git(&clone_a, &["count-objects", "-v"]), objects_before);
}

/// Pushes a commit on the remote's data ref whose `store.json` is `json`, as a later sidedb would; returns it
fn rewrite_store_json(
    scratch: &Scratch,
    clone_a: &std::path::Path,
    bare: &std::path::Path,
    json: &[u8],
) -> String {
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
    let (clone_a, mut a) = (scratch.clone_dir("a"), scratch.store("a"));
    a.put(Change::create("task").set("title", "T")).unwrap();
    a.sync(&mut transport(&clone_a, &bare)).unwrap();
    let commit = rewrite_store_json(&scratch, &clone_a, &bare, br#"{"format":2,"fan_out":2}"#);

    a.put(Change::create("task").set("title", "not pushed"))
        .unwrap();
    let error = a.sync(&mut transport(&clone_a, &bare)).unwrap_err();
    assert!(
        matches!(
            error,
            sidedb::Error::Transport(TransportError::UnsupportedStore { found: 2, .. })
        ),
        "{error}"
    );
    assert_eq!(git(&bare, &["rev-parse", DATA_REF]), commit);
}

#[test]
fn a_remote_store_a_later_loro_wrote_is_pulled_from_and_never_pushed_to() {
    let scratch = Scratch::new("later-loro");
    let bare = scratch.bare("remote.git");
    let (clone_a, clone_b) = (scratch.clone_dir("a"), scratch.clone_dir("b"));
    let (mut a, mut b) = (scratch.store("a"), scratch.store("b"));
    let id = a.put(Change::create("task").set("title", "T")).unwrap();
    a.sync(&mut transport(&clone_a, &bare)).unwrap();
    let commit = rewrite_store_json(
        &scratch,
        &clone_a,
        &bare,
        br#"{"format":1,"fan_out":2,"loro":"99.0.0"}"#,
    );

    // Read: a new replica pulls the item; its own record isn't written
    assert_eq!(
        b.sync(&mut transport(&clone_b, &bare)).unwrap().pulled,
        [id]
    );
    assert_eq!(git(&bare, &["rev-parse", DATA_REF]), commit);
    // Never written: a change is refused at the push, and stays here
    b.put(Change::update(id).set("status", "kept here"))
        .unwrap();
    let error = b.sync(&mut transport(&clone_b, &bare)).unwrap_err();
    assert!(
        matches!(&error, sidedb::Error::Transport(TransportError::NewerLoro { found, .. }) if found == "99.0.0"),
        "{error}"
    );
    assert_eq!(git(&bare, &["rev-parse", DATA_REF]), commit);
    assert_eq!(status(&b, id), Some(Value::Scalar("kept here".into())));
}

#[test]
fn a_data_ref_among_branches_or_tags_is_refused() {
    let scratch = Scratch::new("refs");
    let clone = scratch.clone_dir("a");
    for bad in ["refs/heads/main", "refs/tags/v1", "main", "refs/bad..name"] {
        assert!(GitTransport::new(&clone, "origin", bad).is_err(), "{bad:?}");
    }
    assert!(GitTransport::new(&clone, "origin", "refs/atm/data").is_ok());
}

#[test]
fn files_in_the_ref_that_arent_items_are_left_alone() {
    let scratch = Scratch::new("strays");
    let bare = scratch.bare("remote.git");
    let (clone_a, mut a) = (scratch.clone_dir("a"), scratch.store("a"));
    let id = a.put(Change::create("task").set("title", "T")).unwrap();
    a.sync(&mut transport(&clone_a, &bare)).unwrap();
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
    for path in [
        "notes.txt",
        "items/README.loro",
        "items/zz/not-an-id.loro",
        &format!("items/zz/{id}.loro"),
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

    let mut to_b = transport(&scratch.clone_dir("b"), &bare);
    let listed = to_b.list().unwrap();
    // The item, and the database's record holding its schema's version: none of the stray files
    let database: ItemId = "00000000-0000-0000-0000-000000000000".parse().unwrap();
    assert_eq!(
        listed.iter().map(|i| i.id).collect::<Vec<_>>(),
        [database, id]
    );
    // A sync keeps them: it builds on the tree it fetched
    a.put(Change::update(id).set("status", "kept")).unwrap();
    a.sync(&mut transport(&clone_a, &bare)).unwrap();
    let files = git(
        &clone_a,
        &[
            "ls-tree",
            "-r",
            "--name-only",
            &git(&bare, &["rev-parse", DATA_REF]),
        ],
    );
    assert!(files.lines().any(|f| f == "notes.txt"), "{files}");
}
