//! [`GitRepository`] against a scripted git ([`super::super::scripted`]). Real git is in `crates/sidedb-cli/tests/`.

use super::super::scripted::{Answer, ScriptedGit, prints, tree};
use super::*;
use crate::{Change, FieldType, KindSchema, Schema, Store};

const C1: &str = "c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1";
const C2: &str = "c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2";
const C3: &str = "c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3";
/// `fnv1a("origin")`: where a sync with `origin` keeps its copies of the remote's refs.
const SYNCED: &str = "refs/sidedb/b9eae4fe785a14cf";

fn repository(git: &ScriptedGit, source: RefSource) -> GitRepository {
    GitRepository::with_git(Box::new(git.clone()), source)
}

fn remote(git: &ScriptedGit) -> GitRepository {
    repository(git, RefSource::Remote("origin".into()))
}

fn ls_tree(commit: &str) -> [&str; 7] {
    ["ls-tree", "-r", "-z", commit, "--", "items", "store.json"]
}

fn fetch(git: &ScriptedGit) {
    git.expect(
        &[
            "fetch",
            "--no-tags",
            "--no-write-fetch-head",
            "--stdin",
            "--",
            "origin",
        ],
        prints(""),
    );
}

/// Items as sidedb writes them: each a task with a title, its document and ID, in ID order.
fn items(count: usize) -> Vec<(ItemId, Vec<u8>)> {
    let schema = Schema::new().kind("task", KindSchema::new().field("title", FieldType::Scalar));
    let mut store = Store::in_memory(schema).unwrap();
    (0..count)
        .map(|n| {
            let id = store
                .put(Change::create("task").set("title", format!("Task {n}").as_str()))
                .unwrap();
            (id, store.snapshot(id))
        })
        .collect()
}

const STORE_JSON: &str = "{\"format\":1,\"fan_out\":2,\"loro\":\"1.21.1\"}\n";

/// A database's tree at `commit`: `store.json` and the items, whose blobs git has.
fn expect_tree(git: &ScriptedGit, commit: &str, items: &[(ItemId, Vec<u8>)], store_json: &str) {
    let mut entries = vec![("store.json".to_owned(), git.object(store_json.as_bytes()))];
    // A file that isn't an item is no item
    entries.push(("items/README".into(), git.object(b"notes")));
    for (id, bytes) in items {
        entries.push((super::super::path_of_item(*id), git.object(bytes)));
    }
    let entries: Vec<(&str, &str)> = entries
        .iter()
        .map(|(p, o)| (p.as_str(), o.as_str()))
        .collect();
    git.expect(&ls_tree(commit), tree(&entries));
}

/// The one database at `refs/app/data`, read from the remote.
fn one_database(git: &ScriptedGit, items: &[(ItemId, Vec<u8>)]) -> GitDatabase {
    git.expect(
        &["ls-remote", "--", "origin"],
        prints(&format!("{C1}\trefs/app/data\n")),
    );
    fetch(git);
    expect_tree(git, C1, items, STORE_JSON);
    git.expect(&["cat-file", "--batch"], Answer::Objects);
    let mut found = remote(git).databases().unwrap();
    assert_eq!(found.len(), 1);
    found.pop().unwrap()
}

fn export(
    git: &ScriptedGit,
    database: &GitDatabase,
    ids: &[ItemId],
) -> (Result<Vec<RefusedItem>>, String) {
    let mut out = Vec::new();
    let result = remote(git).export(database, ids, &mut out);
    (result, String::from_utf8(out).unwrap())
}

/// The IDs in an export, in its order.
fn exported(json: &str) -> Vec<ItemId> {
    json.lines()
        .filter_map(|line| line.strip_prefix("{\"id\":\"")?.get(..36)?.parse().ok())
        .collect()
}

#[test]
fn a_remote_without_a_ref_that_may_hold_a_database_has_none_and_nothing_is_fetched() {
    for listed in [
        String::new(),
        format!("{C1}\tHEAD\n{C1}\trefs/heads/main\n{C2}\trefs/tags/v1\n{C2}\trefs/tags/v1^{{}}\n"),
    ] {
        let git = ScriptedGit::default();
        git.expect(&["ls-remote", "--", "origin"], prints(&listed));
        assert_eq!(remote(&git).databases().unwrap(), []);
        git.assert_done();
    }
}

#[test]
fn the_remotes_databases_are_listed_with_their_items_format_and_loro() {
    let git = ScriptedGit::default();
    let stored = items(3);
    git.expect(
        &["ls-remote", "--", "origin"],
        prints(&format!(
            "{C1}\tHEAD\n{C1}\trefs/heads/main\n{C3}\trefs/z/other\n{C2}\trefs/app/data\n{C1}\trefs/pull/1/head\n\
             {C1}\trefs/bad name\nnot-an-oid\trefs/app/forged\n"
        )),
    );
    fetch(&git);
    expect_tree(&git, C2, &stored, STORE_JSON);
    // A ref of another tree: no store.json at its root, so no database
    git.expect(&ls_tree(C3), tree(&[("items/x", "0123")]));
    git.expect(&["cat-file", "--batch"], Answer::Objects);
    let found = remote(&git).databases().unwrap();
    git.assert_done();
    // Only the refs that may hold a database are fetched, named on stdin, in order
    assert_eq!(
        git.last("fetch").input.as_deref(),
        Some(&b"refs/app/data\nrefs/z/other\n"[..])
    );
    assert_eq!(found.len(), 1);
    let database = &found[0];
    assert_eq!(
        (database.data_ref(), database.commit(), database.items()),
        ("refs/app/data", C2, 3)
    );
    assert_eq!((database.format(), database.loro()), (1, Some("1.21.1")));
}

