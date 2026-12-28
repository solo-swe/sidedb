//! [`GitTransport`] against a scripted git ([`super::scripted`]). Real git is in `tests/git_*.rs`.

use std::collections::BTreeSet;
use std::path::Path;

use super::scripted::{
    ANY, Answer, Call, FileSource, ImportedStream, ScriptedGit, oid, prints, tree,
};
use super::*;

const REMOTE: &str = "origin";
const DATA_REF: &str = "refs/sidedb-test/data";
const BRANCH: &str = "refs/heads/sidedb-test/data";
const C1: &str = "c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1";
const C2: &str = "c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2";
const TREE: &str = "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee";
/// A finish that dropped no replica from the record.
const NO_REPLICA: [ReplicaId; 0] = [];

/// A folder of the test's own, standing in for the clone's git folder; removed when dropped.
struct GitDir(PathBuf);

impl GitDir {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("sidedb-git-unit-{}", ItemId::generate()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for GitDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn open(git: &ScriptedGit, dir: &GitDir) -> GitTransport {
    git.expect(&["check-ref-format", DATA_REF], prints(""));
    git.expect(
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        prints(&format!("{}\n", dir.0.display())),
    );
    GitTransport::with_git(Box::new(git.clone()), REMOTE.into(), DATA_REF.into()).unwrap()
}

/// A Loro document of `edits` commits by `peer`, as sidedb stores it.
fn document(peer: u64, edits: u32) -> Vec<u8> {
    let doc = LoroDoc::new();
    doc.set_peer_id(peer).unwrap();
    for n in 0..edits {
        doc.get_map("m").insert("k", n).unwrap();
        doc.commit();
    }
    doc.export(loro::ExportMode::snapshot()).unwrap()
}

fn store_json(loro: &str) -> Vec<u8> {
    format!("{{\"format\":{STORE_FORMAT},\"fan_out\":2,\"loro\":\"{loro}\"}}\n").into_bytes()
}

/// The start of a list: the remote query, the tracking ref, and what follows from them up to the tree.
fn expect_list(git: &ScriptedGit, t: &GitTransport, remote: Option<&str>, tracking: Option<&str>) {
    expect_places(git, t, [remote, None], [tracking, None]);
}

/// [`expect_list`], of what is at the ref and on the branch.
fn expect_places(
    git: &ScriptedGit,
    t: &GitTransport,
    remote: [Option<&str>; 2],
    tracking: [Option<&str>; 2],
) {
    let places = [Place::Ref, Place::Branch].map(|place| t.places.at(place));
    // Another ref of the remote, with our ref's name as a prefix, is no answer
    let mut on_the_remote = format!("{C2}\t{DATA_REF}-old\n");
    let mut in_the_clone = String::new();
    let mut moved = Vec::new();
    let mut gone = Vec::new();
    for ((place, remote), tracking) in places.iter().zip(remote).zip(tracking) {
        if let Some(commit) = remote {
            writeln!(on_the_remote, "{commit}\t{}", place.name).unwrap();
        }
        if let Some(commit) = tracking {
            writeln!(in_the_clone, "{commit} {}", place.tracking).unwrap();
        }
        match remote {
            None if tracking.is_some() => gone.push(&place.tracking),
            Some(_) if remote != tracking => {
                moved.push(format!("+{}:{}", place.name, place.tracking));
            }
            _ => {}
        }
    }
    git.expect(
        &["ls-remote", "--", REMOTE, DATA_REF, BRANCH],
        prints(&on_the_remote),
    );
    git.expect(
        &[
            "for-each-ref",
            "--format=%(objectname) %(refname)",
            "--",
            &places[0].tracking,
            &places[1].tracking,
        ],
        prints(&in_the_clone),
    );
    for tracking in gone {
        git.expect(&["update-ref", "-d", tracking], prints(""));
    }
    if !moved.is_empty() {
        let fetch = ["fetch", "--no-tags", "--no-write-fetch-head", "--", REMOTE];
        let moved = moved.iter().map(String::as_str);
        let fetch: Vec<&str> = fetch.into_iter().chain(moved).collect();
        git.expect(&fetch, prints(""));
    }
}

fn ls_tree_args(commit: &str) -> [&str; 8] {
    [
        "ls-tree",
        "-r",
        "-z",
        commit,
        "--",
        "items",
        "store.json",
        "replicas",
    ]
}

/// A transport that listed `C1`, holding `items`, this sidedb's `store.json` and, when given, a `replicas` file.
fn listed(
    dir: &GitDir,
    items: &[(ItemId, Vec<u8>)],
    replicas: Option<&str>,
) -> (GitTransport, ScriptedGit) {
    let git = ScriptedGit::default();
    let mut t = open(&git, dir);
    expect_list(&git, &t, Some(C1), None);
    let json = git.object(&store_json(LORO_VERSION));
    let mut entries: Vec<(String, String)> = vec![("store.json".into(), json)];
    if let Some(replicas) = replicas {
        entries.push(("replicas".into(), git.object(replicas.as_bytes())));
    }
    for (id, bytes) in items {
        entries.push((path_of_item(*id), git.object(bytes)));
    }
    let entries: Vec<(&str, &str)> = entries
        .iter()
        .map(|(p, o)| (p.as_str(), o.as_str()))
        .collect();
    git.expect(&ls_tree_args(C1), tree(&entries));
    // store.json, the replicas file and the items, in one read
    git.expect(&["cat-file", "--batch"], Answer::Objects);
    t.list().unwrap();
    git.assert_done();
    (t, git)
}

fn record(replica: ReplicaId, merged_all: bool) -> ReplicaRecord {
    ReplicaRecord {
        replica,
        time: 1_000,
        merged_all,
        forget_before: 0,
    }
}

/// How a push writes its commit: one fast-import.
const FAST_IMPORT: [&str; 4] = ["fast-import", "--quiet", "--done", "--date-format=now"];

/// The commands that write a commit, ending at `commit`, and drop the ref fast-import put it on.
fn expect_commit(git: &ScriptedGit, commit: &str) {
    // The clone's git user: none here, so sidedb authors the commit
    expect_commit_by(git, commit, &[]);
}

/// [`expect_commit`], git's configuration holding these entries.
fn expect_commit_by(git: &ScriptedGit, commit: &str, config: &[(&str, &str)]) {
    git.expect(&CONFIG_LIST, config_list(config));
    git.expect(&FAST_IMPORT, Answer::Imports(commit_static(commit)));
    git.expect(&["update-ref", "-d", ANY, commit], prints(""));
}

/// The commit IDs the tests use, as fast-import's scripted answer takes them.
fn commit_static(commit: &str) -> &'static str {
    [C1, C2]
        .into_iter()
        .find(|c| *c == commit)
        .expect("a commit the tests name")
}

/// The stream the last push wrote, as git reads it.
fn imported(git: &ScriptedGit) -> ImportedStream {
    ImportedStream::read(git.last("fast-import").input.as_deref().unwrap())
}

fn expect_push(git: &ScriptedGit, commit: &str, answer: Answer) {
    expect_push_to(git, commit, DATA_REF, answer);
}

fn expect_push_to(git: &ScriptedGit, commit: &str, name: &str, answer: Answer) {
    let refspec = format!("{commit}:{name}");
    // The clone's hooks don't run on sidedb's data ref
    let push = ["push", "--porcelain", "--no-verify", "--", REMOTE, &refspec];
    git.expect(&push, answer);
}

fn input_text(call: &Call) -> String {
    String::from_utf8_lossy(call.input.as_deref().unwrap_or_default()).into_owned()
}

#[test]
fn a_data_ref_outside_refs_or_among_branches_or_tags_is_refused_without_running_git() {
    for data_ref in ["data", "heads/data", "refs/heads/data", "refs/tags/v1"] {
        let git = ScriptedGit::default();
        let refused = GitTransport::with_git(Box::new(git.clone()), REMOTE.into(), data_ref.into());
        let Err(TransportError::Git { command, stderr }) = refused else {
            panic!("{data_ref}: {refused:?}");
        };
        assert_eq!(command, "check-ref-format");
        assert!(stderr.starts_with(data_ref), "{stderr}");
        assert!(git.calls().is_empty(), "{data_ref}");
    }
}

#[test]
fn a_ref_git_refuses_a_folder_that_isnt_a_clone_and_a_missing_git_fail_the_open() {
    let open_with = |answers: Vec<Answer>| {
        let git = ScriptedGit::default();
        let mut answers = answers.into_iter();
        git.expect(&["check-ref-format", DATA_REF], answers.next().unwrap());
        if let Some(answer) = answers.next() {
            git.expect(
                &["rev-parse", "--path-format=absolute", "--git-common-dir"],
                answer,
            );
        }
        let opened = GitTransport::with_git(Box::new(git.clone()), REMOTE.into(), DATA_REF.into());
        git.assert_done();
        opened
    };
    assert!(matches!(
        open_with(vec![Answer::Fails("fatal: bad ref\n")]),
        Err(TransportError::Git { command, stderr }) if command == "check-ref-format" && stderr == "fatal: bad ref"
    ));
    assert!(matches!(
        open_with(vec![prints(""), Answer::Fails("fatal: not a git repository")]),
        Err(TransportError::Git { command, .. }) if command == "rev-parse"
    ));
    assert!(matches!(
        open_with(vec![Answer::Unstartable]),
        Err(TransportError::Io(_))
    ));
}

#[test]
fn a_store_is_kept_in_the_git_folder_under_a_hash_of_its_name() {
    let folder_of = |name: &str| {
        let git = ScriptedGit::default();
        git.expect(
            &["rev-parse", "--path-format=absolute", "--git-common-dir"],
            prints("/repo/.git\n"),
        );
        let folder = store_folder(&git, name).unwrap();
        git.assert_done();
        folder
    };
    let tasks = folder_of("tasks");
    assert_eq!(tasks.parent().unwrap(), Path::new("/repo/.git/sidedb"));
    let hash = tasks.file_name().unwrap().to_str().unwrap();
    assert!(
        hash.len() == 16 && hash.bytes().all(|b| b.is_ascii_hexdigit()),
        "{hash}"
    );
    // The same name finds the same store; another name another; and no name shows in the path
    assert_eq!(folder_of("tasks"), tasks);
    for other in ["notes", "", "Tasks", "tasks "] {
        assert_ne!(folder_of(other), tasks, "{other:?}");
    }
    assert!(!tasks.to_str().unwrap().contains("tasks"));
    // A folder outside a clone, or no git, is the transport's error
    let git = ScriptedGit::default();
    git.expect(
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        Answer::Fails("fatal: not a git repository"),
    );
    assert!(matches!(
        store_folder(&git, "tasks"),
        Err(TransportError::Git { command, .. }) if command == "rev-parse"
    ));
    let git = ScriptedGit::default();
    git.expect(
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        Answer::Unstartable,
    );
    assert!(matches!(
        store_folder(&git, "tasks"),
        Err(TransportError::Io(_))
    ));
}

/// How a sync reads git's configuration: once, whole.
const CONFIG_LIST: [&str; 3] = ["config", "--list", "-z"];

/// `git config --list -z`'s output listing these entries, in order.
fn config_bytes(entries: &[(&str, &str)]) -> Vec<u8> {
    let mut out = Vec::new();
    for (key, value) in entries {
        out.extend(format!("{key}\n{value}\0").bytes());
    }
    out
}

fn config_list(entries: &[(&str, &str)]) -> Answer {
    Answer::Prints(config_bytes(entries))
}

#[test]
fn the_configuration_reads_as_git_config_get_would() {
    let config = GitConfig::parse(
        b"user.name\nAda\0core.bare\0user.name\nAda Lovelace\0remote.origin.url\n/srv/a.git\0\
          remote.up.stream.fetch\n+refs/*\0sidedb.Tasks.remote\nbackup\0note.text\nline one\nline two\0",
    );
    // The last one set wins
    assert_eq!(config.get("user.name"), Some("Ada Lovelace"));
    // A bare key reads as empty; one never set, as none
    assert_eq!(config.get("core.bare"), Some(""));
    assert_eq!(config.get("user.email"), None);
    // A subsection as written: another case is another key
    assert_eq!(config.get("sidedb.Tasks.remote"), Some("backup"));
    assert_eq!(config.get("sidedb.tasks.remote"), None);
    // A value's own newlines are its own
    assert_eq!(config.get("note.text"), Some("line one\nline two"));
    // Remotes: those with a setting, a dotted name whole
    assert!(config.has_remote("origin"));
    assert!(config.has_remote("up.stream"));
    for not in ["up", "stream", "Origin", ""] {
        assert!(!config.has_remote(not), "{not}");
    }
    // Nothing set
    let empty = GitConfig::parse(b"");
    assert_eq!(empty.get("user.name"), None);
    assert!(!empty.has_remote("origin"));
}

#[test]
fn a_configuration_git_cant_read_fails_with_its_message() {
    for answer in [
        Answer::Fails("fatal: bad config line 1"),
        Answer::Unstartable,
    ] {
        let git = ScriptedGit::default();
        git.expect(&CONFIG_LIST, answer);
        match GitConfig::read(&git) {
            Err(TransportError::Git { command, stderr }) => {
                assert_eq!(
                    (command.as_str(), stderr.as_str()),
                    ("config", "fatal: bad config line 1")
                );
            }
            Err(TransportError::Io(_)) => {}
            other => panic!("{other:?}"),
        }
        git.assert_done();
    }
}

#[test]
fn a_database_syncs_through_a_ref_named_after_it_with_the_remote_git_config_names() {
    let dir = GitDir::new();
    // The configuration as the caller read it, once: no git command for it here
    let remote_of = |entries: &[(&str, &str)]| {
        let git = ScriptedGit::default();
        git.expect(&["check-ref-format", "refs/sidedb/db/tasks"], prints(""));
        git.expect(
            &["rev-parse", "--path-format=absolute", "--git-common-dir"],
            prints(&dir.0.display().to_string()),
        );
        let config = GitConfig::parse(&config_bytes(entries));
        let t = database_transport(Box::new(git.clone()), &config, "tasks")
            .unwrap()
            .unwrap();
        git.assert_done();
        assert_eq!(t.places.at(Place::Ref).name, "refs/sidedb/db/tasks");
        assert_eq!(
            t.places.at(Place::Branch).name,
            "refs/heads/sidedb/db/tasks"
        );
        t.remote
    };
    let origin = ("remote.origin.url", "/srv/repo.git");
    let upstream = ("remote.upstream.url", "/srv/up.git");
    // origin when the configuration names none, or names one for another database
    assert_eq!(remote_of(&[upstream, origin]), "origin");
    assert_eq!(
        remote_of(&[origin, upstream, ("sidedb.notes.remote", "upstream")]),
        "origin"
    );
    assert_eq!(
        remote_of(&[origin, upstream, ("sidedb.tasks.remote", "upstream")]),
        "upstream"
    );
    // A URL or a path isn't among the remotes, and is one all the same
    for url in [
        "git@example.com:team/repo.git",
        "/srv/git/repo.git",
        r"C:\repo",
    ] {
        assert_eq!(remote_of(&[origin, ("sidedb.tasks.remote", url)]), url);
    }
    // A clone without that remote: nothing is asked of git
    for entries in [
        &[][..],
        &[upstream][..],
        &[("remote.origin-old.url", "/o.git")][..],
    ] {
        let git = ScriptedGit::default();
        let config = GitConfig::parse(&config_bytes(entries));
        assert!(matches!(
            database_transport(Box::new(git.clone()), &config, "tasks"),
            Ok(Err(remote)) if remote == "origin"
        ));
        git.assert_done();
    }
    // A name that makes no ref fails with git's message
    let git = ScriptedGit::default();
    git.expect(
        &["check-ref-format", "refs/sidedb/db/a..b"],
        Answer::Fails("fatal: bad ref"),
    );
    let config = GitConfig::parse(&config_bytes(&[origin]));
    assert!(matches!(
        database_transport(Box::new(git), &config, "a..b"),
        Err(TransportError::Git { command, .. }) if command == "check-ref-format"
    ));
}

/// How a remote is asked for every database it shares.
const EVERY_SHARED: [&str; 6] = [
    "ls-remote",
    "--refs",
    "--",
    "origin",
    "refs/sidedb/db/*",
    "refs/heads/sidedb/db/*",
];

#[test]
fn the_databases_origin_shares_are_its_refs_and_branches_named_after_them() {
    // No origin: none, and no network
    let git = ScriptedGit::default();
    git.expect(
        &CONFIG_LIST,
        config_list(&[("remote.upstream.url", "/u.git")]),
    );
    assert_eq!(shared_databases(&git).unwrap(), Vec::<String>::new());
    git.assert_done();
    let with_origin = || {
        let git = ScriptedGit::default();
        git.expect(
            &CONFIG_LIST,
            config_list(&[("remote.origin.url", "/o.git")]),
        );
        git
    };
    let git = with_origin();
    git.expect(
        &EVERY_SHARED,
        prints(&format!(
            "{C1}\trefs/sidedb/db/tasks\n{C2}\trefs/heads/sidedb/db/notes\n{C2}\trefs/sidedb/other\nnot a line\n"
        )),
    );
    assert_eq!(shared_databases(&git).unwrap(), ["notes", "tasks"]);
    git.assert_done();
    let git = with_origin();
    git.expect(
        &EVERY_SHARED,
        Answer::Fails("fatal: could not read from remote repository"),
    );
    assert!(matches!(
        shared_databases(&git),
        Err(TransportError::Git { command, .. }) if command == "ls-remote"
    ));
    // A configuration git can't read
    let git = ScriptedGit::default();
    git.expect(&CONFIG_LIST, Answer::Fails("fatal: bad config"));
    assert!(matches!(
        shared_databases(&git),
        Err(TransportError::Git { command, .. }) if command == "config"
    ));
}

#[test]
fn the_clones_user_is_its_git_name_and_email() {
    type Case<'a> = (&'a [(&'a str, &'a str)], Option<Author>);
    let author = |entries: &[(&str, &str)]| clone_user(&GitConfig::parse(&config_bytes(entries)));
    let cases: [Case; 6] = [
        // A name and an email
        (
            &[
                ("user.name", "Ada Lovelace"),
                ("user.email", "ada@example.com"),
            ],
            Some(Author::new("Ada Lovelace").email("ada@example.com")),
        ),
        // No email: the name alone
        (&[("user.name", "Ada")], Some(Author::new("Ada"))),
        (
            &[("user.name", "Ada"), ("user.email", "")],
            Some(Author::new("Ada")),
        ),
        // How much of it a write records is the database's setting, never git's
        (
            &[
                ("user.name", "Ada"),
                ("user.email", "ada@example.com"),
                ("sidedb.tasks.author", "name-only"),
            ],
            Some(Author::new("Ada").email("ada@example.com")),
        ),
        // No user, or an empty one: no author
        (&[("user.email", "ada@example.com")], None),
        (
            &[("user.name", ""), ("user.email", "ada@example.com")],
            None,
        ),
    ];
    for (entries, want) in cases {
        assert_eq!(author(entries), want, "{entries:?}");
    }
}

