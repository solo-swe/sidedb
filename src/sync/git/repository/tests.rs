//! [`GitRepository`] against a scripted git ([`super::super::scripted`]). Real git is in `tests/git_*.rs`.

use std::fmt::Write as _;

use super::super::scripted::{Answer, ScriptedGit, prints, tree};
use super::*;
use crate::Change;
use crate::store::document_of;
use crate::sync::git::places::Place;

const C1: &str = "c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1";
const C2: &str = "c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2";
const C3: &str = "c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3";
/// `fnv1a("origin")`: where a sync with `origin` keeps its copies of the remote's refs.
const SYNCED: &str = "refs/sidedb/b9eae4fe785a14cf";
const FOR_EACH_REF: [&str; 4] = [
    "for-each-ref",
    "--format=%(objectname) %(refname)",
    "--",
    SYNCED,
];
const STORE_JSON: &str = "{\"format\":1,\"fan_out\":2,\"loro\":\"1.21.1\"}\n";

/// The databases a sync with `origin` left in the clone.
fn repository(git: &ScriptedGit) -> GitRepository {
    GitRepository {
        git: Box::new(git.clone()),
        remote: "origin".into(),
    }
}

/// The refs a sync with `origin` fetched: each a commit, and the ref as the remote names it.
fn expect_synced(git: &ScriptedGit, refs: &[(&str, &str)]) {
    let listing = refs
        .iter()
        .fold(String::new(), |mut listing, (commit, name)| {
            let name = name.strip_prefix("refs/").expect("a ref");
            let _ = writeln!(listing, "{commit} {SYNCED}/{name}");
            listing
        });
    git.expect(&FOR_EACH_REF, prints(&listing));
}

fn ls_tree(commit: &str) -> [&str; 5] {
    ["ls-tree", "-z", commit, "--", "store.json"]
}

/// `commit`'s tree holds `store_json` at its root, whose blob git has.
fn expect_store(git: &ScriptedGit, commit: &str, store_json: &str) {
    let blob = git.object(store_json.as_bytes());
    git.expect(&ls_tree(commit), tree(&[("store.json", &blob)]));
}

/// The one database at `refs/app/data`, at C1, as the last sync left it.
fn one_database(git: &ScriptedGit) -> GitDatabase {
    expect_synced(git, &[(C1, "refs/app/data")]);
    expect_store(git, C1, STORE_JSON);
    git.expect(&["cat-file", "--batch"], Answer::Objects);
    let mut found = repository(git).databases().unwrap();
    assert_eq!(found.len(), 1);
    found.pop().unwrap()
}

/// Items as sidedb writes them: each a task with a title, its document and ID, in ID order.
fn items(count: usize) -> Vec<(ItemId, Vec<u8>)> {
    (0..count)
        .map(|n| {
            let id = ItemId::generate();
            let title = format!("Task {n}");
            let doc = document_of(id, Change::create("task").set("title", title.as_str()));
            (id, doc.export(loro::ExportMode::snapshot()).unwrap())
        })
        .collect()
}

#[test]
fn a_clone_that_never_synced_has_no_copies() {
    let git = ScriptedGit::default();
    expect_synced(&git, &[]);
    assert_eq!(repository(&git).databases().unwrap(), []);
    git.assert_done();
}

#[test]
fn the_last_syncs_copies_are_listed_without_the_network_named_as_the_remote_names_them() {
    let git = ScriptedGit::default();
    git.expect(
        &FOR_EACH_REF,
        prints(&format!(
            "{C2}\t{SYNCED}/b/data\n{C2} {SYNCED}/b/data\n{C3} {SYNCED}/z/other\n{C1} {SYNCED}/a/data\n\
             {C3} refs/sidedb/0000000000000000/x\n"
        )),
    );
    // In the order of their names: one store.json naming every value, one naming none
    expect_store(&git, C1, STORE_JSON);
    expect_store(&git, C2, "{}");
    // A ref of another tree: no store.json at its root, so no database
    git.expect(&ls_tree(C3), prints(""));
    git.expect(&["cat-file", "--batch"], Answer::Objects);
    let found = repository(&git).databases().unwrap();
    git.assert_done();
    let summary: Vec<_> = found
        .iter()
        .map(|d| {
            (
                d.data_ref.as_str(),
                d.commit(),
                d.store.format,
                d.store.loro.as_deref(),
            )
        })
        .collect();
    assert_eq!(
        summary,
        [
            ("refs/a/data", C1, 1, Some("1.21.1")),
            ("refs/b/data", C2, 1, None)
        ]
    );
}