#[test]
fn a_store_json_that_names_no_values_reads_as_this_sidedbs_and_no_loro() {
    let git = ScriptedGit::default();
    git.expect(
        &["ls-remote", "--", "origin"],
        prints(&format!("{C1}\trefs/app/data\n")),
    );
    fetch(&git);
    expect_tree(&git, C1, &[], "{}");
    git.expect(&["cat-file", "--batch"], Answer::Objects);
    let found = remote(&git).databases().unwrap();
    assert_eq!(
        (found[0].format(), found[0].loro(), found[0].items()),
        (1, None, 0)
    );
}

#[test]
fn several_databases_are_listed_in_the_order_of_their_refs() {
    let git = ScriptedGit::default();
    git.expect(
        &["ls-remote", "--", "origin"],
        prints(&format!("{C2}\trefs/b/data\n{C1}\trefs/a/data\n")),
    );
    fetch(&git);
    expect_tree(&git, C1, &items(1), STORE_JSON);
    expect_tree(&git, C2, &items(2), STORE_JSON);
    git.expect(&["cat-file", "--batch"], Answer::Objects);
    let found = remote(&git).databases().unwrap();
    let refs: Vec<_> = found.iter().map(|d| (d.data_ref(), d.items())).collect();
    assert_eq!(refs, [("refs/a/data", 1), ("refs/b/data", 2)]);
}

#[test]
fn a_git_that_fails_fails_the_listing_with_its_message() {
    let cases: [(&[(&str, Answer)], &str); 3] = [
        (
            &[(
                "ls-remote",
                Answer::Fails("fatal: 'origin' does not appear to be a git repository"),
            )],
            "git ls-remote: fatal: 'origin' does not appear to be a git repository",
        ),
        (
            &[
                ("ls-remote", prints(&format!("{C1}\trefs/app/data\n"))),
                ("fetch", Answer::Fails("fatal: unable to access")),
            ],
            "git fetch: fatal: unable to access",
        ),
        (
            &[
                ("ls-remote", prints(&format!("{C1}\trefs/app/data\n"))),
                ("fetch", prints("")),
                ("ls-tree", Answer::Fails("fatal: not a tree object")),
            ],
            "git ls-tree: fatal: not a tree object",
        ),
    ];
    for (answers, message) in cases {
        let git = ScriptedGit::default();
        for (command, answer) in answers.iter().map(|(c, a)| (*c, a)) {
            let args: Vec<&str> = match command {
                "ls-remote" => vec!["ls-remote", "--", "origin"],
                "fetch" => vec![
                    "fetch",
                    "--no-tags",
                    "--no-write-fetch-head",
                    "--stdin",
                    "--",
                    "origin",
                ],
                _ => ls_tree(C1).to_vec(),
            };
            git.expect(&args, answer.clone());
        }
        let error = remote(&git).databases().unwrap_err();
        assert_eq!(error.to_string(), message);
    }
}

#[test]
fn the_last_syncs_copies_are_read_without_the_network_named_as_the_remote_names_them() {
    let git = ScriptedGit::default();
    let source = RefSource::LastSync("origin".into());
    git.expect(
        &[
            "for-each-ref",
            "--format=%(objectname) %(refname)",
            "--",
            SYNCED,
        ],
        prints(&format!(
            "{C2}\t{SYNCED}/b/data\n{C2} {SYNCED}/b/data\n{C1} {SYNCED}/a/data\n{C3} refs/sidedb/0000000000000000/x\n"
        )),
    );
    expect_tree(&git, C1, &items(2), STORE_JSON);
    expect_tree(&git, C2, &items(1), STORE_JSON);
    git.expect(&["cat-file", "--batch"], Answer::Objects);
    let repo = repository(&git, source.clone());
    assert_eq!(repo.source(), &source);
    let found = repo.databases().unwrap();
    git.assert_done();
    let refs: Vec<_> = found.iter().map(|d| (d.data_ref(), d.commit())).collect();
    assert_eq!(refs, [("refs/a/data", C1), ("refs/b/data", C2)]);
}

#[test]
fn the_copies_read_are_where_a_transport_syncing_with_the_remote_keeps_them() {
    let git = ScriptedGit::default();
    git.expect(&["check-ref-format", "refs/app/data"], prints(""));
    git.expect(
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        prints("/nonexistent/sidedb-unit\n"),
    );
    let transport = crate::GitTransport::with_git(
        Box::new(git.clone()),
        "origin".into(),
        "refs/app/data".into(),
    )
    .unwrap();
    assert_eq!(transport.tracking_ref, format!("{SYNCED}/app/data"));
}

#[test]
fn a_database_is_found_by_name_in_the_last_sync_with_its_configured_remote() {
    // Another remote for another database: this one's is origin
    let git = ScriptedGit::default();
    git.expect(
        &["config", "--list", "-z"],
        prints("sidedb.notes.remote\nbackup\0"),
    );
    let repo = GitRepository::last_sync_of_with_git(Box::new(git.clone()), "tasks").unwrap();
    assert_eq!(repo.source(), &RefSource::LastSync("origin".into()));
    let list = |git: &ScriptedGit| {
        git.expect(
            &[
                "for-each-ref",
                "--format=%(objectname) %(refname)",
                "--",
                SYNCED,
            ],
            prints(&format!(
                "{C1} {SYNCED}/sidedb/db/notes\n{C2} {SYNCED}/sidedb/db/tasks\n"
            )),
        );
        expect_tree(git, C1, &items(1), STORE_JSON);
        expect_tree(git, C2, &items(2), STORE_JSON);
        git.expect(&["cat-file", "--batch"], Answer::Objects);
    };
    list(&git);
    let tasks = repo.database("tasks").unwrap().unwrap();
    assert_eq!(
        (tasks.data_ref(), tasks.commit(), tasks.items()),
        ("refs/sidedb/db/tasks", C2, 2)
    );
    list(&git);
    assert_eq!(repo.database("other").unwrap(), None);
    git.assert_done();
    // A configuration git can't read fails
    let git = ScriptedGit::default();
    git.expect(
        &["config", "--list", "-z"],
        Answer::Fails("fatal: bad config"),
    );
    assert!(GitRepository::last_sync_of_with_git(Box::new(git), "tasks").is_err());
    // The remote the configuration names
    let git = ScriptedGit::default();
    git.expect(
        &["config", "--list", "-z"],
        prints("sidedb.tasks.remote\nbackup\0"),
    );
    let repo = GitRepository::last_sync_of_with_git(Box::new(git), "tasks").unwrap();
    assert_eq!(repo.source(), &RefSource::LastSync("backup".into()));
}