#[test]
fn each_remote_has_its_own_tracking_ref_outside_the_data_ref() {
    let dir = GitDir::new();
    let origin = open(&ScriptedGit::default(), &dir);
    let git = ScriptedGit::default();
    git.expect(&["check-ref-format", DATA_REF], prints(""));
    git.expect(
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        prints(&dir.0.display().to_string()),
    );
    let backup = GitTransport::with_git(Box::new(git), "backup".into(), DATA_REF.into()).unwrap();
    for t in [&origin, &backup] {
        assert!(
            t.places.at(Place::Ref).tracking.starts_with("refs/sidedb/"),
            "{}",
            t.places.at(Place::Ref).tracking
        );
        assert!(
            t.places
                .at(Place::Ref)
                .tracking
                .ends_with("/sidedb-test/data"),
            "{}",
            t.places.at(Place::Ref).tracking
        );
    }
    for place in [Place::Ref, Place::Branch] {
        assert_ne!(
            origin.places.at(place).tracking,
            backup.places.at(place).tracking
        );
    }
    assert_ne!(origin.cache_path(), backup.cache_path());
}

#[test]
fn an_empty_remote_lists_nothing_with_one_query_and_no_fetch() {
    let dir = GitDir::new();
    let git = ScriptedGit::default();
    let mut t = open(&git, &dir);
    expect_list(&git, &t, None, None);
    assert!(t.list().unwrap().is_empty());
    git.assert_done();
    assert!(matches!(
        t.fetch(ItemId::generate()),
        Err(TransportError::Git { command, .. }) if command == "fetch"
    ));
}