#[test]
fn a_git_that_fails_fails_the_listing_with_its_message() {
    let git = ScriptedGit::default();
    git.expect(&FOR_EACH_REF, Answer::Fails("fatal: not a git repository"));
    assert_eq!(
        repository(&git).databases().unwrap_err().to_string(),
        "git for-each-ref: fatal: not a git repository"
    );
    let git = ScriptedGit::default();
    expect_synced(&git, &[(C1, "refs/app/data")]);
    git.expect(&ls_tree(C1), Answer::Fails("fatal: not a tree object"));
    assert_eq!(
        repository(&git).databases().unwrap_err().to_string(),
        "git ls-tree: fatal: not a tree object"
    );
}

#[test]
fn the_copies_read_are_where_a_transport_syncing_with_the_remote_keeps_them() {
    let git = ScriptedGit::default();
    git.expect(&["check-ref-format", "refs/app/data"], prints(""));
    git.expect(
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        prints("/nonexistent/sidedb-unit\n"),
    );
    let transport = super::super::GitTransport::with_git(
        Box::new(git.clone()),
        "origin".into(),
        "refs/app/data".into(),
    )
    .unwrap();
    for (place, name) in [(Place::Ref, "app/data"), (Place::Branch, "heads/app/data")] {
        let tracking = &transport.places.at(place).tracking;
        assert_eq!(*tracking, format!("{SYNCED}/{name}"));
    }
}