#[test]
fn a_clone_that_never_synced_has_no_copies() {
    let git = ScriptedGit::default();
    git.expect(
        &[
            "for-each-ref",
            "--format=%(objectname) %(refname)",
            "--",
            SYNCED,
        ],
        prints(""),
    );
    let repo = repository(&git, RefSource::LastSync("origin".into()));
    assert_eq!(repo.databases().unwrap(), []);
}

#[test]
fn every_item_is_exported_in_id_order_as_the_store_exports_it() {
    let git = ScriptedGit::default();
    let stored = items(3);
    let database = one_database(&git, &stored);
    git.expect(&["cat-file", "--batch"], Answer::Objects);
    let (result, json) = export(&git, &database, &[]);
    assert_eq!(result.unwrap(), []);
    git.assert_done();
    let ids: Vec<ItemId> = stored.iter().map(|(id, _)| *id).collect();
    assert_eq!(exported(&json), ids);
    assert!(
        json.starts_with("{\"sidedb_export\":1,\"items\":[\n{\"id\":"),
        "{json}"
    );
    assert!(json.contains("\"fields\":{\"title\":\"Task 0\"}"), "{json}");
    assert!(json.ends_with("\n]}\n"), "{json}");
}

#[test]
fn an_empty_database_exports_no_items() {
    let git = ScriptedGit::default();
    let database = one_database(&git, &[]);
    let (result, json) = export(&git, &database, &[]);
    assert_eq!(result.unwrap(), []);
    assert_eq!(json, "{\"sidedb_export\":1,\"items\":[\n]}\n");
}

#[test]
fn the_items_named_are_exported_once_each_in_id_order() {
    let git = ScriptedGit::default();
    let stored = items(4);
    let database = one_database(&git, &stored);
    let (first, third) = (stored[0].0, stored[2].0);
    for (ids, want) in [
        (vec![third], vec![third]),
        (vec![third, first, third], vec![first, third]),
    ] {
        git.expect(&["cat-file", "--batch"], Answer::Objects);
        let (result, json) = export(&git, &database, &ids);
        assert_eq!(result.unwrap(), []);
        assert_eq!(exported(&json), want);
        assert_eq!(
            git.last("cat-file").input.unwrap().len(),
            want.len() * 41,
            "only the blobs named are read"
        );
    }
}

#[test]
fn an_id_the_database_doesnt_hold_fails_before_anything_is_written() {
    let git = ScriptedGit::default();
    let stored = items(2);
    let database = one_database(&git, &stored);
    let missing = ItemId::generate();
    let (result, json) = export(&git, &database, &[stored[0].0, missing]);
    assert!(matches!(result, Err(Error::ItemNotFound(id)) if id == missing));
    assert_eq!(json, "");
    git.assert_done();
}

#[test]
fn a_document_that_fails_a_syncs_checks_is_left_out_and_returned() {
    let git = ScriptedGit::default();
    let mut stored = items(4);
    // Not a Loro document; another item's document; one past the size a sync takes
    stored[0].1 = b"not loro".to_vec();
    stored[1].1 = stored[3].1.clone();
    let limit = SyncLimits::default().document_bytes;
    stored[2].1 = vec![0; limit + 1];
    let database = one_database(&git, &stored);
    git.expect(&["cat-file", "--batch"], Answer::Objects);
    let (result, json) = export(&git, &database, &[]);
    let refused = result.unwrap();
    assert_eq!(
        refused,
        [
            RefusedItem {
                item: stored[0].0,
                reason: Refusal::Corrupt
            },
            RefusedItem {
                item: stored[1].0,
                reason: Refusal::WrongItem
            },
            RefusedItem {
                item: stored[2].0,
                reason: Refusal::TooLarge {
                    bytes: limit + 1,
                    limit
                }
            },
        ]
    );
    assert_eq!(exported(&json), [stored[3].0]);
    assert!(
        json.starts_with("{\"sidedb_export\":1,\"items\":[\n{"),
        "{json}"
    );
}

#[test]
fn a_header_that_reads_with_a_body_that_doesnt_is_corrupt() {
    let git = ScriptedGit::default();
    let mut stored = items(1);
    let last = stored[0].1.len() - 1;
    stored[0].1[last] ^= 0xff;
    let database = one_database(&git, &stored);
    git.expect(&["cat-file", "--batch"], Answer::Objects);
    let (result, _) = export(&git, &database, &[]);
    assert_eq!(result.unwrap()[0].reason, Refusal::Corrupt);
}

#[test]
fn a_large_database_is_read_a_batch_of_blobs_at_a_time() {
    let git = ScriptedGit::default();
    let stored = items(EXPORT_BATCH + 1);
    let database = one_database(&git, &stored);
    git.expect(&["cat-file", "--batch"], Answer::Objects);
    git.expect(&["cat-file", "--batch"], Answer::Objects);
    let (result, json) = export(&git, &database, &[]);
    assert_eq!(result.unwrap(), []);
    assert_eq!(exported(&json).len(), EXPORT_BATCH + 1);
    git.assert_done();
}