#[test]
fn a_remote_ref_deleted_since_drops_the_tracking_ref_and_lists_nothing() {
    let dir = GitDir::new();
    let git = ScriptedGit::default();
    let mut t = open(&git, &dir);
    expect_list(&git, &t, None, Some(C1));
    assert!(t.list().unwrap().is_empty());
    git.assert_done();
}

#[test]
fn a_moved_ref_is_fetched_and_its_items_listed_with_the_versions_their_headers_name() {
    let dir = GitDir::new();
    let (a, b) = (ItemId::generate(), ItemId::generate());
    let (doc_a, doc_b) = (document(1, 2), document(2, 3));
    let (mut t, git) = listed(&dir, &[(a, doc_a.clone()), (b, doc_b.clone())], None);
    assert_eq!(git.last("fetch").args.len(), 6);
    let listed: Vec<_> = t
        .listed
        .iter()
        .map(|(id, (_, v))| (*id, v.clone()))
        .collect();
    let mut expected = vec![(a, version_of_blob(&doc_a)), (b, version_of_blob(&doc_b))];
    expected.sort_by_key(|(id, _)| *id);
    assert_eq!(listed, expected);
    // Blobs read while listing are fetched without git, once
    assert_eq!(t.fetch(a).unwrap(), doc_a);
    assert_eq!(t.fetch(b).unwrap(), doc_b);
    let oid_a = oid(&doc_a);
    git.expect(&["cat-file", "blob", &oid_a], Answer::Objects);
    assert_eq!(t.fetch(a).unwrap(), doc_a);
    git.assert_done();
}

#[test]
fn a_ref_where_it_was_is_listed_again_without_a_fetch_or_reading_a_known_blob() {
    let dir = GitDir::new();
    let a = ItemId::generate();
    let doc = document(1, 1);
    let (mut t, git) = listed(&dir, &[(a, doc.clone())], None);
    expect_list(&git, &t, Some(C1), Some(C1));
    let json = oid(&store_json(LORO_VERSION));
    let path = path_of_item(a);
    git.expect(
        &ls_tree_args(C1),
        tree(&[("store.json", &json), (&path, &oid(&doc))]),
    );
    assert_eq!(t.list().unwrap().len(), 1);
    git.assert_done();
}

#[test]
fn the_blob_versions_are_kept_for_the_next_transport_on_the_clone() {
    let dir = GitDir::new();
    let a = ItemId::generate();
    let doc = document(1, 4);
    drop(listed(&dir, &[(a, doc.clone())], None));
    // A new transport, as in the application's next run: the item's blob isn't read again
    let git = ScriptedGit::default();
    git.object(&doc);
    let mut t = open(&git, &dir);
    expect_list(&git, &t, Some(C1), Some(C1));
    let json = git.object(&store_json(LORO_VERSION));
    let path = path_of_item(a);
    git.expect(
        &ls_tree_args(C1),
        tree(&[("store.json", &json), (&path, &oid(&doc))]),
    );
    git.expect(&["cat-file", "--batch"], Answer::Objects);
    let items = t.list().unwrap();
    git.assert_done();
    assert_eq!(items[0].version, version_of_blob(&doc));
    assert_eq!(input_text(&git.last("cat-file")), format!("{json}\n"));
}

#[test]
fn a_damaged_version_cache_is_read_past_and_its_blobs_read_again() {
    let dir = GitDir::new();
    let a = ItemId::generate();
    let doc = document(1, 1);
    let (t, _) = listed(&dir, &[(a, doc.clone())], None);
    let cache = t.cache_path();
    drop(t);
    std::fs::write(&cache, format!("{} zz\nno-space\n", oid(&doc))).unwrap();
    let git = ScriptedGit::default();
    let mut t = open(&git, &dir);
    assert!(t.versions.is_empty());
    expect_list(&git, &t, Some(C1), Some(C1));
    let json = git.object(&store_json(LORO_VERSION));
    let path = path_of_item(a);
    let blob = git.object(&doc);
    git.expect(
        &ls_tree_args(C1),
        tree(&[("store.json", &json), (&path, &blob)]),
    );
    // store.json and the blob read again, in one read
    git.expect(&["cat-file", "--batch"], Answer::Objects);
    t.list().unwrap();
    git.assert_done();
    assert_eq!(
        git.last("cat-file").input.unwrap(),
        format!("{json}\n{blob}\n").into_bytes()
    );
}

