//! The command's own logic: its arguments, which database it reads, and what it says. Reading the refs is the
//! library's, unit-tested there against a scripted git; the binary on real git is in `tests/`.

use super::*;

fn remote() -> RefSource {
    RefSource::Remote("origin".into())
}

fn offline() -> RefSource {
    RefSource::LastSync("origin".into())
}

fn message(result: anyhow::Result<usize>) -> String {
    format!("{:#}", result.unwrap_err())
}

#[test]
fn without_db_the_only_database_is_read() {
    assert_eq!(choose(&["refs/app/data"], None, &remote()).unwrap(), 0);
}

#[test]
fn without_db_no_database_or_several_fail_saying_so() {
    assert_eq!(
        message(choose(&[], None, &remote())),
        "no database among the refs of origin"
    );
    assert_eq!(
        message(choose(&[], None, &offline())),
        "no database among the clone's copy of origin's refs, as its last sync left them (without --offline, the remote is read)"
    );
    assert_eq!(
        message(choose(&["refs/a/data", "refs/b/data"], None, &remote())),
        "the refs of origin hold several databases, refs/a/data, refs/b/data: name one with --db"
    );
}

#[test]
fn db_names_the_database_read() {
    let names = ["refs/a/data", "refs/b/data"];
    for (at, name) in names.iter().enumerate() {
        assert_eq!(choose(&names, Some(name), &remote()).unwrap(), at);
    }
}

#[test]
fn db_naming_a_ref_that_holds_none_fails_listing_those_that_do() {
    assert_eq!(
        message(choose(
            &["refs/a/data", "refs/b/data"],
            Some("refs/c/data"),
            &remote()
        )),
        "no database refs/c/data among the refs of origin: there are refs/a/data, refs/b/data"
    );
    // The ref's name exactly: no prefix, no short form
    assert!(choose(&["refs/a/data"], Some("a/data"), &remote()).is_err());
    assert!(choose(&["refs/a/data"], Some("refs/a"), &remote()).is_err());
    assert_eq!(
        message(choose(&[], Some("refs/c/data"), &remote())),
        "no database refs/c/data: no database among the refs of origin"
    );
}

#[test]
fn a_listing_line_is_the_name_and_its_items_or_that_it_is_deleted() {
    let cases = [
        (("tasks", false, 0, 0), "tasks\t0 items"),
        (("tasks", false, 1, 0), "tasks\t1 item"),
        (("notes", false, 1200, 4), "notes\t1200 items"),
        (
            ("tasks", true, 0, 25),
            "tasks\tdeleted\t25 items to restore",
        ),
        (("tasks", true, 0, 1), "tasks\tdeleted\t1 item to restore"),
    ];
    for ((name, deleted, held, restorable), want) in cases {
        assert_eq!(line(name, deleted, held, restorable), want);
    }
    assert_eq!(
        (items(0), items(1), items(2)),
        ("0 items".into(), "1 item".into(), "2 items".into())
    );
}

#[test]
fn the_database_commands_take_a_name_and_listdbs_may_include_deleted_ones() {
    let cli = Cli::try_parse_from(["sidedb", "listdbs"]).unwrap();
    assert_eq!(cli.folder, PathBuf::from("."));
    assert!(matches!(
        cli.command,
        Command::Listdbs {
            include_deleted: false
        }
    ));
    let cli =
        Cli::try_parse_from(["sidedb", "listdbs", "--include-deleted", "-C", "clone"]).unwrap();
    assert_eq!(cli.folder, PathBuf::from("clone"));
    assert!(matches!(
        cli.command,
        Command::Listdbs {
            include_deleted: true
        }
    ));
    let cli = Cli::try_parse_from(["sidedb", "deletedb", "tasks"]).unwrap();
    assert!(matches!(cli.command, Command::Deletedb { name } if name == "tasks"));
    let cli = Cli::try_parse_from(["sidedb", "restoredb", "tasks"]).unwrap();
    assert!(matches!(cli.command, Command::Restoredb { name } if name == "tasks"));
}

#[test]
fn the_arguments_parse_with_their_defaults() {
    let cli = Cli::try_parse_from(["sidedb", "export", "--json"]).unwrap();
    let Command::Export { refs, .. } = cli.command else {
        panic!("not an export");
    };
    assert_eq!(refs.source(), RefSource::Remote("origin".into()));

    let id: ItemId = "0190f0e0-1111-7000-8000-000000000001".parse().unwrap();
    let other: ItemId = "0190f0e0-1111-7000-8000-000000000002".parse().unwrap();
    let cli = Cli::try_parse_from([
        "sidedb",
        "export",
        "--json",
        "--db",
        "refs/app/data",
        &id.to_string(),
        &other.to_string(),
        "-C",
        "clone",
        "--remote",
        "upstream",
        "--offline",
    ])
    .unwrap();
    assert_eq!(cli.folder, PathBuf::from("clone"));
    let Command::Export {
        json,
        db,
        at,
        ids,
        refs,
    } = cli.command
    else {
        panic!("not an export");
    };
    assert_eq!(refs.source(), RefSource::LastSync("upstream".into()));
    assert!(json);
    assert_eq!(db.as_deref(), Some("refs/app/data"));
    assert_eq!(at, None);
    assert_eq!(ids, [id, other]);
}