#[test]
fn a_database_is_read_on_its_branch_once_it_has_one() {
    let git = ScriptedGit::default();
    let (data_ref, branch) = ("refs/sidedb/db/tasks", "refs/heads/sidedb/db/tasks");
    for (refs, commit) in [
        (vec![(C1, data_ref)], C1),
        (vec![(C2, branch)], C2),
        (vec![(C2, branch), (C1, data_ref)], C2),
    ] {
        expect_synced(&git, &refs);
        for (commit, _) in &refs {
            expect_store(&git, commit, STORE_JSON);
        }
        git.expect(&["cat-file", "--batch"], Answer::Objects);
        let found = repository(&git).database("tasks").unwrap().unwrap();
        assert_eq!(found.commit(), commit);
        git.assert_done();
    }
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
    assert_eq!(repo.remote, "origin");
    let list = |git: &ScriptedGit| {
        expect_synced(
            git,
            &[(C1, "refs/sidedb/db/notes"), (C2, "refs/sidedb/db/tasks")],
        );
        expect_store(git, C1, STORE_JSON);
        expect_store(git, C2, STORE_JSON);
        git.expect(&["cat-file", "--batch"], Answer::Objects);
    };
    list(&git);
    let tasks = repo.database("tasks").unwrap().unwrap();
    assert_eq!(
        (tasks.data_ref.as_str(), tasks.commit()),
        ("refs/sidedb/db/tasks", C2)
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
    assert_eq!(repo.remote, "backup");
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
        "--diff-merges=first-parent",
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
    let database = one_database(&git);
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
    out.extend(logged(C2, 1_800_000_001, "merge\n\n[skip ci]", &[]));
    out.extend(logged(
        C1,
        1_800_000_000,
        "first\n\nwith a body",
        &[path(a)],
    ));
    expect_log(&git, C1, 100, Answer::Prints(out));
    let commits = repository(&git).log(&database, 100, None).unwrap();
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
    let database = one_database(&git);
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
    let commits = repository(&git).log(&database, 100, None).unwrap();
    git.assert_done();
    let authors: Vec<_> = commits.into_iter().map(|c| c.author).collect();
    let want: Vec<_> = cases.into_iter().map(|(_, _, author)| author).collect();
    assert_eq!(authors, want);
}

#[test]
fn the_databases_own_record_is_never_logged_as_an_item() {
    // The record (design §3.6) is a document under the nil ID, synced beside the items: a commit that changed only it
    // changed no item
    let git = ScriptedGit::default();
    let database = one_database(&git);
    let a = ItemId::generate();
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
    let commits = repository(&git).log(&database, 100, None).unwrap();
    let items: Vec<Vec<ItemId>> = commits.iter().map(|c| c.items.clone()).collect();
    assert_eq!(items, [vec![a], vec![]]);
    git.assert_done();
}

#[test]
fn a_log_of_no_commits_is_empty_and_the_limit_goes_to_git() {
    // Without one, as many as git counts
    for (limit, asked) in [(0, 0), (1, 1), (100, 100), (usize::MAX, 2_147_483_647)] {
        let git = ScriptedGit::default();
        let database = one_database(&git);
        expect_log(&git, C1, asked, prints(""));
        assert_eq!(repository(&git).log(&database, limit, None).unwrap(), []);
        git.assert_done();
    }
}

#[test]
fn a_log_after_a_commit_starts_with_the_one_before_it() {
    let item = path(ItemId::generate());
    let entry = |id| logged(id, 1_800_000_000, "sync", std::slice::from_ref(&item));
    let cases = [
        // git's log from C2 starts with it, and one more than the limit is asked for to make up for it
        ([entry(C2), entry(C3)].concat(), vec![C3]),
        // Unless it changed no item: git leaves it out, and the one more is one too many
        ([entry(C3), entry(C1)].concat(), vec![C3]),
        (entry(C2), vec![]),
        (vec![], vec![]),
    ];
    for (out, want) in cases {
        let git = ScriptedGit::default();
        let database = one_database(&git);
        expect_commit_of(&git, C2, prints(&format!("{C2}\n")));
        expect_is_ancestor(&git, C2, C1, prints(""));
        expect_log(&git, C2, 2, Answer::Prints(out));
        let commits = repository(&git).log(&database, 1, Some(C2)).unwrap();
        let ids: Vec<&str> = commits.iter().map(|commit| commit.id.as_str()).collect();
        assert_eq!(ids, want);
        git.assert_done();
    }
}

#[test]
fn a_log_after_a_commit_outside_the_history_or_unknown_is_refused() {
    let git = ScriptedGit::default();
    let database = one_database(&git);
    expect_commit_of(&git, C2, prints(&format!("{C2}\n")));
    expect_is_ancestor(&git, C2, C1, Answer::Fails(""));
    let outside = repository(&git).log(&database, 1, Some(C2)).unwrap_err();
    assert_eq!(
        outside.to_string(),
        format!("{C2}: the revision isn't in refs/app/data's history")
    );
    expect_commit_of(&git, C3, Answer::Fails(""));
    let unknown = repository(&git).log(&database, 1, Some(C3)).unwrap_err();
    assert_eq!(unknown.to_string(), format!("{C3}: no such sync or tag"));
    // Neither is read
    git.assert_done();
}

#[test]
fn a_message_is_read_up_to_its_nul_whatever_it_holds() {
    let git = ScriptedGit::default();
    let database = one_database(&git);
    let id = ItemId::generate();
    // Bytes that look like the log's own: a raw entry's colon, a newline, an object ID; and text that isn't UTF-8
    let message = format!("\n:100644 x\n{C2}\u{1b}[31m");
    let mut out = logged(C1, 0, &message, &[path(id)]);
    out.extend(b"c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2\0-5\0\xff\0e\0m\n\0");
    expect_log(&git, C1, 10, Answer::Prints(out));
    let commits = repository(&git).log(&database, 10, None).unwrap();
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
        let database = one_database(&git);
        expect_log(&git, C1, 1, Answer::Prints(out.to_vec()));
        let error = repository(&git).log(&database, 1, None).unwrap_err();
        assert_eq!(
            error.to_string(),
            format!("git log: unreadable output: {why}")
        );
    }
    let git = ScriptedGit::default();
    let database = one_database(&git);
    expect_log(&git, C1, 1, Answer::Fails("fatal: bad object"));
    assert_eq!(
        repository(&git)
            .log(&database, 1, None)
            .unwrap_err()
            .to_string(),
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
        // Now at C3; at C1 another Loro wrote it
        expect_synced(&git, &[(C3, "refs/app/data")]);
        expect_store(&git, C3, STORE_JSON);
        git.expect(&["cat-file", "--batch"], Answer::Objects);
        let now = repository(&git).databases().unwrap().pop().unwrap();
        expect_commit_of(&git, rev, prints(&format!("{C1}\n")));
        expect_is_ancestor(&git, C1, C3, prints(""));
        expect_store(&git, C1, "{\"format\":1,\"fan_out\":2,\"loro\":\"1.20.0\"}");
        git.expect(&["cat-file", "--batch"], Answer::Objects);
        let then = repository(&git).database_at(&now, rev).unwrap();
        assert_eq!(
            (
                then.data_ref.as_str(),
                then.commit(),
                then.store.loro.as_deref()
            ),
            ("refs/app/data", C1, Some("1.20.0"))
        );
        git.assert_done();
    }
}