#[test]
fn a_remote_store_of_a_later_format_fails_the_list() {
    let dir = GitDir::new();
    let git = ScriptedGit::default();
    let mut t = open(&git, &dir);
    expect_list(&git, &t, Some(C1), None);
    let json = git.object(br#"{"format":2,"fan_out":2}"#);
    git.expect(&ls_tree_args(C1), tree(&[("store.json", &json)]));
    git.expect(&["cat-file", "--batch"], Answer::Objects);
    assert!(matches!(
        t.list(),
        Err(TransportError::UnsupportedStore { found: 2, .. })
    ));
}

#[test]
fn a_remote_a_later_loro_wrote_is_listed_and_never_written() {
    let dir = GitDir::new();
    let git = ScriptedGit::default();
    let mut t = open(&git, &dir);
    expect_list(&git, &t, Some(C1), None);
    let json = git.object(&store_json("99.0.0"));
    git.expect(&ls_tree_args(C1), tree(&[("store.json", &json)]));
    git.expect(&["cat-file", "--batch"], Answer::Objects);
    t.list().unwrap();
    git.assert_done();
    let replica = ReplicaId::generate();
    // Not even the replica's own record is written
    assert_eq!(t.finish(&record(replica, true)).unwrap(), NO_REPLICA);
    t.store(
        ItemId::generate(),
        &document(1, 1),
        &Version(loro::VersionVector::new()),
        None,
    )
    .unwrap();
    assert!(matches!(
        t.finish(&record(replica, true)),
        Err(TransportError::NewerDocumentFormat { found, .. }) if found == "99.0.0"
    ));
    assert_eq!(t.pending.len(), 0);
    git.assert_done();
}

#[test]
fn a_store_json_that_went_away_is_forgotten() {
    let dir = GitDir::new();
    let git = ScriptedGit::default();
    let mut t = open(&git, &dir);
    expect_list(&git, &t, Some(C1), None);
    let json = git.object(&store_json("99.0.0"));
    git.expect(&ls_tree_args(C1), tree(&[("store.json", &json)]));
    git.expect(&["cat-file", "--batch"], Answer::Objects);
    t.list().unwrap();
    expect_list(&git, &t, Some(C2), Some(C1));
    git.expect(&ls_tree_args(C2), tree(&[]));
    t.list().unwrap();
    git.assert_done();
    assert_eq!(t.newer_loro, None);
    assert_eq!(t.checked_store_json, None);
}

#[test]
fn a_replicas_file_is_read_once_per_change_and_forgotten_when_it_goes() {
    let dir = GitDir::new();
    let replica = ReplicaId::generate();
    let line = format!("{replica} {C1} 500\n");
    let (mut t, git) = listed(&dir, &[], Some(&line));
    assert_eq!(t.replicas[&replica].time, 500);
    // The same file again: not read
    let json = oid(&store_json(LORO_VERSION));
    let replicas = oid(line.as_bytes());
    expect_list(&git, &t, Some(C1), Some(C1));
    git.expect(
        &ls_tree_args(C1),
        tree(&[("store.json", &json), ("replicas", &replicas)]),
    );
    t.list().unwrap();
    // Gone from the tree: no replica is recorded any more
    expect_list(&git, &t, Some(C2), Some(C1));
    git.expect(&ls_tree_args(C2), tree(&[("store.json", &json)]));
    t.list().unwrap();
    git.assert_done();
    assert!(t.replicas.is_empty());
    assert_eq!(t.replicas_blob, None);
}

#[test]
fn a_failing_remote_query_fails_the_list_with_what_git_said() {
    let dir = GitDir::new();
    let git = ScriptedGit::default();
    let mut t = open(&git, &dir);
    git.expect(
        &["ls-remote", "--", REMOTE, DATA_REF, BRANCH],
        Answer::Fails("fatal: could not read from remote repository\n"),
    );
    let Err(TransportError::Git { command, stderr }) = t.list() else {
        panic!("the list succeeded");
    };
    assert_eq!(command, "ls-remote");
    assert_eq!(stderr, "fatal: could not read from remote repository");
}

#[test]
fn a_store_is_taken_only_against_the_version_listed() {
    let dir = GitDir::new();
    let a = ItemId::generate();
    let doc = document(1, 1);
    let (mut t, _) = listed(&dir, &[(a, doc.clone())], None);
    let listed = version_of_blob(&doc);
    let other = version_of_blob(&document(2, 1));
    let cases = [
        (a, None, false),
        (a, Some(&other), false),
        (a, Some(&listed), true),
        (ItemId::generate(), Some(&listed), false),
        (ItemId::generate(), None, true),
    ];
    for (id, expected, taken) in cases {
        let stored = t.store(id, b"doc", &listed, expected);
        assert_eq!(stored.is_ok(), taken, "{expected:?}");
        if !taken {
            assert!(matches!(stored, Err(TransportError::Conflict)));
        }
    }
    assert_eq!(t.pending.len(), 2);
}

#[test]
fn a_finish_with_nothing_stored_by_a_recorded_replica_runs_no_git() {
    let dir = GitDir::new();
    let replica = ReplicaId::generate();
    let line = format!("{replica} {C1} 500\n");
    let (mut t, git) = listed(&dir, &[], Some(&line));
    assert_eq!(t.finish(&record(replica, true)).unwrap(), NO_REPLICA);
    git.assert_done();
}

#[test]
fn a_sync_beats_while_git_reaches_the_remote_or_reads_or_writes_blobs() {
    let dir = GitDir::new();
    let git = ScriptedGit::default();
    let mut t = open(&git, &dir);
    let beats = std::cell::Cell::new(0);
    let beat = || beats.set(beats.get() + 1);
    expect_list(&git, &t, Some(C1), None);
    let json = git.object(&store_json(LORO_VERSION));
    git.expect(&ls_tree_args(C1), tree(&[("store.json", &json)]));
    git.expect(&["cat-file", "--batch"], Answer::Objects);
    t.list_beating(&beat).unwrap();
    assert_eq!(beats.replace(0), 3, "ls-remote, fetch, cat-file");

    let doc = document(1, 2);
    t.store(ItemId::generate(), &doc, &version_of_blob(&doc), None)
        .unwrap();
    expect_commit(&git, C2);
    expect_push(&git, C2, prints(""));
    git.expect(
        &[
            "update-ref",
            &t.places.at(Place::Ref).tracking.clone(),
            C2,
            C1,
        ],
        prints(""),
    );
    // Lent, as a store lends its transport
    let mut lent: &mut dyn Transport = &mut t;
    Transport::finish_beating(&mut lent, &record(ReplicaId::generate(), true), &beat).unwrap();
    assert_eq!(beats.get(), 2, "fast-import, push");
    git.assert_done();
}

#[test]
fn a_finish_commits_the_stores_on_the_listed_commit_and_pushes_without_force() {
    let dir = GitDir::new();
    let replica = ReplicaId::generate();
    let line = format!("{replica} {C1} 500\n");
    let (t, git) = listed(&dir, &[], Some(&line));
    let mut t = t.with_message("atm sync");
    // The remote's commit, as listed, then as pushed
    assert_eq!(t.last_revision().as_deref(), Some(C1));
    let id = ItemId::generate();
    let doc = document(1, 2);
    t.store(id, &doc, &version_of_blob(&doc), None).unwrap();
    expect_commit(&git, C2);
    expect_push(&git, C2, prints(""));
    git.expect(
        &[
            "update-ref",
            &t.places.at(Place::Ref).tracking.clone(),
            C2,
            C1,
        ],
        prints(""),
    );
    assert_eq!(t.finish(&record(replica, true)).unwrap(), NO_REPLICA);
    git.assert_done();
    assert_eq!(t.last_revision().as_deref(), Some(C2));

    // One stream: the document as a blob, then the commit on the listed one, on a ref of its own, dropped once it's
    // written; committed by sidedb and, with no git user, authored by sidedb too; dated by git
    let stream = imported(&git);
    assert_eq!(stream.blobs, [(1, doc.clone())]);
    let push_ref = &git
        .calls()
        .into_iter()
        .find(|call| call.args[..2] == ["update-ref", "-d"])
        .unwrap()
        .args[2];
    assert!(push_ref.starts_with("refs/sidedb/push/"), "{push_ref}");
    assert_eq!(
        stream.commit,
        [
            format!("commit {push_ref}"),
            "mark :2".to_owned(),
            "author sidedb <sidedb@sidedb.invalid> now".to_owned(),
            "committer sidedb <sidedb@sidedb.invalid> now".to_owned(),
            format!("from {C1}"),
        ]
    );
    assert_eq!(stream.message, b"atm sync\n");
    // The tree: this sidedb's store.json, the record of replicas with this sync, and the item, on the listed tree
    assert_eq!(
        stream.files,
        [
            (
                "store.json".to_owned(),
                "100644".to_owned(),
                FileSource::Inline(store_json(LORO_VERSION))
            ),
            (
                "replicas".to_owned(),
                "100644".to_owned(),
                FileSource::Inline(format!("{replica} {C1} 1000\n").into_bytes())
            ),
            (path_of_item(id), "100644".to_owned(), FileSource::Mark(1)),
        ]
    );
    // Each object's ID asked for, the commit's last; and the stream ends so a cut one fails
    assert_eq!(stream.get_marks, [1, 2]);
    assert!(stream.done);
    // No temporary file or folder: the stream is fed from memory
    let left: Vec<_> = std::fs::read_dir(&dir.0)
        .unwrap()
        .flat_map(|entry| {
            let path = entry.unwrap().path();
            if path.is_dir() {
                std::fs::read_dir(path)
                    .unwrap()
                    .map(|e| e.unwrap().path())
                    .collect()
            } else {
                vec![path]
            }
        })
        .filter(|path| {
            !path
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("versions-")
        })
        .collect();
    assert!(left.is_empty(), "{left:?}");
    // Its own blob's version is known without reading it back
    assert_eq!(t.versions[&oid(&doc)], version_of_blob(&doc));
    assert_eq!(t.pending.len(), 0);
}

#[test]
fn a_first_push_to_an_empty_remote_starts_from_an_empty_tree() {
    let dir = GitDir::new();
    let git = ScriptedGit::default();
    let mut t = open(&git, &dir);
    expect_list(&git, &t, None, None);
    t.list().unwrap();
    let doc = document(1, 1);
    t.store(ItemId::generate(), &doc, &version_of_blob(&doc), None)
        .unwrap();
    expect_commit(&git, C1);
    expect_push(&git, C1, prints(""));
    git.expect(
        &[
            "update-ref",
            &t.places.at(Place::Ref).tracking.clone(),
            C1,
            ZERO_OID,
        ],
        prints(""),
    );
    let replica = ReplicaId::generate();
    t.finish(&record(replica, true)).unwrap();
    git.assert_done();
    let stream = imported(&git);
    // No parent: a root commit, from an empty tree
    assert!(
        !stream.commit.iter().any(|line| line.starts_with("from ")),
        "{:?}",
        stream.commit
    );
    // On an empty remote the replica holds no commit yet
    assert_eq!(
        stream.file("replicas").1,
        format!("{replica} {ZERO_OID} 1000\n").into_bytes()
    );
    // sidedb's own identity here too, the clone having no git user
    assert_eq!(
        stream.commit[2..4],
        [
            "author sidedb <sidedb@sidedb.invalid> now",
            "committer sidedb <sidedb@sidedb.invalid> now"
        ]
    );
}

#[test]
fn a_replicas_first_sync_records_it_with_a_commit_of_its_own_and_lets_a_failed_one_go() {
    for (push, recorded) in [
        (prints(""), true),
        (Answer::Fails("[remote rejected] (hook declined)"), false),
    ] {
        let dir = GitDir::new();
        let (mut t, git) = listed(&dir, &[], None);
        expect_commit(&git, C2);
        expect_push(&git, C2, push);
        if recorded {
            git.expect(
                &[
                    "update-ref",
                    &t.places.at(Place::Ref).tracking.clone(),
                    C2,
                    C1,
                ],
                prints(""),
            );
        }
        let finished = t.finish(&record(ReplicaId::generate(), true));
        assert_eq!(finished.unwrap(), NO_REPLICA);
        git.assert_done();
        // A commit of the record alone: no blob, the commit the one mark
        let stream = imported(&git);
        assert_eq!(stream.blobs.len(), 0);
        assert_eq!(stream.get_marks, [1]);
        assert_eq!(
            stream
                .files
                .iter()
                .map(|(p, _, _)| p.as_str())
                .collect::<Vec<_>>(),
            ["store.json", "replicas"]
        );
    }
}

#[test]
fn a_replica_that_merged_only_part_isnt_recorded_for_the_first_time() {
    let dir = GitDir::new();
    let (mut t, git) = listed(&dir, &[], None);
    let finished = t.finish(&record(ReplicaId::generate(), false));
    assert_eq!(finished.unwrap(), NO_REPLICA);
    git.assert_done();
}

#[test]
fn a_push_that_lost_a_race_is_a_conflict_and_any_other_refusal_an_error() {
    let cases = [
        (Answer::Fails("! C2:refs/x [rejected] (fetch first)"), true),
        (
            Answer::Fails("remote: error: cannot lock ref 'refs/x'"),
            true,
        ),
        (
            Answer::Fails("[remote rejected] (pre-receive hook declined)"),
            false,
        ),
        (Answer::Unstartable, false),
    ];
    for (answer, conflict) in cases {
        let dir = GitDir::new();
        let (t, git) = listed(&dir, &[], None);
        // Never a branch: a refusal is the ref's alone
        let mut t = t.choosing(Some(Place::Ref));
        let doc = document(1, 1);
        t.store(ItemId::generate(), &doc, &version_of_blob(&doc), None)
            .unwrap();
        expect_commit(&git, C2);
        expect_push(&git, C2, answer);
        let finished = t.finish(&record(ReplicaId::generate(), true));
        git.assert_done();
        match finished {
            Err(TransportError::Conflict) => assert!(conflict),
            Err(TransportError::Git { command, stderr }) => {
                assert!(!conflict);
                assert_eq!(command, "push");
                assert!(stderr.contains("hook declined"), "{stderr}");
            }
            Err(TransportError::Io(_)) => assert!(!conflict),
            other => panic!("{other:?}"),
        }
        // What it staged is let go: the sync pulls again and stores anew
        assert_eq!(t.pending.len(), 0);
    }
}

// The branch (ADR-018)

const REFUSED: Answer = Answer::Fails("! C2:refs/x [remote rejected] (only branches and tags)");

fn store_new(t: &mut GitTransport) -> ItemId {
    let id = ItemId::generate();
    let doc = document(1, 1);
    t.store(id, &doc, &version_of_blob(&doc), None).unwrap();
    id
}

/// The commit's parents, as the last push wrote them, and its message.
fn parents_and_message(git: &ScriptedGit) -> (Vec<String>, String) {
    let stream = imported(git);
    let parents = stream
        .commit
        .into_iter()
        .filter(|line| line.starts_with("from ") || line.starts_with("merge "));
    let message = String::from_utf8(stream.message).unwrap();
    (parents.collect(), message)
}

#[test]
fn a_remote_that_refuses_the_ref_gets_the_same_push_on_a_branch() {
    for listed_at_the_ref in [None, Some(C1)] {
        let dir = GitDir::new();
        let git = ScriptedGit::default();
        let mut t = open(&git, &dir);
        expect_list(&git, &t, listed_at_the_ref, listed_at_the_ref);
        if listed_at_the_ref.is_some() {
            let json = git.object(&store_json(LORO_VERSION));
            git.expect(&ls_tree_args(C1), tree(&[("store.json", &json)]));
            git.expect(&["cat-file", "--batch"], Answer::Objects);
        }
        t.list().unwrap();
        store_new(&mut t);
        expect_commit(&git, C2);
        expect_push(&git, C2, REFUSED);
        expect_commit(&git, C2);
        expect_push_to(&git, C2, BRANCH, prints(""));
        let tracking = t.places.at(Place::Branch).tracking.clone();
        git.expect(&["update-ref", &tracking, C2, ZERO_OID], prints(""));
        t.finish(&record(ReplicaId::generate(), true)).unwrap();
        git.assert_done();
        // The database's history goes on, and CI is told to leave it alone
        let from = listed_at_the_ref.map(|commit| format!("from {commit}"));
        let (parents, message) = parents_and_message(&git);
        assert_eq!(parents, Vec::from_iter(from));
        assert_eq!(message, "sidedb sync\n\n[skip ci]\n");
        assert_eq!(t.last_revision().as_deref(), Some(C2));
    }
}

#[test]
fn a_branch_refused_too_fails_with_what_the_remote_said_of_the_ref_and_one_just_made_is_a_conflict()
{
    let taken = "! C2:refs/x [remote rejected] (failed to update ref)\nremote: error: cannot lock ref \
                 'refs/heads/sidedb/db/x': 'refs/heads/sidedb' exists; cannot create 'refs/heads/sidedb/db/x'";
    for (answer, conflict) in [
        (Answer::Fails("[remote rejected] (protected)"), false),
        (Answer::Fails(taken), false),
        (Answer::Fails("[remote rejected] (refname conflict)"), false),
        (Answer::Unstartable, false),
        (Answer::Fails("! C2:refs/x [rejected] (fetch first)"), true),
    ] {
        let dir = GitDir::new();
        let (mut t, git) = listed(&dir, &[], None);
        store_new(&mut t);
        expect_commit(&git, C2);
        expect_push(&git, C2, REFUSED);
        expect_commit(&git, C2);
        expect_push_to(&git, C2, BRANCH, answer);
        let finished = t.finish(&record(ReplicaId::generate(), true));
        git.assert_done();
        match finished {
            Err(TransportError::Conflict) => assert!(conflict),
            Err(TransportError::Git { stderr, .. }) => {
                assert!(!conflict);
                assert!(stderr.contains("only branches and tags"), "{stderr}");
            }
            other => panic!("{other:?}"),
        }
    }
}

#[test]
fn a_branch_isnt_made_for_a_login_that_fails_or_a_replicas_record_alone() {
    let denied = "fatal: unable to access 'https://h/x/': The requested URL returned error: 403";
    let dir = GitDir::new();
    let (mut t, git) = listed(&dir, &[], None);
    store_new(&mut t);
    expect_commit(&git, C2);
    expect_push(&git, C2, Answer::Fails(denied));
    let failed = t.finish(&record(ReplicaId::generate(), true)).unwrap_err();
    assert_eq!(failed.failure_kind(), SyncFailureKind::Refused);
    git.assert_done();

    let dir = GitDir::new();
    let (mut t, git) = listed(&dir, &[], None);
    expect_commit(&git, C2);
    expect_push(&git, C2, REFUSED);
    t.finish(&record(ReplicaId::generate(), true)).unwrap();
    git.assert_done();
}

#[test]
fn a_branch_chosen_is_made_at_the_first_push_and_keeps_the_refs_history() {
    let dir = GitDir::new();
    let (t, git) = listed(&dir, &[], None);
    let mut t = t.choosing(Some(Place::Branch));
    store_new(&mut t);
    expect_commit(&git, C2);
    expect_push_to(&git, C2, BRANCH, prints(""));
    let tracking = t.places.at(Place::Branch).tracking.clone();
    git.expect(&["update-ref", &tracking, C2, ZERO_OID], prints(""));
    t.finish(&record(ReplicaId::generate(), true)).unwrap();
    git.assert_done();
    assert_eq!(parents_and_message(&git).0, [format!("from {C1}")]);
}

/// What the ref holds that the branch doesn't.
#[derive(Clone, Copy)]
struct RefContent<'a> {
    items: &'a [(ItemId, Vec<u8>)],
    replicas: &'a str,
}

