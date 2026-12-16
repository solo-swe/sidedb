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
    let Command::Export { json, db, ids } = cli.command else {
        panic!("not an export");
    };
    assert!(json);
    assert_eq!(db.as_deref(), Some("refs/app/data"));
    assert_eq!(ids, [id, other]);
}

#[test]
fn wrong_arguments_are_refused() {
    let cases: [&[&str]; 7] = [
        &["sidedb"],
        &["sidedb", "export"],
        &["sidedb", "export", "--yaml"],
        &["sidedb", "export", "--json", "not-an-id"],
        &["sidedb", "export", "--json", "--db"],
        &["sidedb", "import", "--json"],
        &["sidedb", "listdbs", "extra"],
    ];
    for args in cases {
        assert!(Cli::try_parse_from(args).is_err(), "{args:?}");
    }
}