#[test]
fn a_store_of_a_later_format_isnt_exported() {
    let git = ScriptedGit::default();
    git.expect(
        &["ls-remote", "--", "origin"],
        prints(&format!("{C1}\trefs/app/data\n")),
    );
    fetch(&git);
    expect_tree(&git, C1, &items(1), "{\"format\":2,\"fan_out\":2}");
    git.expect(&["cat-file", "--batch"], Answer::Objects);
    let database = remote(&git).databases().unwrap().pop().unwrap();
    // Listed, with the format that says why it isn't read
    assert_eq!(database.format(), 2);
    let (result, json) = export(&git, &database, &[]);
    assert!(matches!(
        result,
        Err(Error::Transport(TransportError::UnsupportedStore {
            found: 2,
            ..
        }))
    ));
    assert_eq!(json, "");
}

#[test]
fn a_blob_the_clone_lacks_or_a_git_that_fails_fails_the_export() {
    let git = ScriptedGit::default();
    let stored = items(1);
    let database = one_database(&git, &stored);
    git.expect(&["cat-file", "--batch"], prints(""));
    assert!(matches!(
        export(&git, &database, &[]).0,
        Err(Error::Transport(TransportError::Git { .. }))
    ));
    git.expect(&["cat-file", "--batch"], Answer::Fails("fatal: bad object"));
    assert!(matches!(
        export(&git, &database, &[]).0,
        Err(Error::Transport(TransportError::Git { .. }))
    ));
    // A blob git answers as missing
    let other = GitDatabase {
        items: vec![(
            stored[0].0,
            "0000000000000000000000000000000000000000".into(),
        )],
        ..database
    };
    git.expect(&["cat-file", "--batch"], Answer::Objects);
    let (result, _) = export(&git, &other, &[]);
    let Err(Error::Transport(TransportError::Git { command, stderr })) = result else {
        panic!("{result:?}");
    };
    assert_eq!(command, "cat-file");
    assert!(stderr.ends_with("no such blob in the clone"), "{stderr}");
}