/// A transport that listed `C1` on the branch; at the ref, `C2`, with this content when the branch doesn't hold it.
fn listed_on_the_branch(
    dir: &GitDir,
    items: &[(ItemId, Vec<u8>)],
    strays: Option<RefContent>,
) -> (GitTransport, ScriptedGit) {
    let git = ScriptedGit::default();
    let mut t = open(&git, dir);
    expect_places(&git, &t, [Some(C2), Some(C1)], [Some(C2), None]);
    let expect_tree = |commit: &str, items: &[(ItemId, Vec<u8>)], replicas: &str| {
        let json = git.object(&store_json(LORO_VERSION));
        let mut entries = vec![("store.json".to_owned(), json)];
        entries.push(("replicas".to_owned(), git.object(replicas.as_bytes())));
        for (id, bytes) in items {
            entries.push((path_of_item(*id), git.object(bytes)));
        }
        let entries: Vec<(&str, &str)> = entries
            .iter()
            .map(|(path, oid)| (path.as_str(), oid.as_str()))
            .collect();
        git.expect(&ls_tree_args(commit), tree(&entries));
        git.expect(&["cat-file", "--batch"], Answer::Objects);
    };
    expect_tree(C1, items, "");
    let held = match strays {
        Some(_) => Answer::Fails(""),
        None => prints(""),
    };
    git.expect(&["merge-base", "--is-ancestor", C2, C1], held);
    if let Some(RefContent { items, replicas }) = strays {
        expect_tree(C2, items, replicas);
    }
    t.list().unwrap();
    git.assert_done();
    (t, git)
}

