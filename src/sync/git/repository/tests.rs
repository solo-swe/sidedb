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
            git.expect(&args, clone(answer));
        }
        let error = remote(&git).databases().unwrap_err();
        assert_eq!(error.to_string(), message);
    }
}

fn clone(answer: &Answer) -> Answer {
    match answer {
        Answer::Prints(out) => Answer::Prints(out.clone()),
        Answer::Fails(err) => Answer::Fails(err),
        Answer::Unstartable => Answer::Unstartable,
        Answer::Objects => Answer::Objects,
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