#[test]
fn a_commit_outside_the_history_or_unknown_is_refused() {
    let git = ScriptedGit::default();
    let database = one_database(&git);
    expect_commit_of(&git, C2, prints(&format!("{C2}\n")));
    expect_is_ancestor(&git, C2, C1, Answer::Fails(""));
    let result = repository(&git).database_at(&database, C2);
    assert_eq!(
        result.as_ref().unwrap_err().to_string(),
        format!("{C2}: the revision isn't in refs/app/data's history")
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
        let result = repository(&git).database_at(&database, "abcd");
        assert_eq!(
            result.as_ref().unwrap_err().to_string(),
            "abcd: no such sync or tag"
        );
        assert_eq!(refusal(result), RevisionRefusal::Unknown);
    }
    git.assert_done();
}

#[test]
fn a_git_that_fails_to_tell_ancestry_fails_with_its_message() {
    let git = ScriptedGit::default();
    let database = one_database(&git);
    expect_commit_of(&git, C2, prints(&format!("{C2}\n")));
    expect_is_ancestor(&git, C2, C1, Answer::Fails("fatal: not a valid commit"));
    expect_is_ancestor(&git, C2, C1, Answer::Fails("fatal: not a valid commit"));
    let error = repository(&git).database_at(&database, C2).unwrap_err();
    assert_eq!(
        error.to_string(),
        "git merge-base: fatal: not a valid commit"
    );
    git.assert_done();
}

#[test]
fn a_tag_offline_is_read_in_the_clone_without_the_network() {
    let git = ScriptedGit::default();
    let database = one_database(&git);
    let offline = repository(&git);
    expect_tag_name(&git, "release/1.0", prints(""));
    expect_commit_of(&git, "refs/tags/release/1.0", prints(&format!("{C2}\n")));
    expect_store(&git, C2, STORE_JSON);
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
    let database = one_database(&git);
    let offline = repository(&git);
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
    let database = one_database(&git);
    // Refused before git: empty, or longer than any tag sidedb reads
    for rev in [String::new(), "v".repeat(201)] {
        assert_eq!(
            refusal(repository(&git).database_at(&database, &rev)),
            RevisionRefusal::Malformed
        );
    }
    // Refused by git's own rule for ref names (option-like text reaches git only after `refs/tags/`, a valid name)
    for rev in ["v1^{tree}", "a b", "v1:x", "HEAD~1", "v..1"] {
        expect_tag_name(&git, rev, Answer::Fails(""));
        let result = repository(&git).database_at(&database, rev);
        assert_eq!(
            result.as_ref().unwrap_err().to_string(),
            format!("{rev}: neither a sync's ID nor a valid tag name")
        );
        assert_eq!(refusal(result), RevisionRefusal::Malformed);
    }
    git.assert_done();
    // The longest accepted
    expect_tag_name(&git, &"v".repeat(200), Answer::Fails(""));
    let _ = repository(&git).database_at(&database, &"v".repeat(200));
    git.assert_done();
}

#[test]
fn a_git_that_fails_or_cant_start_fails_reading_at_a_revision() {
    let git = ScriptedGit::default();
    let database = one_database(&git);
    expect_tag_name(&git, "v1", Answer::Unstartable);
    assert!(matches!(
        repository(&git).database_at(&database, "v1"),
        Err(TransportError::Io(_))
    ));
    expect_commit_of(&git, C2, Answer::Unstartable);
    assert!(matches!(
        repository(&git).database_at(&database, C2),
        Err(TransportError::Io(_))
    ));
    expect_commit_of(&git, C2, prints(&format!("{C2}\n")));
    expect_is_ancestor(&git, C2, C1, prints(""));
    git.expect(&ls_tree(C2), Answer::Fails("fatal: not a tree object"));
    assert_eq!(
        repository(&git)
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

#[test]
fn every_document_is_read_as_the_tree_holds_it_the_record_too_unchecked() {
    let git = ScriptedGit::default();
    let mut stored = items(2);
    stored[1].1 = b"not loro".to_vec();
    stored.push((ItemId::DATABASE, b"the record".to_vec()));
    let database = one_database(&git);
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
    let mut documents = repository(&git).documents(&database).unwrap();
    git.assert_done();
    documents.sort();
    stored.sort();
    assert_eq!(documents, stored);
    // A store of a later format: nothing read
    let later = GitDatabase {
        store: StoreJson::parse(b"{\"format\":2}"),
        ..database
    };
    assert!(repository(&git).documents(&later).is_err());
    git.assert_done();
}