#[test]
fn a_database_on_a_branch_is_read_and_pushed_there_and_the_ref_it_holds_isnt_read() {
    let dir = GitDir::new();
    let (mut t, git) = listed_on_the_branch(&dir, &[], None);
    assert_eq!(t.strays().len(), 0);
    assert_eq!(t.last_revision().as_deref(), Some(C1));
    store_new(&mut t);
    expect_commit(&git, C2);
    expect_push_to(&git, C2, BRANCH, prints(""));
    let tracking = t.places.at(Place::Branch).tracking.clone();
    git.expect(&["update-ref", &tracking, C2, C1], prints(""));
    t.finish(&record(ReplicaId::generate(), true)).unwrap();
    git.assert_done();
    assert_eq!(parents_and_message(&git).0, [format!("from {C1}")]);
}

#[test]
fn what_the_ref_holds_alone_is_listed_apart_and_held_once_all_of_it_is_merged() {
    let (both, stray) = (ItemId::generate(), ItemId::generate());
    let (here, there) = (document(1, 1), document(2, 2));
    let (old, ours) = (ReplicaId::generate(), ReplicaId::generate());
    let recorded = format!("{old} {C2} 500\n");
    for merged_all in [true, false] {
        let dir = GitDir::new();
        let strays = [(both, there.clone()), (stray, there.clone())];
        let (mut t, git) = listed_on_the_branch(
            &dir,
            &[(both, here.clone())],
            Some(RefContent {
                items: &strays,
                replicas: &recorded,
            }),
        );
        let listed: Vec<ItemId> = t.listed.keys().copied().collect();
        assert_eq!(listed, [both]);
        let mut lent: &mut dyn Transport = &mut t;
        let found = Transport::strays(&lent);
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].version, version_of_blob(&there));
        assert_eq!(Transport::fetch_stray(&mut lent, stray).unwrap(), there);
        assert_eq!(t.fetch(both).unwrap(), here);
        assert!(matches!(
            t.fetch_stray(ItemId::generate()),
            Err(TransportError::Git { command, .. }) if command == "fetch"
        ));

        // With nothing to store, it's recorded all the same: no replica reads the ref again until it moves
        if merged_all {
            expect_commit(&git, C2);
            expect_push_to(&git, C2, BRANCH, prints(""));
            let tracking = t.places.at(Place::Branch).tracking.clone();
            git.expect(&["update-ref", &tracking, C2, C1], prints(""));
        }
        t.finish(&record(ours, merged_all)).unwrap();
        git.assert_done();
        if merged_all {
            let parents = [format!("from {C1}"), format!("merge {C2}")];
            assert_eq!(parents_and_message(&git).0, parents);
            // The replica recorded at the ref alone holds trims back still
            let replicas = parse_replicas(&imported(&git).file("replicas").1);
            assert_eq!(replicas[&old].commit, C2);
            assert_eq!(replicas[&ours].commit, C1);
        }
    }
}

#[test]
fn a_replica_both_places_record_is_as_it_was_recorded_last() {
    let replica = ReplicaId::generate();
    let dir = GitDir::new();
    let recorded = format!("{replica} {C2} 500\n");
    let strays = RefContent {
        items: &[],
        replicas: &recorded,
    };
    let (mut t, _) = listed_on_the_branch(&dir, &[], Some(strays));
    for (time, commit) in [(400, C2), (500, TREE), (600, TREE)] {
        let line = ReplicaLine {
            commit: TREE.to_owned(),
            time,
        };
        t.replicas.insert(replica, line);
        assert_eq!(t.recorded_replicas()[&replica].commit, commit, "{time}");
    }
}

#[test]
fn a_ref_a_later_loro_wrote_keeps_the_branch_from_being_written() {
    let dir = GitDir::new();
    let strays = RefContent {
        items: &[],
        replicas: "",
    };
    let (mut t, git) = listed_on_the_branch(&dir, &[], Some(strays));
    t.stray_tree.as_mut().unwrap().newer_loro = Some("99.0.0".to_owned());
    store_new(&mut t);
    assert!(matches!(
        t.finish(&record(ReplicaId::generate(), true)),
        Err(TransportError::NewerDocumentFormat { found, .. }) if found == "99.0.0"
    ));
    git.assert_done();
}

#[test]
fn a_branch_of_the_databases_name_that_holds_none_is_never_written_over() {
    let dir = GitDir::new();
    let git = ScriptedGit::default();
    let mut t = open(&git, &dir);
    expect_places(&git, &t, [None, Some(C1)], [None, None]);
    git.expect(&ls_tree_args(C1), tree(&[]));
    assert!(matches!(
        t.list(),
        Err(TransportError::Revision { rev, reason: RevisionRefusal::NoStore }) if rev == BRANCH
    ));
    git.assert_done();
}

#[test]
fn a_branch_deleted_since_drops_its_tracking_ref_and_the_ref_is_the_place_again() {
    let dir = GitDir::new();
    let git = ScriptedGit::default();
    let mut t = open(&git, &dir);
    expect_places(&git, &t, [Some(C1), None], [Some(C1), Some(C2)]);
    let json = git.object(&store_json(LORO_VERSION));
    git.expect(&ls_tree_args(C1), tree(&[("store.json", &json)]));
    git.expect(&["cat-file", "--batch"], Answer::Objects);
    t.list().unwrap();
    git.assert_done();
    assert_eq!(t.listed_place, Place::Ref);
}

#[test]
fn a_commit_is_authored_by_the_clones_git_user() {
    type Case<'a> = (&'a [(&'a str, &'a str)], (&'a str, &'a str));
    let cases: [Case; 2] = [
        // The name and the email
        (
            &[("user.name", "Ada"), ("user.email", "ada@example.com")],
            ("Ada", "ada@example.com"),
        ),
        // A name with no email
        (&[("user.name", "Ada")], ("Ada", "")),
    ];
    for (config, (name, email)) in cases {
        let dir = GitDir::new();
        let (mut t, git) = listed(&dir, &[], None);
        let doc = document(1, 1);
        t.store(ItemId::generate(), &doc, &version_of_blob(&doc), None)
            .unwrap();
        expect_commit_by(&git, C2, config);
        expect_push(&git, C2, prints(""));
        git.expect(
            &[
                "update-ref",
                &t.places.at(Place::Ref).tracking.clone(),
                C2,
                C1,
            ],
            prints(""),
        );
        t.finish(&record(ReplicaId::generate(), true)).unwrap();
        git.assert_done();
        // Committed by sidedb all the same
        assert_eq!(
            imported(&git).commit[2..4],
            [
                format!("author {name} <{email}> now"),
                "committer sidedb <sidedb@sidedb.invalid> now".to_owned()
            ],
            "{config:?}"
        );
    }
}

#[test]
fn a_commit_is_authored_by_the_author_its_database_gave_without_reading_the_configuration() {
    let dir = GitDir::new();
    let (t, git) = listed(&dir, &[], None);
    let mut t = t.authored_by(Author::new("Bob").email("bob@example.com"));
    let doc = document(1, 1);
    t.store(ItemId::generate(), &doc, &version_of_blob(&doc), None)
        .unwrap();
    git.expect(&FAST_IMPORT, Answer::Imports(commit_static(C2)));
    git.expect(&["update-ref", "-d", ANY, C2], prints(""));
    expect_push(&git, C2, prints(""));
    git.expect(
        &[
            "update-ref",
            &t.places.at(Place::Ref).tracking.clone(),
            C2,
            C1,
        ],
        prints(""),
    );
    t.finish(&record(ReplicaId::generate(), true)).unwrap();
    git.assert_done();
    assert_eq!(imported(&git).commit[2], "author Bob <bob@example.com> now");
}

#[test]
fn an_identity_leaves_out_what_would_break_its_line() {
    let cases = [
        ("Ada", "ada@example.com", "Ada <ada@example.com>"),
        ("Ada", "", "Ada <>"),
        // The angle brackets and line breaks git leaves out of an identity
        (
            "Ada <boss>\nLovelace",
            "ada@ex<ample>.com\n",
            "Ada bossLovelace <ada@example.com>",
        ),
        ("  Ada  ", " ada@example.com ", "Ada <ada@example.com>"),
        ("Ada\r\0", "a\0da@example.com\r", "Ada <ada@example.com>"),
        // No name left: the email alone
        ("<>", "ada@example.com", "<ada@example.com>"),
        ("", "", "<>"),
    ];
    for (name, email, want) in cases {
        assert_eq!(identity(name, email), want, "{name:?} {email:?}");
    }
}