#[test]
fn export_at_names_a_commit_or_a_tag() {
    for rev in ["c1c1c1c", "v1.0", "release/2"] {
        let cli = Cli::try_parse_from(["sidedb", "export", "--json", "--at", rev]).unwrap();
        let Command::Export { at, ids, .. } = cli.command else {
            panic!("not an export");
        };
        assert_eq!((at.as_deref(), ids.len()), (Some(rev), 0));
    }
}

#[test]
fn log_lists_a_hundred_commits_unless_told_otherwise() {
    let cli = Cli::try_parse_from(["sidedb", "log"]).unwrap();
    let Command::Log { db, limit, .. } = cli.command else {
        panic!("not a log");
    };
    assert_eq!((db, limit), (None, 100));
    let cli =
        Cli::try_parse_from(["sidedb", "log", "--db", "refs/a/data", "--limit", "3"]).unwrap();
    let Command::Log { db, limit, .. } = cli.command else {
        panic!("not a log");
    };
    assert_eq!((db.as_deref(), limit), (Some("refs/a/data"), 3));
}

#[test]
fn a_log_line_is_the_commit_its_time_author_items_and_subject() {
    let id = "c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1";
    let cases = [
        (
            (0, "Ada", "ada@example.com", 1, "sync"),
            format!("{id}\t1970-01-01 00:00:00 UTC\tAda <ada@example.com>\t1 item\tsync"),
        ),
        (
            // Only the first line of a message; the millisecond part dropped
            (1_781_609_045_999, "Ada", "a@b", 3, "sync\n\nbody"),
            format!("{id}\t2026-06-16 11:24:05 UTC\tAda <a@b>\t3 items\tsync"),
        ),
        (
            (0, "", "", 0, ""),
            format!("{id}\t1970-01-01 00:00:00 UTC\t <>\t0 items\t"),
        ),
        (
            // A remote's control characters can't reach the terminal as they are
            (0, "A\u{1b}[2J", "a\tb", 2, "x\u{7}\ry"),
            format!("{id}\t1970-01-01 00:00:00 UTC\tA\\u{{1b}}[2J <a\\tb>\t2 items\tx\\u{{7}}\\ry"),
        ),
    ];
    for ((time, author, email, items, message), want) in cases {
        assert_eq!(log_line(id, time, author, email, items, message), want);
    }
}

#[test]
fn a_time_reads_as_its_utc_date_and_time() {
    let cases = [
        (0, "1970-01-01 00:00:00 UTC"),
        (951_782_400_000, "2000-02-29 00:00:00 UTC"),
        (4_107_542_399_000, "2100-02-28 23:59:59 UTC"),
        (1_798_761_599_000, "2026-12-31 23:59:59 UTC"),
        (-1_000, "1969-12-31 23:59:59 UTC"),
        (-1, "1969-12-31 23:59:59 UTC"),
        (-62_135_596_800_000, "0001-01-01 00:00:00 UTC"),
    ];
    for (millis, want) in cases {
        assert_eq!(utc(millis), want, "{millis}");
    }
}

#[test]
fn wrong_arguments_are_refused() {
    let cases: [&[&str]; 17] = [
        &["sidedb"],
        &["sidedb", "deletedb"],
        &["sidedb", "restoredb"],
        &["sidedb", "deletedb", "a", "b"],
        // The shared refs are export's and log's: the database commands name a database, not a remote
        &["sidedb", "listdbs", "--remote", "origin"],
        &["sidedb", "deletedb", "tasks", "--offline"],
        &["sidedb", "listdbs", "--include-deleted", "yes"],
        &["sidedb", "export"],
        &["sidedb", "export", "--yaml"],
        &["sidedb", "export", "--json", "not-an-id"],
        &["sidedb", "export", "--json", "--db"],
        &["sidedb", "export", "--json", "--at"],
        &["sidedb", "import", "--json"],
        &["sidedb", "listdbs", "extra"],
        &["sidedb", "log", "--limit", "-1"],
        &["sidedb", "log", "--limit", "many"],
        &["sidedb", "log", "extra"],
    ];
    for args in cases {
        assert!(Cli::try_parse_from(args).is_err(), "{args:?}");
    }
}