#[test]
fn an_export_that_cant_be_written_fails() {
    /// A disk with no room left.
    struct FullDisk;
    impl Write for FullDisk {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            Err(std::io::Error::other("disk full"))
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let git = ScriptedGit::default();
    let database = one_database(&git, &items(1));
    let result = remote(&git).export(&database, &[], &mut FullDisk);
    assert!(matches!(result, Err(Error::Io(_))));
}

#[test]
fn only_a_plain_name_outside_branches_tags_and_hosts_refs_may_hold_a_database() {
    let cases = [
        ("refs/app/data", true),
        ("refs/atm/items", true),
        ("refs/sidedb-test/data_1.v2", true),
        ("HEAD", false),
        ("refs/heads/main", false),
        ("refs/tags/v1", false),
        ("refs/tags/v1^{}", false),
        ("refs/pull/7/head", false),
        ("refs/merge-requests/7/head", false),
        ("refs/keep-around/abc", false),
        ("refs/pipelines/1", false),
        ("refs/environments/prod", false),
        ("refs/changes/01/1/1", false),
        ("refs/app data", false),
        ("refs/app/-n", true),
        ("refs/app/../x", false),
        ("refs/app//x", false),
        ("refs/app/", false),
        ("refs/app/data.lock", false),
        ("refs/app.lock/data", false),
        ("refs/app/.hidden", false),
        ("refs/app/data.locked", true),
        ("refs/app/caf\u{e9}", false),
        ("refs/app/x:y", false),
        ("refs/app/$(id)", false),
    ];
    for (name, want) in cases {
        assert_eq!(may_hold_a_database(name), want, "{name}");
    }
    assert!(!may_hold_a_database(&format!("refs/{}", "a".repeat(251))));
    assert!(may_hold_a_database(&format!("refs/{}", "a".repeat(250))));
}

#[test]
fn an_object_id_is_forty_or_sixty_four_hex_digits() {
    let cases = [
        (C1.to_owned(), true),
        ("a".repeat(64), true),
        ("A".repeat(40), true),
        ("a".repeat(39), false),
        ("a".repeat(41), false),
        ("g".repeat(40), false),
        (String::new(), false),
    ];
    for (text, want) in cases {
        assert_eq!(is_object_id(&text), want, "{text}");
    }
}

// The log (design §4.5)

fn log_args(commit: &str, limit: usize) -> Vec<String> {
    [
        "log",
        "--format=%H%x00%ct%x00%an%x00%ae%x00%B",
        "-z",
        "--raw",
        "--root",
        "--no-renames",
        "--no-relative",
        "--no-follow",
        "--no-show-signature",
        &format!("--max-count={limit}"),
        "--end-of-options",
        commit,
        "--",
        "items",
    ]
    .map(str::to_owned)
    .to_vec()
}

fn expect_log(git: &ScriptedGit, commit: &str, limit: usize, answer: Answer) {
    let args = log_args(commit, limit);
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    git.expect(&args, answer);
}

/// One commit as `git log -z --raw` prints it with [`GitRepository::log`]'s format: its fields, then the files it
/// changed. A commit without files (a merge) has no newline after its message.
fn logged(id: &str, seconds: i64, message: &str, paths: &[String]) -> Vec<u8> {
    let mut out =
        format!("{id}\0{seconds}\0Ada Lovelace\0ada@example.com\0{message}\n\0").into_bytes();
    if !paths.is_empty() {
        out.push(b'\n');
    }
    for path in paths {
        out.extend(format!(":100644 100644 {C1} {C2} M\0{path}\0").bytes());
    }
    out
}

fn path(id: ItemId) -> String {
    super::super::path_of_item(id)
}

#[test]
fn a_log_lists_each_commit_newest_first_with_the_items_it_changed() {
    let git = ScriptedGit::default();
    let database = one_database(&git, &[]);
    let (a, b, c) = (ItemId::generate(), ItemId::generate(), ItemId::generate());
    let mut sorted = [a, b, c];
    sorted.sort();
    let mut out = logged(
        C3,
        1_800_000_002,
        "sync from laptop",
        // Many items, one twice (a removal and an addition), and files that aren't items
        &[
            path(c),
            path(a),
            "items/README".into(),
            path(b),
            path(a),
            "items/ab/not-an-id.loro".into(),
        ],
    );
    // A merge commit, with no files, then the first commit
    out.extend(logged(C2, 1_800_000_001, "merge", &[]));
    out.extend(logged(
        C1,
        1_800_000_000,
        "first\n\nwith a body",
        &[path(a)],
    ));
    expect_log(&git, C1, 100, Answer::Prints(out));
    let commits = remote(&git).log(&database, 100).unwrap();
    git.assert_done();
    let summary: Vec<(&str, i64, &str, Vec<ItemId>)> = commits
        .iter()
        .map(|c| (c.id.as_str(), c.time, c.message.as_str(), c.items.clone()))
        .collect();
    assert_eq!(
        summary,
        [
            (C3, 1_800_000_002_000, "sync from laptop", sorted.to_vec()),
            (C2, 1_800_000_001_000, "merge", vec![]),
            (C1, 1_800_000_000_000, "first\n\nwith a body", vec![a]),
        ]
    );
    assert_eq!(
        commits[0].author,
        Some(Author::new("Ada Lovelace").email("ada@example.com"))
    );
}

#[test]
fn a_commit_by_sidedbs_own_identity_or_by_no_one_has_no_author() {
    let git = ScriptedGit::default();
    let database = one_database(&git, &[]);
    let commit = |id: &str, name: &str, email: &str| {
        format!("{id}\0{}\0{name}\0{email}\0sync\n\0", 1_800_000_000).into_bytes()
    };
    let cases = [
        // A clone with no git user: sidedb authored it
        ("sidedb", "sidedb@sidedb.invalid", None),
        // A name-only database: the name alone
        ("Ada", "", Some(Author::new("Ada"))),
        // sidedb's name with another email is someone's
        (
            "sidedb",
            "ada@example.com",
            Some(Author::new("sidedb").email("ada@example.com")),
        ),
        // A commit another tool wrote with no name names no one
        ("", "ada@example.com", None),
    ];
    let mut out = Vec::new();
    for (name, email, _) in &cases {
        out.extend(commit(C1, name, email));
    }
    expect_log(&git, C1, 100, Answer::Prints(out));
    let commits = remote(&git).log(&database, 100).unwrap();
    git.assert_done();
    let authors: Vec<_> = commits.into_iter().map(|c| c.author).collect();
    let want: Vec<_> = cases.into_iter().map(|(_, _, author)| author).collect();
    assert_eq!(authors, want);
}

#[test]
fn the_databases_own_record_is_never_listed_counted_exported_or_logged() {
    // The record (design §3.6) is a document under the nil ID, synced beside the items
    let git = ScriptedGit::default();
    let stored = items(2);
    let mut with_record = stored.clone();
    with_record.push((ItemId::DATABASE, b"the record".to_vec()));
    let database = one_database(&git, &with_record);
    assert_eq!(database.items(), 2);
    git.expect(&["cat-file", "--batch"], Answer::Objects);
    let (result, json) = export(&git, &database, &[]);
    assert_eq!(result.unwrap(), []);
    let mut want: Vec<ItemId> = stored.iter().map(|(id, _)| *id).collect();
    want.sort();
    assert_eq!(exported(&json), want);
    // Named, it is no item the database holds
    let (result, json) = export(&git, &database, &[ItemId::DATABASE]);
    assert!(result.is_err());
    assert_eq!(json, "");

    // At a past commit too
    expect_commit_of(&git, C2, prints(&format!("{C2}\n")));
    expect_is_ancestor(&git, C2, C1, prints(""));
    expect_tree(&git, C2, &with_record[1..], STORE_JSON);
    git.expect(&["cat-file", "--batch"], Answer::Objects);
    let then = remote(&git).database_at(&database, C2).unwrap();
    assert_eq!(then.items(), 1);

    // And a commit that changed only the record changed no item
    let (a, _) = stored[0];
    let mut out = logged(
        C2,
        1_800_000_001,
        "deleted",
        &[path(ItemId::DATABASE), path(a)],
    );
    out.extend(logged(
        C1,
        1_800_000_000,
        "record only",
        &[path(ItemId::DATABASE)],
    ));
    expect_log(&git, C1, 100, Answer::Prints(out));
    let commits = remote(&git).log(&database, 100).unwrap();
    let items: Vec<Vec<ItemId>> = commits.iter().map(|c| c.items.clone()).collect();
    assert_eq!(items, [vec![a], vec![]]);
    git.assert_done();
}

#[test]
fn a_log_of_no_commits_is_empty_and_the_limit_goes_to_git() {
    for limit in [0, 1, 100] {
        let git = ScriptedGit::default();
        let database = one_database(&git, &[]);
        expect_log(&git, C1, limit, prints(""));
        assert_eq!(remote(&git).log(&database, limit).unwrap(), []);
        git.assert_done();
    }
}

#[test]
fn a_message_is_read_up_to_its_nul_whatever_it_holds() {
    let git = ScriptedGit::default();
    let database = one_database(&git, &[]);
    let id = ItemId::generate();
    // Bytes that look like the log's own: a raw entry's colon, a newline, an object ID; and text that isn't UTF-8
    let message = format!("\n:100644 x\n{C2}\u{1b}[31m");
    let mut out = logged(C1, 0, &message, &[path(id)]);
    out.extend(b"c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2\0-5\0\xff\0e\0m\n\0");
    expect_log(&git, C1, 10, Answer::Prints(out));
    let commits = remote(&git).log(&database, 10).unwrap();
    assert_eq!(commits[0].message, message.trim_end_matches('\n'));
    assert_eq!(commits[0].items, [id]);
    assert_eq!(
        (commits[1].time, commits[1].author.clone()),
        (-5_000, Some(Author::new("\u{fffd}").email("e")))
    );
}

#[test]
fn a_log_that_doesnt_read_fails_with_what_it_lacks() {
    let cases: [(&[u8], &str); 6] = [
        (b"c1c1", "no end to a commit ID"),
        (b"zz\0", "\"zz\" isn't a commit ID"),
        (
            b"c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1\0soon\0",
            "a time that isn't a number",
        ),
        (
            b"c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1\x001\0a\0e\0m",
            "no end to a message",
        ),
        (
            b"c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1\x001\0a\0e\0m\0\n:100644",
            "no end to a raw entry",
        ),
        (
            b"c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1\x001\0a\0e\0m\0\n:100644\0items/x",
            "no end to a path",
        ),
    ];
    for (out, why) in cases {
        let git = ScriptedGit::default();
        let database = one_database(&git, &[]);
        expect_log(&git, C1, 1, Answer::Prints(out.to_vec()));
        let error = remote(&git).log(&database, 1).unwrap_err();
        assert_eq!(
            error.to_string(),
            format!("git log: unreadable output: {why}")
        );
    }
    let git = ScriptedGit::default();
    let database = one_database(&git, &[]);
    expect_log(&git, C1, 1, Answer::Fails("fatal: bad object"));
    assert_eq!(
        remote(&git).log(&database, 1).unwrap_err().to_string(),
        "git log: fatal: bad object"
    );
}

// A database at a commit or a tag (design §4.5)

fn expect_commit_of(git: &ScriptedGit, rev: &str, answer: Answer) {
    let peeled = format!("{rev}^{{commit}}");
    git.expect(
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            "--end-of-options",
            &peeled,
        ],
        answer,
    );
}

