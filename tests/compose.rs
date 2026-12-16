//! Push, pull and merge between replicas on separate machines through a git server (S10 in practice): three replica
//! containers and a git server, from `tests/compose/`. Run by `cargo make compose-test`, which starts the containers,
//! runs these one at a time and removes everything after; `cargo test` only builds them. Each case works on its own
//! data ref and its own stores, so the cases never share state.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::thread;

const NETWORK: &str = "sidedb-compose_default";

fn compose_file() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/compose/compose.yml")
}

fn docker(args: &[&str]) -> Output {
    Command::new("docker").args(args).output().unwrap()
}

fn compose(args: &[&str]) -> Output {
    let file = compose_file();
    let mut all = vec!["compose", "-f", file.to_str().unwrap()];
    all.extend_from_slice(args);
    docker(&all)
}

fn succeeded(output: &Output, what: &str) {
    assert!(
        output.status.success(),
        "{what}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Runs the replica program in a replica's container: its stdout, or its stderr when it fails
fn run(replica: &str, case: &str, args: &[&str]) -> Result<String, String> {
    let mut all = vec!["exec", "-T", replica, "replica", "--case", case];
    all.extend_from_slice(args);
    let output = compose(&all);
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
    } else {
        Err(String::from_utf8_lossy(&output.stderr).into_owned())
    }
}

fn ok(replica: &str, case: &str, args: &[&str]) -> String {
    run(replica, case, args).unwrap_or_else(|e| panic!("{replica} {args:?}: {e}"))
}

/// A sync's report: its counts by name, and the refusals as they were printed
#[derive(Debug, Default)]
struct SyncLines {
    counts: BTreeMap<String, usize>,
    refused: Vec<String>,
}

impl SyncLines {
    fn parse(out: &str) -> Self {
        let mut lines = Self::default();
        for line in out.lines() {
            match line.split_once(' ') {
                Some(("refused", rest)) => lines.refused.push(rest.to_owned()),
                Some((name, n)) => {
                    lines.counts.insert(name.to_owned(), n.parse().unwrap());
                }
                None => panic!("a sync line without a count: {line}"),
            }
        }
        lines
    }

    fn count(&self, name: &str) -> usize {
        self.counts[name]
    }

    fn quiet(&self) -> bool {
        self.count("pushed") == 0 && self.count("pulled") == 0 && self.count("deferred") == 0
    }
}

fn sync(replica: &str, case: &str) -> SyncLines {
    SyncLines::parse(&ok(replica, case, &["sync"]))
}

/// Syncs every replica in turn until a round where none has anything to push or pull; at most `rounds`
fn settle(case: &str, rounds: usize) {
    for _ in 0..rounds {
        let mut quiet = true;
        for replica in ["a", "b", "c"] {
            quiet &= sync(replica, case).quiet();
        }
        if quiet {
            return;
        }
    }
    panic!("{case}: still syncing after {rounds} rounds");
}

fn assert_converged(case: &str) -> String {
    let dump = ok("a", case, &["dump"]);
    for replica in ["b", "c"] {
        assert_eq!(
            ok(replica, case, &["dump"]),
            dump,
            "{case}: {replica} differs from a"
        );
    }
    dump
}

/// Runs git in the server's repository
fn server_git(args: &[&str]) -> String {
    let mut all = vec!["exec", "-T", "git", "git", "-C", "/srv/data.git"];
    all.extend_from_slice(args);
    let output = compose(&all);
    succeeded(&output, &format!("git {args:?} on the server"));
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

fn server_file(create: bool, name: &str) {
    let path = format!("/srv/{name}");
    let command = if create { "touch" } else { "rm" };
    succeeded(&compose(&["exec", "-T", "git", command, &path]), command);
}

fn data_ref(case: &str) -> String {
    format!("refs/sidedb-compose/{case}")
}

#[test]
#[ignore = "run by cargo make compose-test"]
fn simultaneous_pushes_from_three_replicas_all_converge() {
    let case = "simultaneous";
    let shared = ok("a", case, &["create", "todo"]);
    sync("a", case);
    sync("b", case);
    sync("c", case);
    for replica in ["a", "b", "c"] {
        ok(replica, case, &["create", replica]);
        ok(replica, case, &["set", &shared, "status", replica]);
    }
    // All three push at once: the server takes one, and the others meet a ref that moved
    let syncs: Vec<_> = ["a", "b", "c"]
        .into_iter()
        .map(|replica| thread::spawn(move || run(replica, case, &["sync"])))
        .collect();
    for handle in syncs {
        handle.join().unwrap().unwrap();
    }
    settle(case, 4);
    let dump = assert_converged(case);
    assert_eq!(dump.matches("\"kind\"").count(), 4, "{dump}");
}

#[test]
#[ignore = "run by cargo make compose-test"]
fn offline_edits_are_merged_when_the_replica_comes_back() {
    let case = "offline";
    let id = ok("a", case, &["create", "todo"]);
    sync("a", case);
    sync("b", case);
    sync("c", case);

    succeeded(
        &docker(&["network", "disconnect", NETWORK, "sidedb-compose-c"]),
        "disconnect",
    );
    ok("c", case, &["set", &id, "status", "offline"]);
    let offline = run("c", case, &["sync"]);
    ok("a", case, &["set", &id, "title", "online"]);
    sync("a", case);
    succeeded(
        &docker(&[
            "network",
            "connect",
            "--alias",
            "c",
            NETWORK,
            "sidedb-compose-c",
        ]),
        "connect",
    );
    assert!(offline.is_err(), "a sync without the network: {offline:?}");

    let back = sync("c", case);
    assert_eq!((back.count("pulled"), back.count("pushed")), (1, 1));
    settle(case, 3);
    assert_converged(case);
    assert_eq!(
        ok("b", case, &["get", &id, "status"]),
        "String(\"offline\")"
    );
    assert_eq!(ok("b", case, &["get", &id, "title"]), "String(\"online\")");
}

#[test]
#[ignore = "run by cargo make compose-test"]
fn a_remote_ref_deleted_or_rewound_is_merged_and_pushed_back() {
    let case = "rewritten";
    let id = ok("a", case, &["create", "todo"]);
    sync("a", case);
    sync("b", case);
    let first = server_git(&["rev-parse", &data_ref(case)]);

    server_git(&["update-ref", "-d", &data_ref(case)]);
    assert_eq!(
        sync("a", case).count("pushed"),
        1,
        "the deleted ref pushed back"
    );

    ok("b", case, &["set", &id, "status", "doing"]);
    sync("b", case);
    // Rewound to the first push: b's edit is gone from the remote, and a hasn't seen it
    server_git(&["update-ref", &data_ref(case), &first]);
    assert_eq!(sync("b", case).count("pushed"), 1, "b's edit pushed again");
    settle(case, 3);
    assert_converged(case);
    assert_eq!(ok("a", case, &["get", &id, "status"]), "String(\"doing\")");
}

#[test]
#[ignore = "run by cargo make compose-test"]
fn a_trim_past_a_replica_that_stayed_away_refuses_its_old_edit() {
    let case = "trim";
    let id = ok("a", case, &["create", "todo"]);
    ok("a", case, &["edits", &id, "50"]);
    sync("a", case);
    sync("c", case);
    ok("a", case, &["edits", &id, "50"]);
    sync("a", case);
    // c stays away, editing what it pulled
    ok("c", case, &["set", &id, "status", "blocked"]);

    ok("a", case, &["set", &id, "status", "trimmed"]);
    let trim = SyncLines::parse(&ok("a", case, &["sync", "--no-ttl", "--trim", &id]));
    assert_eq!((trim.count("trimmed"), trim.count("dropped")), (1, 1));
    let pushed = server_git(&["rev-parse", &data_ref(case)]);

    let back = sync("c", case);
    assert_eq!(back.refused, [format!("{id} TooFarBehind")]);
    assert_eq!(back.count("pushed"), 0);
    // Nothing lost: c keeps its edit, the remote keeps a's
    assert_eq!(
        ok("c", case, &["get", &id, "status"]),
        "String(\"blocked\")"
    );
    assert_eq!(server_git(&["rev-parse", &data_ref(case)]), pushed);
}

#[test]
#[ignore = "run by cargo make compose-test"]
fn a_push_the_server_refuses_fails_the_sync_and_the_next_one_pushes() {
    let case = "refused";
    let id = ok("a", case, &["create", "todo"]);
    server_file(true, "refuse");
    let refused = run("a", case, &["sync"]);
    server_file(false, "refuse");
    let error = refused.expect_err("a sync the server refused");
    assert!(error.contains("refused"), "{error}");
    assert_eq!(
        sync("b", case).count("pulled"),
        0,
        "nothing reached the remote"
    );

    assert_eq!(sync("a", case).count("pushed"), 1);
    assert_eq!(sync("b", case).count("pulled"), 1);
    assert_eq!(ok("b", case, &["get", &id, "status"]), "String(\"todo\")");
}

#[test]
#[ignore = "run by cargo make compose-test"]
fn the_server_going_down_during_a_push_is_recovered_by_the_next_sync() {
    let case = "down";
    let id = ok("a", case, &["create", "todo"]);
    sync("a", case);
    sync("b", case);
    let before = server_git(&["rev-parse", &data_ref(case)]);
    ok("a", case, &["set", &id, "status", "doing"]);

    server_file(true, "die");
    let down = run("a", case, &["sync"]);
    // The hook stopped the server: wait for its container to stop, then start it and wait until it serves
    succeeded(
        &docker(&["wait", "sidedb-compose-git"]),
        "waiting for the server to stop",
    );
    succeeded(
        &compose(&["up", "-d", "--wait", "git"]),
        "starting the server again",
    );
    assert!(down.is_err(), "a sync whose server went down: {down:?}");
    assert_eq!(
        server_git(&["rev-parse", &data_ref(case)]),
        before,
        "the ref didn't move"
    );

    assert_eq!(sync("a", case).count("pushed"), 1);
    settle(case, 3);
    assert_converged(case);
    assert_eq!(ok("b", case, &["get", &id, "status"]), "String(\"doing\")");
}

/// Runs the replica program at an application version (the versions case's schemas)
fn at(replica: &str, case: &str, version: u32, args: &[&str]) -> Result<String, String> {
    let version = version.to_string();
    let mut all = vec!["--schema-version", &version];
    all.extend_from_slice(args);
    run(replica, case, &all)
}

fn ok_at(replica: &str, case: &str, version: u32, args: &[&str]) -> String {
    at(replica, case, version, args)
        .unwrap_or_else(|e| panic!("{replica} at {version} {args:?}: {e}"))
}

/// `settle`, each replica at its version
fn settle_at(case: &str, versions: [(&str, u32); 3], rounds: usize) {
    for _ in 0..rounds {
        let mut quiet = true;
        for (replica, version) in versions {
            quiet &= SyncLines::parse(&ok_at(replica, case, version, &["sync"])).quiet();
        }
        if quiet {
            return;
        }
    }
    panic!("{case}: still syncing after {rounds} rounds");
}

#[test]
#[ignore = "run by cargo make compose-test"]
fn replicas_at_three_versions_converge_and_each_reads_and_writes_at_its_own() {
    let case = "versions";
    // All three at version 1, sharing a task owned by ada
    let id = ok_at("a", case, 1, &["create", "todo"]);
    ok_at("a", case, 1, &["set", &id, "owner", "ada"]);
    for replica in ["a", "b", "c"] {
        ok_at(replica, case, 1, &["sync"]);
    }

    // b and c run version 2, which calls the owner the assignee: their sync carries it to the database. Meanwhile a,
    // still at 1 and not synced, reassigns the task, and b edits it too
    ok_at("b", case, 2, &["sync"]);
    ok_at("c", case, 2, &["sync"]);
    ok_at("a", case, 1, &["set", &id, "owner", "bob"]);
    ok_at("b", case, 2, &["set", &id, "title", "from b"]);
    let renamed = [("a", 1), ("b", 2), ("c", 2)];
    settle_at(case, renamed, 4);
    assert_converged(case);
    for replica in ["a", "b", "c"] {
        assert_eq!(
            ok_at(replica, case, 2, &["get", &id, "assignee"]),
            "String(\"bob\")",
            "{replica}"
        );
        assert_eq!(
            ok_at(replica, case, 1, &["get", &id, "owner"]),
            "String(\"bob\")",
            "{replica}"
        );
    }
    assert_eq!(
        ok_at("c", case, 2, &["get", &id, "title"]),
        "String(\"from b\")"
    );
    // And the other way: b's write by the new name, a's read by the old
    ok_at("b", case, 2, &["set", &id, "assignee", "cy"]);
    settle_at(case, renamed, 4);
    assert_eq!(
        ok_at("a", case, 1, &["get", &id, "owner"]),
        "String(\"cy\")"
    );

    // b and c run version 3, where the assignee is a list: not an addition, and a goes on writing
    ok_at("b", case, 3, &["sync"]);
    ok_at("c", case, 3, &["sync"]);
    let listed = [("a", 1), ("b", 3), ("c", 3)];
    settle_at(case, listed, 4);
    assert_eq!(
        ok_at("c", case, 3, &["get", &id, "assignees"]),
        "[String(\"cy\")]"
    );
    // c adds an assignee; a, at version 1, reads the first
    ok_at("c", case, 3, &["push", &id, "assignees", "dee"]);
    settle_at(case, listed, 4);
    assert_eq!(
        ok_at("b", case, 3, &["get", &id, "assignees"]),
        "[String(\"cy\"), String(\"dee\")]"
    );
    assert_eq!(
        ok_at("a", case, 1, &["get", &id, "owner"]),
        "String(\"cy\")"
    );
    // a reassigns it: version 3 reads that owner alone
    ok_at("a", case, 1, &["set", &id, "owner", "eve"]);
    settle_at(case, listed, 4);
    let dump = assert_converged(case);
    assert!(dump.contains("\"schema_version\":\""), "{dump}");
    for replica in ["a", "b", "c"] {
        assert_eq!(
            ok_at(replica, case, 3, &["get", &id, "assignees"]),
            "[String(\"eve\")]",
            "{replica}"
        );
        assert_eq!(
            ok_at(replica, case, 2, &["get", &id, "assignee"]),
            "String(\"eve\")",
            "{replica}"
        );
    }
}