#[test]
fn a_stream_frames_every_document_and_the_message_by_length() {
    let (a, b, c) = (ItemId::generate(), ItemId::generate(), ItemId::generate());
    // Documents that read like commands, an empty one, and one with no newline at all
    let documents = [
        (a, b"\ndone\ncommit refs/heads/main\n".to_vec()),
        (b, Vec::new()),
        (c, vec![0xff, 0, b'\n']),
    ];
    for (message, written) in [
        ("sync", "sync\n"),
        ("sync\n", "sync\n"),
        ("", ""),
        ("two\nlines", "two\nlines\n"),
        ("data 999\nget-mark :1", "data 999\nget-mark :1\n"),
    ] {
        let stream = ImportStream {
            documents: &documents,
            files: &[("store.json", b"{}\n"), ("replicas", b"")],
            parent: Some(C1),
            merged: None,
            push_ref: "refs/sidedb/push/x",
            author: "Ada <ada@example.com>",
            committer: "sidedb <sidedb@sidedb.invalid>",
            message,
        }
        .bytes();
        let read = ImportedStream::read(&stream);
        assert_eq!(
            read.blobs,
            [
                (1, documents[0].1.clone()),
                (2, documents[1].1.clone()),
                (3, documents[2].1.clone()),
            ]
        );
        assert_eq!(read.message, written.as_bytes(), "{message:?}");
        assert_eq!(
            read.commit,
            [
                "commit refs/sidedb/push/x",
                "mark :4",
                "author Ada <ada@example.com> now",
                "committer sidedb <sidedb@sidedb.invalid> now",
                &format!("from {C1}"),
            ]
        );
        assert_eq!(
            read.file("store.json"),
            ("100644".to_owned(), b"{}\n".to_vec())
        );
        assert_eq!(read.file("replicas"), ("100644".to_owned(), Vec::new()));
        for (id, document) in &documents {
            assert_eq!(
                read.file(&path_of_item(*id)),
                ("100644".to_owned(), document.clone())
            );
        }
        assert_eq!(read.get_marks, [1, 2, 3, 4]);
        assert!(read.done);
    }
}

#[test]
fn a_fast_import_that_answers_too_few_or_too_many_ids_fails_the_finish() {
    for answer in ["", "only-one\n", "a\nb\nc\n"] {
        let dir = GitDir::new();
        let (mut t, git) = listed(&dir, &[], None);
        let doc = document(1, 1);
        t.store(ItemId::generate(), &doc, &version_of_blob(&doc), None)
            .unwrap();
        git.expect(&CONFIG_LIST, config_list(&[]));
        git.expect(&FAST_IMPORT, prints(answer));
        let finished = t.finish(&record(ReplicaId::generate(), true));
        let Err(TransportError::Git { command, stderr }) = finished else {
            panic!("{answer:?}: {finished:?}");
        };
        assert_eq!(command, "fast-import");
        assert_eq!(
            stderr,
            format!("{} object IDs for 2 objects", answer.lines().count())
        );
        // Nothing pushed, and nothing learned of the blob
        git.assert_done();
        assert!(t.versions.is_empty());
    }
}

#[test]
fn a_push_keeps_what_it_wrote_so_the_next_transport_doesnt_read_it_back() {
    let dir = GitDir::new();
    let (mut t, git) = listed(&dir, &[], None);
    let (a, b) = (ItemId::generate(), ItemId::generate());
    let (doc_a, doc_b) = (document(1, 2), document(2, 3));
    t.store(a, &doc_a, &version_of_blob(&doc_a), None).unwrap();
    t.store(b, &doc_b, &version_of_blob(&doc_b), None).unwrap();
    expect_commit(&git, C2);
    expect_push(&git, C2, prints(""));
    git.expect(
        &[
            "update-ref",
            &t.places.at(Place::Ref).tracking.clone(),
            C2,
            C1,
        ],
        prints(""),
    );
    t.finish(&record(ReplicaId::generate(), true)).unwrap();
    git.assert_done();
    drop(t);

    // The next sync's transport, as an application or the sidedb command opens one per sync: of the pushed tree, it
    // reads store.json and the replicas file, never the documents it wrote
    let git = ScriptedGit::default();
    let mut t = open(&git, &dir);
    expect_list(&git, &t, Some(C2), Some(C2));
    let json = git.object(&store_json(LORO_VERSION));
    let replicas = git.object(b"");
    let (oid_a, oid_b) = (oid(&doc_a), oid(&doc_b));
    git.expect(
        &ls_tree_args(C2),
        tree(&[
            ("store.json", &json),
            ("replicas", &replicas),
            (&path_of_item(a), &oid_a),
            (&path_of_item(b), &oid_b),
        ]),
    );
    git.expect(&["cat-file", "--batch"], Answer::Objects);
    let items = t.list().unwrap();
    git.assert_done();
    assert_eq!(
        git.last("cat-file").input.unwrap(),
        format!("{json}\n{replicas}\n").into_bytes()
    );
    let versions: Vec<_> = items.into_iter().map(|i| (i.id, i.version)).collect();
    let mut want = vec![(a, version_of_blob(&doc_a)), (b, version_of_blob(&doc_b))];
    want.sort_by_key(|(id, _)| *id);
    assert_eq!(versions, want);
}

#[test]
fn a_version_cache_that_cant_be_written_after_a_push_leaves_the_push_standing() {
    let dir = GitDir::new();
    let (mut t, git) = listed(&dir, &[], None);
    // Where the cache goes, a folder
    std::fs::create_dir_all(t.cache_path()).unwrap();
    let doc = document(1, 1);
    t.store(ItemId::generate(), &doc, &version_of_blob(&doc), None)
        .unwrap();
    expect_commit(&git, C2);
    expect_push(&git, C2, prints(""));
    git.expect(
        &[
            "update-ref",
            &t.places.at(Place::Ref).tracking.clone(),
            C2,
            C1,
        ],
        prints(""),
    );
    assert_eq!(
        t.finish(&record(ReplicaId::generate(), true)).unwrap(),
        NO_REPLICA
    );
    git.assert_done();
    assert_eq!(t.last_revision().as_deref(), Some(C2));
    // Known in memory all the same
    assert_eq!(t.versions[&oid(&doc)], version_of_blob(&doc));
}

#[test]
fn a_push_ref_that_cant_be_dropped_doesnt_stop_the_push() {
    let dir = GitDir::new();
    let (mut t, git) = listed(&dir, &[], None);
    let doc = document(1, 1);
    t.store(ItemId::generate(), &doc, &version_of_blob(&doc), None)
        .unwrap();
    git.expect(&CONFIG_LIST, config_list(&[]));
    git.expect(&FAST_IMPORT, Answer::Imports(C2));
    git.expect(
        &["update-ref", "-d", ANY, C2],
        Answer::Fails("fatal: locked"),
    );
    expect_push(&git, C2, prints(""));
    git.expect(
        &[
            "update-ref",
            &t.places.at(Place::Ref).tracking.clone(),
            C2,
            C1,
        ],
        prints(""),
    );
    t.finish(&record(ReplicaId::generate(), true)).unwrap();
    git.assert_done();
    assert_eq!(t.last_revision().as_deref(), Some(C2));
}

#[test]
fn each_git_command_failing_while_committing_fails_the_finish_and_pushes_nothing() {
    // fast-import failing mid-stream (a full disk, a parent it lacks) writes no ref: nothing to drop
    let steps: [(&[&str], Answer); 2] = [
        (&CONFIG_LIST, config_list(&[])),
        (&FAST_IMPORT, Answer::Imports(C2)),
    ];
    for failing in 0..steps.len() {
        let dir = GitDir::new();
        let (mut t, git) = listed(&dir, &[], None);
        let doc = document(1, 1);
        t.store(ItemId::generate(), &doc, &version_of_blob(&doc), None)
            .unwrap();
        for (args, answer) in &steps[..failing] {
            git.expect(args, answer.clone());
        }
        let (args, _) = &steps[failing];
        git.expect(args, Answer::Fails("fatal: disk full"));
        let finished = t.finish(&record(ReplicaId::generate(), true));
        let Err(TransportError::Git { command, stderr }) = finished else {
            panic!("{args:?}: {finished:?}");
        };
        assert_eq!(command, args[0]);
        assert_eq!(stderr, "fatal: disk full");
        git.assert_done();
        assert_eq!(t.pending.len(), 0);
    }
    // git that doesn't start
    let dir = GitDir::new();
    let (mut t, git) = listed(&dir, &[], None);
    git.expect(&CONFIG_LIST, config_list(&[]));
    git.expect(&FAST_IMPORT, Answer::Unstartable);
    let doc = document(1, 1);
    t.store(ItemId::generate(), &doc, &version_of_blob(&doc), None)
        .unwrap();
    assert!(matches!(
        t.finish(&record(ReplicaId::generate(), true)),
        Err(TransportError::Io(_))
    ));
    git.assert_done();
}

#[test]
fn an_unreadable_replicas_file_or_blob_fails_the_list() {
    // The replicas file and the item's blob are read together: git failing fails the list, and nothing is kept
    let dir = GitDir::new();
    let git = ScriptedGit::default();
    let mut t = open(&git, &dir);
    expect_list(&git, &t, Some(C1), None);
    let replicas = git.object(b"");
    let blob = git.object(&document(1, 1));
    let path = path_of_item(ItemId::generate());
    git.expect(
        &ls_tree_args(C1),
        tree(&[("replicas", &replicas), (&path, &blob)]),
    );
    git.expect(&["cat-file", "--batch"], Answer::Fails("fatal: bad object"));
    assert!(matches!(
        t.list(),
        Err(TransportError::Git { command, .. }) if command == "cat-file"
    ));
    git.assert_done();
    assert_eq!(
        git.last("cat-file").input.unwrap(),
        format!("{replicas}\n{blob}\n").into_bytes()
    );
    assert_eq!((t.replicas_blob, t.versions.len()), (None, 0));
}

