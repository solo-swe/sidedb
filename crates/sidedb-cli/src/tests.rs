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
fn a_listing_line_is_the_ref_items_format_and_loro() {
    let cases = [
        (
            ("refs/a/data", 0, 1, Some("1.21.1")),
            "refs/a/data\t0 items\tformat 1\tLoro 1.21.1",
        ),
        (
            ("refs/a/data", 1, 1, Some("1.21.1")),
            "refs/a/data\t1 item\tformat 1\tLoro 1.21.1",
        ),
        (
            ("refs/b", 1200, 2, None),
            "refs/b\t1200 items\tformat 2\tLoro unknown",
        ),
    ];
    for ((data_ref, items, format, loro), want) in cases {
        assert_eq!(listing(data_ref, items, format, loro), want);
    }
}

#[test]
fn the_arguments_parse_with_their_defaults() {
    let cli = Cli::try_parse_from(["sidedb", "listdbs"]).unwrap();
    assert_eq!(
        (cli.folder, cli.remote.as_str(), cli.offline),
        (PathBuf::from("."), "origin", false)
    );
    assert!(matches!(cli.command, Command::Listdbs));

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
    assert_eq!(
        (cli.folder, cli.remote.as_str(), cli.offline),
        (PathBuf::from("clone"), "upstream", true)
    );
    let Command::Export { json, db, at, ids } = cli.command else {
        panic!("not an export");
    };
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
    let Command::Log { db, limit } = cli.command else {
        panic!("not a log");
    };
    assert_eq!((db, limit), (None, 100));
    let cli =
        Cli::try_parse_from(["sidedb", "log", "--db", "refs/a/data", "--limit", "3"]).unwrap();
    let Command::Log { db, limit } = cli.command else {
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
    let cases: [&[&str]; 11] = [
        &["sidedb"],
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
