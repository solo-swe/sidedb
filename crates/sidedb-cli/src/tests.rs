//! The command's own logic: its arguments, which database it reads, and what it says. Reading a database is the
//! library's, unit-tested there; the binary on real git is in `tests/`.

use super::*;

#[test]
fn without_db_the_only_database_is_read_and_none_or_several_fail_saying_so() {
    assert_eq!(only(&["tasks"]).unwrap(), "tasks");
    let message = |names: &[&str]| format!("{:#}", only(names).unwrap_err());
    assert_eq!(message(&[]), "no database in this repository");
    assert_eq!(
        message(&["notes", "tasks"]),
        "this repository has several databases, notes, tasks: name one with --db"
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
    let cli = Cli::try_parse_from(["sidedb", "setschema", "tasks", "change.json"]).unwrap();
    assert!(matches!(
        cli.command,
        Command::Setschema { name, file } if name == "tasks" && file == Path::new("change.json")
    ));
}

#[test]
fn the_arguments_parse_with_their_defaults() {
    let cli = Cli::try_parse_from(["sidedb", "export", "--json"]).unwrap();
    let Command::Export { db, at, ids, .. } = cli.command else {
        panic!("not an export");
    };
    assert_eq!((db, at, ids.len()), (None, None, 0));

    let id: ItemId = "0190f0e0-1111-7000-8000-000000000001".parse().unwrap();
    let other: ItemId = "0190f0e0-1111-7000-8000-000000000002".parse().unwrap();
    let cli = Cli::try_parse_from([
        "sidedb",
        "export",
        "--json",
        "--db",
        "tasks",
        &id.to_string(),
        &other.to_string(),
        "-C",
        "clone",
    ])
    .unwrap();
    assert_eq!(cli.folder, PathBuf::from("clone"));
    let Command::Export {
        json, db, at, ids, ..
    } = cli.command
    else {
        panic!("not an export");
    };
    assert!(json);
    assert_eq!(db.as_deref(), Some("tasks"));
    assert_eq!(at, None);
    assert_eq!(ids, [id, other]);
}

#[test]
fn export_prints_derived_data_when_asked_and_not_with_at() {
    let cli = Cli::try_parse_from(["sidedb", "export", "--json"]).unwrap();
    assert!(matches!(
        cli.command,
        Command::Export { derived: false, .. }
    ));
    let cli = Cli::try_parse_from(["sidedb", "export", "--json", "--derived"]).unwrap();
    assert!(matches!(cli.command, Command::Export { derived: true, .. }));
    assert!(
        Cli::try_parse_from(["sidedb", "export", "--json", "--derived", "--at", "v1"]).is_err()
    );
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
    let cli = Cli::try_parse_from(["sidedb", "log", "--db", "tasks", "--limit", "3"]).unwrap();
    let Command::Log { db, limit, .. } = cli.command else {
        panic!("not a log");
    };
    assert_eq!((db.as_deref(), limit), (Some("tasks"), 3));
}

#[test]
fn a_log_line_is_the_commit_its_time_author_items_and_subject() {
    let id = "c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1";
    let ada = Author::new("Ada");
    let cases = [
        (
            (0, Some(ada.clone().email("ada@example.com")), 1, "sync"),
            format!("{id}\t1970-01-01 00:00:00 UTC\tAda <ada@example.com>\t1 item\tsync"),
        ),
        (
            // Only the first line of a message; the millisecond part dropped
            (
                1_781_609_045_999,
                Some(ada.clone().email("a@b")),
                3,
                "sync\n\nbody",
            ),
            format!("{id}\t2026-06-16 11:24:05 UTC\tAda <a@b>\t3 items\tsync"),
        ),
        (
            // A name with no email (a name-only database)
            (0, Some(ada), 2, "sync"),
            format!("{id}\t1970-01-01 00:00:00 UTC\tAda\t2 items\tsync"),
        ),
        (
            // A sync from a clone with no git user
            (0, None, 0, ""),
            format!("{id}\t1970-01-01 00:00:00 UTC\tunknown\t0 items\t"),
        ),
        (
            // A remote's control characters can't reach the terminal as they are
            (
                0,
                Some(Author::new("A\u{1b}[2J").email("a\tb")),
                2,
                "x\u{7}\ry",
            ),
            format!("{id}\t1970-01-01 00:00:00 UTC\tA\\u{{1b}}[2J <a\\tb>\t2 items\tx\\u{{7}}\\ry"),
        ),
    ];
    for ((time, author, items, message), want) in cases {
        assert_eq!(log_line(id, time, author.as_ref(), items, message), want);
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
fn sync_takes_one_name_or_none() {
    let cli = Cli::try_parse_from(["sidedb", "sync"]).unwrap();
    assert!(matches!(cli.command, Command::Sync { name: None }));
    let cli = Cli::try_parse_from(["sidedb", "sync", "tasks", "-C", "clone"]).unwrap();
    assert!(matches!(cli.command, Command::Sync { name: Some(name) } if name == "tasks"));
}

#[test]
fn a_sync_line_says_what_came_in_and_went_out_and_what_is_left() {
    let id = || -> ItemId { "0190f0e0-1111-7000-8000-000000000001".parse().unwrap() };
    let mut report = SyncReport::default();
    assert_eq!(
        sync_line("tasks", &report),
        "synced tasks: 0 items in, 0 items out"
    );
    report.pulled = vec![id()];
    report.pushed = vec![id(), id()];
    assert_eq!(
        sync_line("tasks", &report),
        "synced tasks: 1 item in, 2 items out"
    );
    let write = sidedb::ConcurrentWrite {
        item: id(),
        field: "title".into(),
        ours: None,
        theirs: None,
        kept: None,
        our_commit: None,
        their_commit: None,
    };
    report.concurrent_writes = vec![write.clone()];
    report.deferred = vec![id(), id(), id()];
    assert_eq!(
        sync_line("tasks", &report),
        "synced tasks: 1 item in, 2 items out; 1 field written on both sides, one value kept; 3 items left for its next sync"
    );
    report.concurrent_writes = vec![write.clone(), write];
    report.deferred.clear();
    assert_eq!(
        sync_line("notes", &report),
        "synced notes: 1 item in, 2 items out; 2 fields written on both sides, one value kept"
    );
    assert_eq!(
        sync_warning("tasks", "git push: rejected"),
        "warning: tasks didn't sync: git push: rejected; it syncs again when due"
    );
}

#[test]
fn history_takes_an_items_id_and_a_database_when_the_clone_has_several() {
    let id = "0190f0e0-1111-7000-8000-000000000001";
    let cli = Cli::try_parse_from(["sidedb", "history", id]).unwrap();
    assert!(matches!(cli.command, Command::History { db: None, id: got } if got.to_string() == id));
    let cli = Cli::try_parse_from(["sidedb", "history", "--db", "tasks", id]).unwrap();
    assert!(matches!(cli.command, Command::History { db: Some(db), .. } if db == "tasks"));
}

/// A commit as `history_line` takes it, and the line it gives
type HistoryCase<'a> = (
    Option<i64>,
    Option<&'a Author>,
    Option<&'a [String]>,
    Option<&'a str>,
    &'a str,
);

#[test]
fn a_history_line_is_its_time_author_fields_and_subject() {
    let ada = Author::new("Ada").email("ada@example.com");
    let fields = ["status".to_owned(), "title".to_owned()];
    let cases: [HistoryCase; 6] = [
        (
            Some(1_765_843_200_000),
            Some(&ada),
            Some(&fields),
            Some("finish\nthe rest"),
            "2025-12-16 00:00:00 UTC\tAda <ada@example.com>\tstatus, title\tfinish",
        ),
        (None, None, None, None, "-\t-\t?\t"),
        (
            Some(0),
            None,
            Some(&[]),
            Some(""),
            "1970-01-01 00:00:00 UTC\t-\t-\t",
        ),
        // What a remote wrote can't drive the terminal
        (
            Some(0),
            Some(&Author::new("Eve\u{1b}[2J")),
            Some(&["x\ty".to_owned()]),
            Some("\u{7}bell"),
            "1970-01-01 00:00:00 UTC\tEve\\u{1b}[2J\tx\\ty\t\\u{7}bell",
        ),
        (
            Some(0),
            Some(&Author::new("Ada")),
            Some(&fields[..1]),
            Some("one line"),
            "1970-01-01 00:00:00 UTC\tAda\tstatus\tone line",
        ),
        (
            Some(-1),
            None,
            None,
            Some("x"),
            "1969-12-31 23:59:59 UTC\t-\t?\tx",
        ),
    ];
    for (time, author, changed, message, want) in cases {
        assert_eq!(history_line(time, author, changed, message), want);
    }
}

#[test]
fn wrong_arguments_are_refused() {
    let cases: [&[&str]; 32] = [
        &["sidedb", "history"],
        &["sidedb", "history", "not-an-id"],
        &["sidedb", "history", "--db"],
        &[
            "sidedb",
            "history",
            "0190f0e0-1111-7000-8000-000000000001",
            "0190f0e0-1111-7000-8000-000000000002",
        ],
        &["sidedb", "sync", "a", "b"],
        &["sidedb", "sync", "--remote", "origin"],
        &["sidedb"],
        &["sidedb", "setschema"],
        &["sidedb", "setschema", "tasks"],
        &["sidedb", "setschema", "tasks", "a.json", "b.json"],
        &["sidedb", "deletedb"],
        &["sidedb", "restoredb"],
        &["sidedb", "deletedb", "a", "b"],
        // Every command works on the clone, by a database's name: none takes a remote
        &["sidedb", "listdbs", "--remote", "origin"],
        &["sidedb", "deletedb", "tasks", "--offline"],
        &["sidedb", "export", "--json", "--remote", "origin"],
        &["sidedb", "export", "--json", "--offline"],
        &["sidedb", "log", "--offline"],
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
        &["sidedb", "status", "tasks"],
        &["sidedb", "status", "--db"],
        &["sidedb", "status", "--remote", "origin"],
    ];
    for args in cases {
        assert!(Cli::try_parse_from(args).is_err(), "{args:?}");
    }
}

#[test]
fn status_takes_a_database_or_none() {
    let cli = Cli::try_parse_from(["sidedb", "status"]).unwrap();
    assert!(matches!(cli.command, Command::Status { db: None }));
    let cli = Cli::try_parse_from(["sidedb", "status", "--db", "tasks"]).unwrap();
    assert!(matches!(cli.command, Command::Status { db: Some(db) } if db == "tasks"));
}

/// A database's syncing as `status_line` takes it, and the line it gives
type StatusCase<'a> = (
    SyncSchedule,
    Option<i64>,
    Option<(i64, &'a str, u32)>,
    Option<i64>,
    bool,
    &'a str,
);

#[test]
fn a_status_line_is_the_last_sync_a_failure_since_the_next_sync_and_waiting_writes() {
    const DAY: i64 = 86_400_000;
    let cases: [StatusCase; 8] = [
        // Never synced, a write waiting
        (
            SyncSchedule::WhenDue,
            None,
            None,
            Some(0),
            true,
            "tasks\tnever synced\tnext sync 1970-01-01 00:00:00 UTC\twrites not shared yet",
        ),
        // Synced, nothing waiting
        (
            SyncSchedule::WhenDue,
            Some(DAY),
            None,
            Some(DAY + 60_000),
            false,
            "tasks\tsynced 1970-01-02 00:00:00 UTC\tnext sync 1970-01-02 00:01:00 UTC",
        ),
        // Failing after a success: when, how many in a row, and what was said
        (
            SyncSchedule::WhenDue,
            Some(0),
            Some((DAY, "git push: rejected", 3)),
            Some(2 * DAY),
            true,
            "tasks\tsynced 1970-01-01 00:00:00 UTC\tfailed 1970-01-02 00:00:00 UTC (3 in a row): git push: rejected\t\
             next sync 1970-01-03 00:00:00 UTC\twrites not shared yet",
        ),
        // Failing with no success
        (
            SyncSchedule::WhenDue,
            None,
            Some((0, "offline", 1)),
            Some(DAY),
            false,
            "tasks\tnever synced\tfailed 1970-01-01 00:00:00 UTC (1 in a row): offline\tnext sync 1970-01-02 00:00:00 UTC",
        ),
        // git's stderr is a remote's text: its first line, escaped
        (
            SyncSchedule::WhenDue,
            None,
            Some((0, "fatal: \u{1b}[2Jgone\tnow\nhint: more", 2)),
            Some(0),
            false,
            "tasks\tnever synced\tfailed 1970-01-01 00:00:00 UTC (2 in a row): fatal: \\u{1b}[2Jgone\\tnow\t\
             next sync 1970-01-01 00:00:00 UTC",
        ),
        // Synced only when asked
        (
            SyncSchedule::WhenAsked,
            Some(0),
            None,
            None,
            true,
            "tasks\tsynced 1970-01-01 00:00:00 UTC\tsyncs when asked (sidedb sync)\twrites not shared yet",
        ),
        // Nothing to sync with
        (
            SyncSchedule::Never,
            None,
            None,
            None,
            false,
            "tasks\tnever synced\tcan't sync (sidedb sync says why)",
        ),
        // Due by the schedule with no time given
        (
            SyncSchedule::WhenDue,
            None,
            None,
            None,
            false,
            "tasks\tnever synced\tsyncs when due",
        ),
    ];
    for (schedule, success, failure, due, pending, want) in cases {
        assert_eq!(
            status_line("tasks", schedule, success, failure, due, pending),
            want
        );
    }
}