#[test]
fn an_items_blob_git_lacks_fails_the_list_and_one_blob_of_two_items_is_read_once() {
    let dir = GitDir::new();
    let git = ScriptedGit::default();
    let mut t = open(&git, &dir);
    expect_list(&git, &t, Some(C1), None);
    let blob = git.object(&document(1, 1));
    let (a, b) = (ItemId::generate(), ItemId::generate());
    // Two items holding the same bytes, and one whose blob the clone lacks
    let lacking = "cd".repeat(20);
    git.expect(
        &ls_tree_args(C1),
        tree(&[
            (&path_of_item(a), &blob),
            (&path_of_item(b), &blob),
            (&path_of_item(ItemId::generate()), &lacking),
        ]),
    );
    git.expect(&["cat-file", "--batch"], Answer::Objects);
    assert!(matches!(
        t.list(),
        Err(TransportError::Git { command, stderr }) if command == "cat-file" && stderr == format!("{lacking} missing")
    ));
    git.assert_done();
    assert_eq!(
        git.last("cat-file").input.unwrap(),
        format!("{blob}\n{blob}\n{lacking}\n").into_bytes()
    );
    // Without it, both list with the blob's version
    let git = ScriptedGit::default();
    let mut t = open(&git, &dir);
    expect_list(&git, &t, Some(C2), None);
    let blob = git.object(&document(1, 1));
    git.expect(
        &ls_tree_args(C2),
        tree(&[(&path_of_item(a), &blob), (&path_of_item(b), &blob)]),
    );
    git.expect(&["cat-file", "--batch"], Answer::Objects);
    let versions: Vec<_> = t.list().unwrap().into_iter().map(|i| i.version).collect();
    let version = version_of_blob(&document(1, 1));
    assert_eq!(versions, [version.clone(), version]);
    git.assert_done();
}

#[test]
fn a_store_json_or_replicas_file_git_lacks_reads_as_empty() {
    // As each read alone did before the shared read: this sidedb's store, and no replicas
    let dir = GitDir::new();
    let git = ScriptedGit::default();
    let mut t = open(&git, &dir);
    expect_list(&git, &t, Some(C1), None);
    let lacking = "ab".repeat(20);
    git.expect(
        &ls_tree_args(C1),
        tree(&[("store.json", &lacking), ("replicas", &lacking)]),
    );
    git.expect(&["cat-file", "--batch"], Answer::Objects);
    assert_eq!(t.list().unwrap().len(), 0);
    git.assert_done();
    assert_eq!(t.newer_loro, None);
    assert_eq!(t.replicas.len(), 0);
    assert_eq!(t.replicas_blob.as_deref(), Some(lacking.as_str()));
}

#[test]
fn a_blob_that_isnt_a_document_lists_with_an_empty_version() {
    let dir = GitDir::new();
    let id = ItemId::generate();
    let (t, _) = listed(&dir, &[(id, b"not a loro document".to_vec())], None);
    assert_eq!(t.listed[&id].1, Version(loro::VersionVector::new()));
}

#[test]
fn a_version_cache_that_cant_be_written_fails_the_list() {
    let dir = GitDir::new();
    // Where its folder goes, a file
    std::fs::write(dir.0.join("sidedb"), b"").unwrap();
    let git = ScriptedGit::default();
    let mut t = open(&git, &dir);
    expect_list(&git, &t, Some(C1), None);
    let blob = git.object(&document(1, 1));
    let path = path_of_item(ItemId::generate());
    git.expect(&ls_tree_args(C1), tree(&[(&path, &blob)]));
    git.expect(&["cat-file", "--batch"], Answer::Objects);
    assert!(matches!(t.list(), Err(TransportError::Io(_))));
    git.assert_done();
}

#[test]
fn replicas_unseen_since_forget_before_are_dropped_except_this_one() {
    let dir = GitDir::new();
    let (ours, old, recent) = (
        ReplicaId::generate(),
        ReplicaId::generate(),
        ReplicaId::generate(),
    );
    let lines = format!("{ours} {C1} 10\n{old} {C1} 49\n{recent} {C1} 50\n");
    let (mut t, git) = listed(&dir, &[], Some(&lines));
    let doc = document(1, 1);
    t.store(ItemId::generate(), &doc, &version_of_blob(&doc), None)
        .unwrap();
    expect_commit(&git, C2);
    expect_push(&git, C2, prints(""));
    git.expect(
        &[
            "update-ref",
            &t.places.at(Place::Ref).tracking.clone(),
            C2,
            C1,
        ],
        prints(""),
    );
    let finished = t.finish(&ReplicaRecord {
        replica: ours,
        time: 1_000,
        merged_all: false,
        forget_before: 50,
    });
    git.assert_done();
    assert_eq!(finished.unwrap(), [old]);
    // A replica that merged only part keeps its last record
    let kept = parse_replicas(&imported(&git).file("replicas").1);
    assert_eq!(
        kept.keys().copied().collect::<BTreeSet<_>>(),
        BTreeSet::from([ours, recent])
    );
    assert_eq!(kept[&ours].time, 10);
}

#[test]
fn the_trim_floor_is_what_every_recent_replica_holds_of_the_item() {
    let dir = GitDir::new();
    let id = ItemId::generate();
    let doc = document(1, 5);
    // The record is read in replica order: r1's commit is looked at first
    let (a, b) = (ReplicaId::generate(), ReplicaId::generate());
    let (r1, r2) = (a.min(b), a.max(b));
    let stale = ReplicaId::generate();
    let lines = format!("{r1} {C1} 100\n{r2} {C2} 100\n{stale} {TREE} 1\n");
    let (mut t, git) = listed(&dir, &[(id, doc.clone())], Some(&lines));
    let path = path_of_item(id);
    // r2's commit holds an earlier copy, not yet read
    let older = document(1, 2);
    let older_oid = git.object(&older);
    git.expect(
        &["rev-parse", "--verify", "--quiet", &format!("{C1}:{path}")],
        prints(&oid(&doc)),
    );
    git.expect(
        &["rev-parse", "--verify", "--quiet", &format!("{C2}:{path}")],
        prints(&older_oid),
    );
    git.expect(&["cat-file", "blob", &older_oid], Answer::Objects);
    let floor = t.trim_floor(id, 50).unwrap();
    git.assert_done();
    assert_eq!(floor, Some(version_of_blob(&older)));
}

#[test]
fn the_trim_floor_is_unknown_for_an_item_not_listed_or_a_replica_whose_copy_cant_be_told() {
    let dir = GitDir::new();
    let id = ItemId::generate();
    let doc = document(1, 3);
    let replica = ReplicaId::generate();
    let line = format!("{replica} {C2} 100\n");
    let (mut t, git) = listed(&dir, &[(id, doc.clone())], Some(&line));
    assert_eq!(t.trim_floor(ItemId::generate(), 0).unwrap(), None);
    let path = path_of_item(id);
    git.expect(
        &["rev-parse", "--verify", "--quiet", &format!("{C2}:{path}")],
        Answer::Fails(""),
    );
    assert_eq!(t.trim_floor(id, 0).unwrap(), None);
    git.assert_done();
    // With no replica recorded since, the listed copy is the floor
    assert_eq!(
        t.trim_floor(id, 1_000).unwrap(),
        Some(version_of_blob(&doc))
    );
}

#[test]
fn a_batch_answer_is_read_blob_by_blob_and_what_isnt_a_blob_left_out() {
    let (a, b, c) = ("a".repeat(40), "b".repeat(40), "c".repeat(40));
    let answer = format!("{a} blob 3\nabc\n{b} missing\n{c} tree 2\nxy\n");
    assert_eq!(
        parse_batch(&[&a, &b, &c], answer.as_bytes()).unwrap(),
        [(a.clone(), b"abc".to_vec())]
    );
    // A blob holding newlines, and an empty one
    let answer = format!("{a} blob 3\n\n\n\n\n{b} blob 0\n\n");
    assert_eq!(
        parse_batch(&[&a, &b], answer.as_bytes()).unwrap(),
        [(a.clone(), b"\n\n\n".to_vec()), (b.clone(), Vec::new())]
    );
    let broken = [
        String::new(),
        format!("{a} blob x\nabc\n"),
        format!("{a} blob 9\nabc\n"),
    ];
    for answer in broken {
        assert!(
            matches!(
                parse_batch(&[&a], answer.as_bytes()),
                Err(TransportError::Git { .. })
            ),
            "{answer:?}"
        );
    }
    // The last blob may come without its newline
    assert_eq!(
        parse_batch(&[&a], format!("{a} blob 1\nz").as_bytes())
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn a_tree_listing_keeps_items_store_json_and_replicas_and_skips_the_rest() {
    let id = ItemId::generate();
    let path = path_of_item(id);
    let mut out = Vec::new();
    for entry in [
        format!("100644 blob {C1}\t{path}"),
        format!("100644 blob {C2}\tstore.json"),
        format!("100644 blob {TREE}\treplicas"),
        format!("040000 tree {C1}\titems/zz"),
        format!("100644 blob {C1}\titems/zz/not-an-item.loro"),
        "no tab here".to_owned(),
        "100644 blob\tmissing-oid".to_owned(),
    ] {
        out.extend(entry.bytes());
        out.push(0);
    }
    out.extend(b"\xff\xfe\t\xff");
    let listing = TreeListing::parse(&out);
    assert_eq!(listing.items, [(id, C1.to_owned())]);
    assert_eq!(listing.store_json.as_deref(), Some(C2));
    assert_eq!(listing.replicas.as_deref(), Some(TREE));
}