fn expect_is_ancestor(git: &ScriptedGit, commit: &str, head: &str, answer: Answer) {
    git.expect(&["merge-base", "--is-ancestor", commit, head], answer);
}

fn expect_tag_name(git: &ScriptedGit, name: &str, answer: Answer) {
    git.expect(&["check-ref-format", &format!("refs/tags/{name}")], answer);
}

fn refusal(result: Result<GitDatabase, TransportError>) -> RevisionRefusal {
    match result {
        Err(TransportError::Revision { reason, .. }) => reason,
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_commit_in_the_history_reads_the_database_as_it_was_there() {
    // A full ID and an abbreviated one, resolved by git
    for rev in [C1, "c1c1c1c"] {
        let git = ScriptedGit::default();
        let stored = items(3);
        // Now at C3; at C1 it held the first two items, and was written by another Loro
        git.expect(
            &["ls-remote", "--", "origin"],
            prints(&format!("{C3}\trefs/app/data\n")),
        );
        fetch(&git);
        expect_tree(&git, C3, &stored, STORE_JSON);
        git.expect(&["cat-file", "--batch"], Answer::Objects);
        let now = remote(&git).databases().unwrap().pop().unwrap();
        expect_commit_of(&git, rev, prints(&format!("{C1}\n")));
        expect_is_ancestor(&git, C1, C3, prints(""));
        expect_tree(
            &git,
            C1,
            &stored[..2],
            "{\"format\":1,\"fan_out\":2,\"loro\":\"1.20.0\"}",
        );
        git.expect(&["cat-file", "--batch"], Answer::Objects);
        let then = remote(&git).database_at(&now, rev).unwrap();
        assert_eq!(
            (then.data_ref(), then.commit(), then.items(), then.loro()),
            ("refs/app/data", C1, 2, Some("1.20.0"))
        );
        // And it exports as any database does
        git.expect(&["cat-file", "--batch"], Answer::Objects);
        let (result, json) = export(&git, &then, &[]);
        assert_eq!(result.unwrap(), []);
        let mut want: Vec<ItemId> = stored[..2].iter().map(|(id, _)| *id).collect();
        want.sort();
        assert_eq!(exported(&json), want);
        git.assert_done();
    }
}

#[test]
fn a_commit_outside_the_history_or_unknown_is_refused() {
    let git = ScriptedGit::default();
    let database = one_database(&git, &[]);
    expect_commit_of(&git, C2, prints(&format!("{C2}\n")));
    expect_is_ancestor(&git, C2, C1, Answer::Fails(""));
    let result = remote(&git).database_at(&database, C2);
    assert_eq!(
        result.as_ref().unwrap_err().to_string(),
        format!("{C2}: the commit isn't in refs/app/data's history")
    );
    assert_eq!(
        refusal(result),
        RevisionRefusal::OutsideHistory {
            data_ref: "refs/app/data".into()
        }
    );
    // git knows no such commit, or answers what isn't one
    for answer in [Answer::Fails(""), prints("not an id\n")] {
        expect_commit_of(&git, "abcd", answer);
        let result = remote(&git).database_at(&database, "abcd");
        assert_eq!(
            result.as_ref().unwrap_err().to_string(),
            "abcd: no such commit or tag"
        );
        assert_eq!(refusal(result), RevisionRefusal::Unknown);
    }
    git.assert_done();
}

#[test]
fn a_git_that_fails_to_tell_ancestry_fails_with_its_message() {
    let git = ScriptedGit::default();
    let database = one_database(&git, &[]);
    expect_commit_of(&git, C2, prints(&format!("{C2}\n")));
    expect_is_ancestor(&git, C2, C1, Answer::Fails("fatal: not a valid commit"));
    expect_is_ancestor(&git, C2, C1, Answer::Fails("fatal: not a valid commit"));
    let error = remote(&git).database_at(&database, C2).unwrap_err();
    assert_eq!(
        error.to_string(),
        "git merge-base: fatal: not a valid commit"
    );
    git.assert_done();
}

#[test]
fn a_tag_on_the_remote_is_fetched_by_name_and_peeled_to_its_commit() {
    // An annotated tag (the remote lists it peeled too, in either order), and a lightweight one
    let listings = [
        format!("{C3}\trefs/tags/v1\n{C2}\trefs/tags/v1^{{}}\n"),
        format!("{C2}\trefs/tags/v1^{{}}\n{C3}\trefs/tags/v1\n"),
        format!("{C2}\trefs/tags/v1\n"),
    ];
    for listing in listings {
        let git = ScriptedGit::default();
        let stored = items(1);
        let database = one_database(&git, &stored);
        expect_tag_name(&git, "v1", prints(""));
        git.expect(
            &["ls-remote", "--tags", "--", "origin", "refs/tags/v1"],
            // Other tags a pattern matches, and a line that isn't the remote's
            prints(&format!(
                "{C1}\trefs/tags/x/refs/tags/v1\nzz\trefs/tags/v1\n{listing}"
            )),
        );
        fetch(&git);
        expect_commit_of(&git, C2, prints(&format!("{C2}\n")));
        expect_tree(&git, C2, &stored, STORE_JSON);
        git.expect(&["cat-file", "--batch"], Answer::Objects);
        let at = remote(&git).database_at(&database, "v1").unwrap();
        git.assert_done();
        assert_eq!((at.commit(), at.items()), (C2, 1));
        assert_eq!(
            git.last("fetch").input.as_deref(),
            Some(&b"refs/tags/v1\n"[..]),
            "the tag is named on stdin, with no destination ref"
        );
    }
}

#[test]
fn a_tag_the_remote_lacks_is_unknown_and_nothing_is_fetched() {
    let git = ScriptedGit::default();
    let database = one_database(&git, &[]);
    expect_tag_name(&git, "v9", prints(""));
    git.expect(
        &["ls-remote", "--tags", "--", "origin", "refs/tags/v9"],
        prints(&format!("{C1}\trefs/tags/v90\nno tab here\n")),
    );
    let result = remote(&git).database_at(&database, "v9");
    assert_eq!(refusal(result), RevisionRefusal::Unknown);
    git.assert_done();
}

#[test]
fn a_tag_offline_is_read_in_the_clone_without_the_network() {
    let git = ScriptedGit::default();
    let stored = items(1);
    let database = one_database(&git, &stored);
    let offline = repository(&git, RefSource::LastSync("origin".into()));
    expect_tag_name(&git, "release/1.0", prints(""));
    expect_commit_of(&git, "refs/tags/release/1.0", prints(&format!("{C2}\n")));
    expect_tree(&git, C2, &stored, STORE_JSON);
    git.expect(&["cat-file", "--batch"], Answer::Objects);
    let at = offline.database_at(&database, "release/1.0").unwrap();
    assert_eq!(at.commit(), C2);
    // A tag the clone lacks
    expect_tag_name(&git, "v9", prints(""));
    expect_commit_of(&git, "refs/tags/v9", Answer::Fails(""));
    assert_eq!(
        refusal(offline.database_at(&database, "v9")),
        RevisionRefusal::Unknown
    );
    git.assert_done();
}

#[test]
fn a_commit_whose_tree_holds_no_store_isnt_a_database() {
    let git = ScriptedGit::default();
    let database = one_database(&git, &[]);
    let offline = repository(&git, RefSource::LastSync("origin".into()));
    expect_tag_name(&git, "main-snapshot", prints(""));
    expect_commit_of(&git, "refs/tags/main-snapshot", prints(&format!("{C2}\n")));
    git.expect(&ls_tree(C2), tree(&[("items/README", C3)]));
    let result = offline.database_at(&database, "main-snapshot");
    assert_eq!(
        result.as_ref().unwrap_err().to_string(),
        "main-snapshot: its tree holds no sidedb store (store.json)"
    );
    assert_eq!(refusal(result), RevisionRefusal::NoStore);
    git.assert_done();
}

#[test]
fn a_revision_that_is_neither_an_id_nor_a_tag_name_is_refused() {
    let git = ScriptedGit::default();
    let database = one_database(&git, &[]);
    // Refused before git: empty, or longer than any tag sidedb reads
    for rev in [String::new(), "v".repeat(201)] {
        assert_eq!(
            refusal(remote(&git).database_at(&database, &rev)),
            RevisionRefusal::Malformed
        );
    }
    // Refused by git's own rule for ref names (option-like text reaches git only after `refs/tags/`, a valid name)
    for rev in ["v1^{tree}", "a b", "v1:x", "HEAD~1", "v..1"] {
        expect_tag_name(&git, rev, Answer::Fails(""));
        let result = remote(&git).database_at(&database, rev);
        assert_eq!(
            result.as_ref().unwrap_err().to_string(),
            format!("{rev}: neither a commit ID nor a valid tag name")
        );
        assert_eq!(refusal(result), RevisionRefusal::Malformed);
    }
    git.assert_done();
    // The longest accepted
    expect_tag_name(&git, &"v".repeat(200), Answer::Fails(""));
    let _ = remote(&git).database_at(&database, &"v".repeat(200));
    git.assert_done();
}

#[test]
fn a_git_that_fails_or_cant_start_fails_reading_at_a_revision() {
    let git = ScriptedGit::default();
    let database = one_database(&git, &[]);
    expect_tag_name(&git, "v1", Answer::Unstartable);
    assert!(matches!(
        remote(&git).database_at(&database, "v1"),
        Err(TransportError::Io(_))
    ));
    expect_commit_of(&git, C2, Answer::Unstartable);
    assert!(matches!(
        remote(&git).database_at(&database, C2),
        Err(TransportError::Io(_))
    ));
    expect_tag_name(&git, "v1", prints(""));
    git.expect(
        &["ls-remote", "--tags", "--", "origin", "refs/tags/v1"],
        Answer::Fails("fatal: unable to access"),
    );
    assert_eq!(
        remote(&git)
            .database_at(&database, "v1")
            .unwrap_err()
            .to_string(),
        "git ls-remote: fatal: unable to access"
    );
    expect_tag_name(&git, "v1", prints(""));
    git.expect(
        &["ls-remote", "--tags", "--", "origin", "refs/tags/v1"],
        prints(&format!("{C2}\trefs/tags/v1\n")),
    );
    git.expect(
        &[
            "fetch",
            "--no-tags",
            "--no-write-fetch-head",
            "--stdin",
            "--",
            "origin",
        ],
        Answer::Fails("fatal: couldn't find remote ref"),
    );
    assert_eq!(
        remote(&git)
            .database_at(&database, "v1")
            .unwrap_err()
            .to_string(),
        "git fetch: fatal: couldn't find remote ref"
    );
    expect_commit_of(&git, C2, prints(&format!("{C2}\n")));
    expect_is_ancestor(&git, C2, C1, prints(""));
    git.expect(&ls_tree(C2), Answer::Fails("fatal: not a tree object"));
    assert_eq!(
        remote(&git)
            .database_at(&database, C2)
            .unwrap_err()
            .to_string(),
        "git ls-tree: fatal: not a tree object"
    );
    git.assert_done();
}

#[test]
fn a_commit_id_is_four_to_sixty_four_hex_digits() {
    let cases = [
        ("abcd", true),
        ("ABCDEF0123", true),
        (C1, true),
        ("abc", false),
        ("v1.0", false),
        ("cafe-1", false),
        ("", false),
    ];
    for (rev, want) in cases {
        assert_eq!(is_commit_id(rev), want, "{rev}");
    }
    assert!(is_commit_id(&"a".repeat(64)));
    assert!(!is_commit_id(&"a".repeat(65)));
}

// The past state (design §4.5)

#[test]
fn a_past_state_holds_every_item_that_passes_a_syncs_checks() {
    let git = ScriptedGit::default();
    let mut stored = items(3);
    stored[1].1 = b"not loro".to_vec();
    let database = one_database(&git, &stored);
    git.expect(&["cat-file", "--batch"], Answer::Objects);
    let past = remote(&git).past_state(&database).unwrap();
    git.assert_done();
    assert_eq!((past.data_ref(), past.commit()), ("refs/app/data", C1));
    let mut want = vec![stored[0].0, stored[2].0];
    want.sort();
    let held: Vec<ItemId> = past.items().map(Item::id).collect();
    assert_eq!(held, want);
    assert_eq!(
        past.refused(),
        [RefusedItem {
            item: stored[1].0,
            reason: Refusal::Corrupt
        }]
    );
    let title = past.items().next().unwrap().field("title").cloned();
    assert!(matches!(title, Some(crate::Value::Scalar(_))));
}

#[test]
fn every_document_is_read_as_the_tree_holds_it_the_record_too_unchecked() {
    let git = ScriptedGit::default();
    let mut stored = items(2);
    stored[1].1 = b"not loro".to_vec();
    stored.push((ItemId::DATABASE, b"the record".to_vec()));
    let database = one_database(&git, &stored);
    let mut entries: Vec<(String, String)> = stored
        .iter()
        .map(|(id, bytes)| (super::super::path_of_item(*id), git.object(bytes)))
        .collect();
    entries.push(("items/README".into(), git.object(b"notes")));
    let entries: Vec<(&str, &str)> = entries
        .iter()
        .map(|(p, o)| (p.as_str(), o.as_str()))
        .collect();
    git.expect(&["ls-tree", "-r", "-z", C1, "--", "items"], tree(&entries));
    git.expect(&["cat-file", "--batch"], Answer::Objects);
    let mut documents = remote(&git).documents(&database).unwrap();
    git.assert_done();
    documents.sort();
    stored.sort();
    assert_eq!(documents, stored);
    // A store of a later format: nothing read
    let later = GitDatabase {
        store: StoreJson::parse(b"{\"format\":2}"),
        ..database
    };
    assert!(remote(&git).documents(&later).is_err());
    git.assert_done();
}

#[test]
fn an_empty_database_has_an_empty_past_state_and_a_later_format_none() {
    let git = ScriptedGit::default();
    let database = one_database(&git, &[]);
    let past = remote(&git).past_state(&database).unwrap();
    assert_eq!((past.items().count(), past.refused().len()), (0, 0));
    let later = GitDatabase {
        store: StoreJson::parse(b"{\"format\":2}"),
        ..database
    };
    assert!(matches!(
        remote(&git).past_state(&later),
        Err(Error::Transport(TransportError::UnsupportedStore {
            found: 2,
            ..
        }))
    ));
    // A blob the clone lacks fails it
    let missing = GitDatabase {
        items: vec![(ItemId::generate(), "0".repeat(40))],
        ..later
    };
    let missing = GitDatabase {
        store: StoreJson::parse(b"{}"),
        ..missing
    };
    git.expect(&["cat-file", "--batch"], Answer::Objects);
    assert!(matches!(
        remote(&git).past_state(&missing),
        Err(Error::Transport(TransportError::Git { .. }))
    ));
    git.assert_done();
}
