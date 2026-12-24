use std::time::Duration;

use clap::Parser;

use super::parse;
use super::*;
use crate::{
    Direction, FieldType, InMemoryRepository, Items, KindSchema, Order, Scalar, Schema, SortKey,
};

fn command(args: &[&str]) -> Command {
    let mut line = vec!["sidedb"];
    line.extend_from_slice(args);
    Cli::try_parse_from(line).unwrap().command
}

fn refused<T: std::fmt::Debug>(result: Result<T>, want: &str) {
    match result {
        Err(Error::InvalidArgument(message)) => {
            assert!(message.contains(want), "{message:?} says {want:?}");
        }
        other => panic!("{other:?}: expected InvalidArgument saying {want:?}"),
    }
}

fn folder() -> PathBuf {
    let dir = std::env::temp_dir().join(format!("sidedb-cli-{}", ItemId::generate()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn durations_are_a_whole_number_of_a_unit() {
    let read = [
        ("0ms", 0),
        ("500ms", 500),
        ("30s", 30_000),
        ("5m", 300_000),
        ("2h", 7_200_000),
        ("1d", 86_400_000),
    ];
    for (text, millis) in read {
        assert_eq!(
            parse::duration(text).unwrap(),
            Duration::from_millis(millis),
            "{text}"
        );
    }
    for text in [
        "",
        "5",
        "m",
        "5x",
        "-5s",
        "1.5s",
        "5 s",
        "99999999999999999999s",
        "18446744073709551615d",
    ] {
        refused(parse::duration(text), "expected a duration");
    }
}

#[test]
fn times_are_milliseconds_or_a_utc_date_and_time() {
    let read = [
        ("0", 0),
        ("1797595200000", 1_797_595_200_000),
        ("2026-12-18", 1_797_552_000_000),
        ("2026-12-18Z", 1_797_552_000_000),
        ("2026-12-18T12:00", 1_797_595_200_000),
        ("2026-12-18T12:00Z", 1_797_595_200_000),
        ("2026-12-18T12:00:01Z", 1_797_595_201_000),
        ("2000-02-29", 951_782_400_000),
        ("1969-12-31T23:59:59", -1000),
        ("1600-03-01", -11_670_912_000_000),
    ];
    for (text, millis) in read {
        assert_eq!(parse::time(text).unwrap(), millis, "{text}");
    }
    let refused_times = [
        "",
        "yesterday",
        "2026-13-01",
        "2026-00-10",
        "2026-04-31",
        "2026-02-29",
        "1900-02-29",
        "2026-12-00",
        "2026-12-18T24:00",
        "2026-12-18T12:60",
        "2026-12-18T12:00:60",
        "2026-12-18T12",
        "2026-12-18T12:00:00:00",
        "2026-12-18-01",
        "26-12-18",
        "2026-1-18",
        "2026-12-18T1a:00",
        "2026-12-18+01:00",
        "99999999999999999999",
    ];
    for text in refused_times {
        refused(parse::time(text), "expected a time");
    }
    assert_eq!(
        parse::between("2026-12-18..2026-12-19").unwrap(),
        (1_797_552_000_000, 1_797_638_400_000)
    );
    refused(parse::between("2026-12-18"), "START..END");
    refused(parse::between("2026-12-18..later"), "expected a time");
}

#[test]
fn values_are_json_when_they_read_as_json_else_strings() {
    let cases = [
        ("open", Scalar::from("open")),
        ("3", Scalar::Int(3)),
        ("2.5", Scalar::Float(2.5)),
        ("true", Scalar::Bool(true)),
        ("null", Scalar::Null),
        ("\"3\"", Scalar::from("3")),
        (
            "[1,\"a\"]",
            Scalar::List(vec![Scalar::Int(1), Scalar::from("a")]),
        ),
        ("", Scalar::from("")),
        ("{oops", Scalar::from("{oops")),
    ];
    for (text, want) in cases {
        assert_eq!(parse::scalar(text), want, "{text}");
    }
    assert_eq!(
        parse::field_value("status=a=b").unwrap(),
        ("status".to_owned(), Scalar::from("a=b"))
    );
    refused(parse::field_value("status"), "FIELD=VALUE");
    refused(parse::field_value("=open"), "FIELD=VALUE");
    let lists = [
        ("s=a,b", vec![Scalar::from("a"), Scalar::from("b")]),
        ("s=1", vec![Scalar::Int(1)]),
        ("s=[\"a,b\",2]", vec![Scalar::from("a,b"), Scalar::Int(2)]),
        ("s=[oops,b", vec![Scalar::from("[oops"), Scalar::from("b")]),
    ];
    for (text, want) in lists {
        assert_eq!(
            parse::field_values(text).unwrap(),
            ("s".to_owned(), want),
            "{text}"
        );
    }
    refused(parse::field_values("s"), "FIELD=VALUE,VALUE");
}

#[test]
fn authors_orders_directions_and_ids_read_as_they_are_written() {
    let ada = crate::Author::new("Ada Lovelace").email("ada@example.com");
    assert_eq!(
        parse::author("Ada Lovelace <ada@example.com>").unwrap(),
        ada
    );
    assert_eq!(parse::author(" Ada ").unwrap(), crate::Author::new("Ada"));
    for text in [
        "",
        " ",
        "<ada@example.com>",
        "Ada <a@x",
        "Ada <a<b>",
        "Ada >",
    ] {
        refused(parse::author(text), "expected an author");
    }
    let orders = [
        ("id", Order::Id),
        ("created", Order::Creation),
        ("created:desc", Order::CreationNewestFirst),
        ("last-updated", Order::LastUpdate),
        ("last-updated:desc", Order::LastUpdateNewestFirst),
        ("title", Order::by(["title"])),
        (
            "ready:desc,rank,number:asc",
            Order::by([SortKey::descending("ready"), "rank".into(), "number".into()]),
        ),
        (
            "field:created:desc,field:id",
            Order::by([SortKey::descending("created"), "id".into()]),
        ),
    ];
    for (text, want) in orders {
        assert_eq!(parse::order(text).unwrap(), want);
    }
    for text in ["", "rank,", ",rank", ":desc", "field:"] {
        refused(parse::order(text), "expected an order");
    }
    let directions = [
        ("out", Direction::Outgoing),
        ("in", Direction::Incoming),
        ("both", Direction::Both),
    ];
    for (text, want) in directions {
        assert_eq!(parse::direction(text).unwrap(), want);
    }
    refused(parse::direction("up"), "expected a direction");
    refused(parse::item_id("x"), "an item's ID");
    refused(parse::link_id("x"), "a link's ID");
    refused(parse::count("-1", "a position"), "a position");
}

#[test]
fn an_items_operations_keep_the_order_they_were_given_in_across_flags() {
    let target = ItemId::generate();
    let link = crate::LinkId::generate();
    let Command::Item(ItemCommand::Create(args)) = command(&[
        "item",
        "create",
        "task",
        "--insert-text",
        "body@0=Hi",
        "--set",
        "status=open",
        "--delete-text",
        "body@1+1",
        "--set",
        "points=3",
        "--unset",
        "old",
        "--set-text",
        "note=a=b",
        "--push",
        "tags=x",
        "--increment",
        "votes=1.5",
        "--link",
        &format!("blocks={target}"),
        "--unlink",
        &link.to_string(),
        "--message",
        "made",
    ]) else {
        panic!("not item create");
    };
    assert_eq!(
        args.change
            .operations
            .iter()
            .map(|(op, _)| *op)
            .collect::<Vec<_>>(),
        [
            Operation::InsertText,
            Operation::Set,
            Operation::DeleteText,
            Operation::Set,
            Operation::Unset,
            Operation::SetText,
            Operation::Push,
            Operation::Increment,
            Operation::Link,
            Operation::Unlink,
        ]
    );
    let (kind, change) = <(Kind, Change)>::try_from(&args).unwrap();
    assert_eq!(kind, Kind::new("task"));
    let want = Change::new()
        .insert_text("body", 0, "Hi")
        .set("status", "open")
        .delete_text("body", 1, 1)
        .set("points", 3)
        .unset("old")
        .set_text("note", "a=b")
        .push("tags", "x")
        .increment("votes", 1.5)
        .link("blocks", target)
        .unlink(link)
        .message("made");
    // A link's own ID is drawn when it's added: the rest is the same
    let debug = |change: &Change| format!("{:?}", change.ops).replace(char::is_alphanumeric, "");
    assert_eq!(debug(&change), debug(&want));
    assert_eq!(change.message.as_deref(), Some("made"));
    assert_eq!(format!("{:?}", change.ops[0]), format!("{:?}", want.ops[0]));

    let mut update = ChangeArgs::default();
    clap::FromArgMatches::update_from_arg_matches(
        &mut update,
        &<ChangeArgs as clap::Args>::augment_args_for_update(clap::Command::new("t"))
            .try_get_matches_from(["t", "--unset", "a"])
            .unwrap(),
    )
    .unwrap();
    assert_eq!(update.operations, [(Operation::Unset, "a".to_owned())]);
    assert_eq!(update.message, None);
}

#[test]
fn an_operation_that_doesnt_read_as_its_flag_is_refused() {
    let cases = [
        (Operation::Set, "status", "FIELD=VALUE"),
        (Operation::Unset, "", "a field's name"),
        (Operation::SetText, "=text", "FIELD=TEXT"),
        (Operation::InsertText, "body=Hi", "FIELD@POSITION=TEXT"),
        (Operation::InsertText, "@0=Hi", "FIELD@POSITION=TEXT"),
        (Operation::InsertText, "body@x=Hi", "a position"),
        (Operation::DeleteText, "body@1", "FIELD@POSITION+LENGTH"),
        (Operation::DeleteText, "body", "FIELD@POSITION+LENGTH"),
        (Operation::DeleteText, "body@1+x", "a length"),
        (Operation::DeleteText, "body@x+1", "a position"),
        (Operation::Push, "tags", "FIELD=VALUE"),
        (Operation::Increment, "votes=x", "FIELD=NUMBER"),
        (Operation::Increment, "votes=inf", "FIELD=NUMBER"),
        (Operation::Link, "blocks", "RELATION=ID"),
        (Operation::Link, "blocks=x", "an item's ID"),
        (Operation::Unlink, "x", "a link's ID"),
    ];
    for (operation, text, want) in cases {
        let args = ChangeArgs {
            operations: vec![(operation, text.to_owned())],
            message: None,
        };
        refused(Change::try_from(&args), want);
    }
}

#[test]
fn the_global_flags_name_the_clone_and_its_author() {
    let cli = Cli::try_parse_from([
        "sidedb",
        "status",
        "--repo",
        "/clone",
        "--author",
        "Ada <ada@example.com>",
        "--json",
    ])
    .unwrap();
    assert!(cli.global.json);
    let options = RepositoryOptions::try_from(&cli.global).unwrap();
    assert_eq!(options.repo, PathBuf::from("/clone"));
    assert_eq!(
        options.author,
        Some(crate::Author::new("Ada").email("ada@example.com"))
    );
    let plain = Cli::try_parse_from(["sidedb", "status"]).unwrap();
    assert_eq!(
        RepositoryOptions::try_from(&plain.global).unwrap().author,
        None
    );
    let bad = Cli::try_parse_from(["sidedb", "status", "--author", "<x>"]).unwrap();
    refused(
        RepositoryOptions::try_from(&bad.global),
        "expected an author",
    );
}

#[test]
fn item_ids_and_item_count_take_item_lists_filters() {
    let filters = ["--kind", "task", "--eq", "status=open", "--limit", "5"];
    let want = format!("{:?}", Query::kind("task").eq("status", "open").limit(5));
    let Command::Item(ItemCommand::Ids(args)) =
        command(&[&["item", "ids"][..], &filters[..]].concat())
    else {
        panic!("not item ids");
    };
    assert_eq!(format!("{:?}", Query::try_from(&args).unwrap()), want);
    let count = |flags: &[&str]| {
        let Command::Item(ItemCommand::Count(args)) =
            command(&[&["item", "count"][..], &filters[..], flags].concat())
        else {
            panic!("not item count");
        };
        ItemCount::try_from(&args)
    };
    assert!(matches!(count(&[]), Ok(ItemCount::Listed(query)) if format!("{query:?}") == want));
    // By a field, the limit and the position are of its values
    let position = "value.labels.sui";
    let by_label = CountQuery::new(Query::kind("task").eq("status", "open"), "labels")
        .limit(5)
        .after(position.parse().unwrap());
    let want = format!("{by_label:?}");
    assert!(
        matches!(count(&["--by", "labels", "--after", position]), Ok(ItemCount::ByValue(query))
            if format!("{query:?}") == want)
    );
    refused(
        count(&["--by", "labels", "--after", "x"]),
        "expected a position",
    );
}

#[test]
fn an_item_list_goes_on_from_a_position_with_no_limit_unless_told() {
    let position = "created.5.01a29fad-95a6-762b-9f6d-9bec3ecf1b9b";
    let query = |flags: &[&str]| {
        let Command::Item(ItemCommand::List(args)) = command(&[&["item", "list"], flags].concat())
        else {
            panic!("not item list");
        };
        Query::try_from(&args)
    };
    for (flags, want) in [
        (&[][..], Query::all()),
        (&["--limit", "2"], Query::all().limit(2)),
        // Refused by the list, not made another one here
        (&["--limit", "0"], Query::all().limit(0)),
        (
            &["--kind", "task", "--order", "created", "--after", position],
            Query::kind("task")
                .order(crate::Order::Creation)
                .after(position.parse().unwrap()),
        ),
    ] {
        assert_eq!(format!("{:?}", query(flags).unwrap()), format!("{want:?}"));
    }
    refused(query(&["--after", "5"]), "expected a position");
}

#[test]
fn an_item_search_is_its_text_with_a_kind_a_limit_and_a_position_when_given() {
    let position = "search.00000000000000ff.20";
    let query = |flags: &[&str]| {
        let Command::Item(ItemCommand::Search(args)) =
            command(&[&["item", "search", "loro"], flags].concat())
        else {
            panic!("not item search");
        };
        SearchQuery::try_from(&args)
    };
    let loro = SearchQuery::new("loro");
    for (flags, want) in [
        (&[][..], loro.clone().limit(1_000)),
        (&["--limit", "2"], loro.clone().limit(2)),
        (&["--kind", "task"], loro.clone().kind("task")),
        (
            &["--after", position],
            loro.after(position.parse().unwrap()),
        ),
    ] {
        assert_eq!(format!("{:?}", query(flags).unwrap()), format!("{want:?}"));
    }
    refused(query(&["--after", "5"]), "expected a position");
}

#[test]
fn an_item_list_is_one_query_with_every_filter_given() {
    let Command::Item(ItemCommand::List(args)) = command(&[
        "item",
        "list",
        "--kind",
        "task",
        "--eq",
        "status=open",
        "--is-in",
        "sprint=S1,S2",
        "--empty",
        "labels",
        "--created-by",
        "ada",
        "--last-updated-by",
        "bob",
        "--created-between",
        "0..1000",
        "--last-updated-between",
        "2026-12-18..2026-12-19",
        "--order",
        "last-updated:desc",
        "--limit",
        "5",
        "--include-deleted",
    ]) else {
        panic!("not item list");
    };
    let want = Query::kind("task")
        .eq("status", "open")
        .is_in("sprint", [Scalar::from("S1"), Scalar::from("S2")])
        .empty("labels")
        .created_by("ada")
        .last_updated_by("bob")
        .created_between(0, 1000)
        .last_updated_between(1_797_552_000_000, 1_797_638_400_000)
        .order(Order::LastUpdateNewestFirst)
        .limit(5)
        .with_deleted();
    assert_eq!(
        format!("{:?}", Query::try_from(&args).unwrap()),
        format!("{want:?}")
    );
    assert_eq!(
        format!("{:?}", Query::try_from(&ItemListArgs::default()).unwrap()),
        format!("{:?}", Query::all())
    );
    let refusals = [
        (
            ItemListArgs {
                eq: vec!["x".into()],
                ..ItemListArgs::default()
            },
            "FIELD=VALUE",
        ),
        (
            ItemListArgs {
                is_in: vec!["x".into()],
                ..ItemListArgs::default()
            },
            "FIELD=VALUE,VALUE",
        ),
        (
            ItemListArgs {
                created_between: Some("x".into()),
                ..ItemListArgs::default()
            },
            "START..END",
        ),
        (
            ItemListArgs {
                last_updated_between: Some("1..x".into()),
                ..ItemListArgs::default()
            },
            "expected a time",
        ),
        (
            ItemListArgs {
                order: Some("x,".into()),
                ..ItemListArgs::default()
            },
            "expected an order",
        ),
    ];
    for (args, want) in refusals {
        refused(Query::try_from(&args), want);
    }
}

#[test]
fn each_item_subcommands_arguments_convert_into_what_its_method_takes() {
    let (id, other) = (ItemId::generate(), ItemId::generate());
    let (sid, other_text) = (id.to_string(), other.to_string());

    let Command::Item(ItemCommand::Show(args)) = command(&["item", "show", &sid, &other_text])
    else {
        panic!()
    };
    assert_eq!(Vec::<ItemId>::try_from(&args).unwrap(), [id, other]);
    let Command::Item(ItemCommand::Show(bad)) = command(&["item", "show", "x"]) else {
        panic!()
    };
    refused(Vec::<ItemId>::try_from(&bad), "an item's ID");

    let Command::Item(ItemCommand::Links(args)) = command(&[
        "item",
        "links",
        &sid,
        "--rel",
        "blocks",
        "--direction",
        "in",
    ]) else {
        panic!()
    };
    let links = LinkQuery::try_from(&args).unwrap();
    assert_eq!(
        (links.id, links.rel.as_deref(), links.direction),
        (id, Some("blocks"), Direction::Incoming)
    );
    let Command::Item(ItemCommand::Links(args)) = command(&["item", "links", &sid]) else {
        panic!()
    };
    assert_eq!(
        LinkQuery::try_from(&args).unwrap().direction,
        Direction::Both
    );
    let both = ItemLinksArgs {
        direction: "sideways".into(),
        ..args
    };
    refused(LinkQuery::try_from(&both), "expected a direction");

    let Command::Item(ItemCommand::Update(args)) =
        command(&["item", "update", &sid, "--set", "a=1", "--db", "tasks"])
    else {
        panic!()
    };
    assert_eq!(args.db.db.as_deref(), Some("tasks"));
    let (updated, change) = <(ItemId, Change)>::try_from(&args).unwrap();
    assert_eq!((updated, change.ops.len()), (id, 1));
    let Command::Item(ItemCommand::Update(bad)) = command(&["item", "update", "x"]) else {
        panic!()
    };
    refused(<(ItemId, Change)>::try_from(&bad), "an item's ID");
    let Command::Item(ItemCommand::Create(bad)) =
        command(&["item", "create", "task", "--set", "x"])
    else {
        panic!()
    };
    refused(<(Kind, Change)>::try_from(&bad), "FIELD=VALUE");

    let Command::Item(ItemCommand::Delete(args)) =
        command(&["item", "delete", &sid, "--message", "gone"])
    else {
        panic!()
    };
    assert_eq!(
        (
            Vec::<ItemId>::try_from(&args).unwrap(),
            args.message.as_deref()
        ),
        (vec![id], Some("gone"))
    );

    let Command::Item(ItemCommand::Trim(args)) = command(&["item", "trim", &sid]) else {
        panic!()
    };
    assert_eq!(ItemId::try_from(&args).unwrap(), id);

    let Command::Item(ItemCommand::Revert(args)) =
        command(&["item", "revert", &sid, "--to", "7:3"])
    else {
        panic!()
    };
    let (ids, to) = <(Vec<ItemId>, Revision)>::try_from(&args).unwrap();
    assert_eq!(
        (ids, to),
        (
            vec![id],
            Revision::Item(crate::ItemRevisionId {
                peer: 7,
                counter: 3
            })
        )
    );
    let Command::Item(ItemCommand::Revert(bad)) = command(&["item", "revert", &sid, "--to", "7:x"])
    else {
        panic!()
    };
    refused(<(Vec<ItemId>, Revision)>::try_from(&bad), "revision");
}

#[test]
fn an_items_history_and_a_log_are_whole_unless_a_limit_an_order_or_a_position_is_given() {
    let id = ItemId::generate();
    let sid = id.to_string();
    let history = |flags: &[&str]| {
        let line = [&["item", "history", &sid], flags].concat();
        let Command::Item(ItemCommand::History(args)) = command(&line) else {
            panic!()
        };
        <(ItemId, HistoryQuery)>::try_from(&args)
    };
    let (item, query) = history(&[]).unwrap();
    assert_eq!(item, id);
    assert_eq!(
        (query.newest_first, query.limit, query.after),
        (false, None, None)
    );
    let position = format!("history:desc.7.12.{sid}");
    let (_, query) = history(&["--newest-first", "--limit", "5", "--after", &position]).unwrap();
    assert_eq!(
        (query.newest_first, query.limit, query.after),
        (true, Some(5), Some(position.parse().unwrap()))
    );
    refused(history(&["--after", "x"]), "position");
    let Command::Item(ItemCommand::History(bad)) = command(&["item", "history", "x"]) else {
        panic!()
    };
    refused(<(ItemId, HistoryQuery)>::try_from(&bad), "ID");

    let log = |flags: &[&str]| {
        let Command::Log(args) = command(&[&["log"], flags].concat()) else {
            panic!()
        };
        LogQuery::try_from(&args)
    };
    let query = log(&[]).unwrap();
    assert_eq!((query.limit, query.after), (None, None));
    let position = format!("log.{}", "c1".repeat(20));
    let query = log(&["--limit", "5", "--after", &position]).unwrap();
    assert_eq!(
        (query.limit, query.after),
        (Some(5), Some(position.parse().unwrap()))
    );
    refused(log(&["--after", "log.main"]), "position");
}

#[test]
fn each_other_subcommands_arguments_convert_into_what_its_method_takes() {
    let Command::Db(DbCommand::Revert(args)) = command(&["db", "revert", "--to", "v1.0"]) else {
        panic!()
    };
    assert_eq!(
        Revision::try_from(&args).unwrap(),
        Revision::Database("v1.0".into())
    );

    let version = crate::VersionId::of(b"v");
    let Command::Schema(SchemaCommand::Show(args)) =
        command(&["schema", "show", "--version", version.as_str()])
    else {
        panic!()
    };
    assert_eq!(Option::<VersionId>::try_from(&args).unwrap(), Some(version));
    let Command::Schema(SchemaCommand::Show(bad)) = command(&["schema", "show", "--version", "x"])
    else {
        panic!()
    };
    refused(Option::<VersionId>::try_from(&bad), "not a schema version");

    let Command::Sync(args) = command(&["sync", "--if-due", "--message", "nightly"]) else {
        panic!()
    };
    let options = SyncOptions::from(&args);
    assert!(!options.now);
    assert_eq!(options.message.as_deref(), Some("nightly"));
    let Command::Sync(args) = command(&["sync"]) else {
        panic!()
    };
    let options = SyncOptions::from(&args);
    assert!(options.now && options.message.is_none());

    for line in [
        &["db", "list", "--include-deleted"][..],
        &["db", "show-default"],
        &["db", "clear-default"],
        &["db", "set-default", "tasks"],
        &["db", "delete"],
        &["db", "restore"],
        &["status", "--db", "tasks"],
        &["item", "search", "sign*"],
        &["item", "restore", "x"],
        &["item", "import", "-"],
        &["schema", "list", "--at", "abc"],
        &["schema", "update", "file.json"],
    ] {
        command(line);
    }
}

#[test]
fn settings_read_from_their_flags() {
    let Command::Db(DbCommand::Update(args)) = command(&[
        "db",
        "update",
        "--sync",
        "manual",
        "--sync-every",
        "5m",
        "--sync-after-write",
        "2s",
        "--backoff-cap",
        "1h",
        "--author-mode",
        "name-only",
    ]) else {
        panic!()
    };
    assert_eq!(
        Settings::try_from(&args).unwrap(),
        Settings::new()
            .sync(SyncMode::Manual)
            .sync_every(Duration::from_mins(5))
            .sync_after_write(Duration::from_secs(2))
            .backoff_cap(Duration::from_hours(1))
            .author_mode(AuthorMode::NameOnly)
    );
    let Command::Db(DbCommand::Update(args)) = command(&[
        "db",
        "update",
        "--sync",
        "scheduled",
        "--author-mode",
        "full",
    ]) else {
        panic!()
    };
    assert_eq!(
        Settings::try_from(&args).unwrap(),
        Settings::new()
            .sync(SyncMode::Scheduled)
            .author_mode(AuthorMode::Full)
    );
    let nothing = DbUpdateArgs {
        db: DbArgs::default(),
        sync: None,
        sync_every: None,
        sync_after_write: None,
        backoff_cap: None,
        author_mode: None,
    };
    assert_eq!(Settings::try_from(&nothing).unwrap(), Settings::new());
    let bad = |update: fn(&mut DbUpdateArgs)| {
        let mut args = nothing.clone();
        update(&mut args);
        Settings::try_from(&args)
    };
    refused(bad(|a| a.sync = Some("often".into())), "a sync mode");
    refused(
        bad(|a| a.author_mode = Some("none".into())),
        "an author mode",
    );
    refused(bad(|a| a.sync_every = Some("x".into())), "a duration");
    refused(bad(|a| a.sync_after_write = Some("x".into())), "a duration");
    refused(bad(|a| a.backoff_cap = Some("x".into())), "a duration");
}

#[test]
fn an_event_query_reads_from_its_flags() {
    let id = ItemId::generate();
    let Command::Event(EventCommand::Count(args)) = command(&[
        "event",
        "count",
        "--width",
        "1d",
        "--by-group",
        "--kind",
        "started",
        "--kind",
        "finished",
        "--item",
        &id.to_string(),
        "--actor",
        "ada",
        "--group",
        "S1",
        "--from",
        "0",
        "--until",
        "2026-12-18",
    ]) else {
        panic!()
    };
    let (query, width) = <(EventQuery, Width)>::try_from(&args).unwrap();
    let want = EventQuery::new()
        .kind("started")
        .kind("finished")
        .item(id)
        .actor("ada")
        .group("S1")
        .from(0)
        .until(1_797_552_000_000)
        .by_group();
    assert_eq!(format!("{query:?}"), format!("{want:?}"));
    assert_eq!(width.as_millis().get(), 86_400_000);
    let zero = EventCountArgs {
        width: "0s".into(),
        ..args.clone()
    };
    refused(<(EventQuery, Width)>::try_from(&zero), "");
    let bad_item = EventFilterArgs {
        item: Some("x".into()),
        ..EventFilterArgs::default()
    };
    refused(EventQuery::try_from(&bad_item), "an item's ID");
    let bad_from = EventFilterArgs {
        from: Some("x".into()),
        ..EventFilterArgs::default()
    };
    refused(EventQuery::try_from(&bad_from), "a time");
    let bad_until = EventFilterArgs {
        until: Some("x".into()),
        ..EventFilterArgs::default()
    };
    refused(EventQuery::try_from(&bad_until), "a time");
    let Command::Event(EventCommand::List(args)) = command(&["event", "list"]) else {
        panic!()
    };
    assert_eq!(
        format!("{:?}", EventQuery::try_from(&args).unwrap()),
        format!("{:?}", EventQuery::new())
    );
}

const CLASH: &str = "01a29fad-95a6-762b-9f6d-9bec3ecf1b9b.title.1:2+3:4";

#[test]
fn a_clash_list_is_a_query_with_every_filter_given() {
    let item = "01a29fad-95a6-762b-9f6d-9bec3ecf1b9b";
    let position = format!("clash.{item}.title");
    let query = |flags: &[&str]| {
        let Command::Clash(ClashCommand::List(args)) =
            command(&[&["clash", "list"], flags].concat())
        else {
            panic!("not clash list");
        };
        ClashQuery::try_from(&args)
    };
    for (flags, want) in [
        (&[][..], ClashQuery::new()),
        (
            &["--kind", "task", "--item", item, "--limit", "2"],
            ClashQuery::new()
                .kind("task")
                .item(item.parse().unwrap())
                .limit(2),
        ),
        (
            &["--after", &position],
            ClashQuery::new().after(position.parse().unwrap()),
        ),
    ] {
        assert_eq!(format!("{:?}", query(flags).unwrap()), format!("{want:?}"));
    }
    refused(query(&["--item", "x"]), "an item's ID");
    refused(query(&["--after", "x"]), "expected a position");
}

#[test]
fn a_clash_is_settled_with_a_value_or_unset_and_one_of_the_two() {
    let settled = |clash: &str, flags: &[&str]| {
        let Command::Clash(ClashCommand::Settle(args)) =
            command(&[&["clash", "settle", clash], flags].concat())
        else {
            panic!("not clash settle");
        };
        <(ClashId, Option<Scalar>)>::try_from(&args)
    };
    let id: ClashId = CLASH.parse().unwrap();
    for (flags, value) in [
        (&["--value", "Sign in"][..], Some(Scalar::from("Sign in"))),
        (&["--value", "3"], Some(Scalar::from(3))),
        (&["--value", "-3"], Some(Scalar::from(-3))),
        (&["--value", "null"], Some(Scalar::Null)),
        (&["--value", ""], Some(Scalar::from(""))),
        (&["--unset"], None),
    ] {
        assert_eq!(settled(CLASH, flags).unwrap(), (id.clone(), value));
    }
    refused(settled("title", &["--unset"]), "expected a clash's ID");
    for flags in [&[][..], &["--value", "a", "--unset"]] {
        let line = [&["sidedb", "clash", "settle", CLASH], flags].concat();
        assert!(Cli::try_parse_from(line).is_err(), "{flags:?}");
    }
    // Built by an application, not read from a command line
    for (value, unset) in [(None, false), (Some("a".to_owned()), true)] {
        let args = ClashSettleArgs {
            db: DbArgs::default(),
            clash: CLASH.to_owned(),
            value: SettledValueArgs { value, unset },
        };
        refused(
            <(ClashId, Option<Scalar>)>::try_from(&args),
            "one of the two",
        );
    }
}

#[test]
fn an_event_list_goes_on_from_a_position_with_no_limit_unless_told() {
    let position = "event:desc.5.01a29fad-95a6-762b-9f6d-9bec3ecf1b9b.2";
    let query = |flags: &[&str]| {
        let Command::Event(EventCommand::List(args)) =
            command(&[&["event", "list"], flags].concat())
        else {
            panic!("not event list");
        };
        EventQuery::try_from(&args)
    };
    for (flags, want) in [
        (&[][..], EventQuery::new()),
        (&["--limit", "2"], EventQuery::new().limit(2)),
        (
            &["--kind", "done", "--newest-first", "--after", position],
            EventQuery::new()
                .kind("done")
                .newest_first()
                .after(position.parse().unwrap()),
        ),
    ] {
        assert_eq!(format!("{:?}", query(flags).unwrap()), format!("{want:?}"));
    }
    refused(query(&["--after", "5"]), "expected a position");
    refused(query(&["--from", "soon"]), "a time");
}

#[test]
fn a_changes_query_reads_from_its_flags() {
    let cursor = crate::Cursor {
        replica: crate::ReplicaId::generate(),
        seq: 3,
    };
    let Command::Changes(args) = command(&[
        "changes",
        "--since",
        &cursor.to_string(),
        "--kind",
        "task",
        "--follow",
        "--timeout",
        "30s",
    ]) else {
        panic!()
    };
    assert_eq!(
        ChangesQuery::try_from(&args).unwrap(),
        ChangesQuery::new()
            .since(cursor)
            .kind("task")
            .follow()
            .timeout(Duration::from_secs(30))
    );
    let Command::Changes(args) = command(&["changes"]) else {
        panic!()
    };
    assert_eq!(ChangesQuery::try_from(&args).unwrap(), ChangesQuery::new());
    let bad = ChangesArgs {
        since: Some("x".into()),
        ..args.clone()
    };
    refused(ChangesQuery::try_from(&bad), "not a cursor");
    let bad = ChangesArgs {
        timeout: Some("x".into()),
        ..args
    };
    refused(ChangesQuery::try_from(&bad), "a duration");
}

#[test]
fn schema_files_and_import_files_are_read_from_their_paths() {
    let dir = folder();
    let schema = dir.join("schema.json");
    std::fs::write(
        &schema,
        r#"{"kinds": {"task": {"fields": {"title": "scalar"}}}}"#,
    )
    .unwrap();
    let Command::Db(DbCommand::Create(args)) = command(&[
        "db",
        "create",
        "tasks",
        "--schema",
        schema.to_str().unwrap(),
    ]) else {
        panic!()
    };
    let change = Option::<SchemaChange>::try_from(&args).unwrap().unwrap();
    let Command::Schema(SchemaCommand::Update(update)) =
        command(&["schema", "update", schema.to_str().unwrap()])
    else {
        panic!()
    };
    assert_eq!(SchemaChange::try_from(&update).unwrap(), change);
    let Command::Db(DbCommand::Create(none)) = command(&["db", "create", "tasks"]) else {
        panic!()
    };
    assert_eq!(Option::<SchemaChange>::try_from(&none).unwrap(), None);
    let missing = SchemaUpdateArgs {
        db: DbArgs::default(),
        file: dir.join("missing.json"),
    };
    assert!(matches!(
        SchemaChange::try_from(&missing),
        Err(Error::Io(_))
    ));
    std::fs::write(&schema, "{}").unwrap();
    assert!(matches!(
        SchemaChange::try_from(&update),
        Err(Error::MalformedSchema(_))
    ));

    let changes = dir.join("changes.jsonl");
    std::fs::write(&changes, "line\n").unwrap();
    let import = ItemImportArgs {
        db: DbArgs::default(),
        file: changes,
    };
    let mut read = String::new();
    import.open().unwrap().read_to_string(&mut read).unwrap();
    assert_eq!(read, "line\n");
    let stdin = ItemImportArgs {
        db: DbArgs::default(),
        file: PathBuf::from("-"),
    };
    assert!(stdin.open().is_ok());
    let gone = ItemImportArgs {
        db: DbArgs::default(),
        file: dir.join("gone"),
    };
    assert!(matches!(gone.open(), Err(Error::Io(_))));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_view_opens_the_database_named_or_the_default_at_a_revision_and_a_schema_version() {
    let repo = InMemoryRepository::new();
    let first =
        SchemaChange::first().kind("task", KindSchema::new().field("title", FieldType::Scalar));
    let db = repo.create_with("tasks").schema(&first).build().unwrap();
    let id = db
        .items()
        .create(&Kind::new("task"), &Change::new().set("title", "a"))
        .unwrap();
    db.sync_with(&SyncOptions::new().now()).unwrap();
    let synced = db.log(&LogQuery::new()).unwrap().entries.remove(0).id;
    db.items()
        .update(id, &Change::new().set("title", "b"))
        .unwrap();
    let v1 = db.schema().show(None).unwrap().version.unwrap();
    db.schema()
        .update(&SchemaChange::new(
            crate::Lens::new().rename_field("task", "title", "name"),
        ))
        .unwrap();
    drop(db);

    let Command::Item(ItemCommand::List(args)) = command(&["item", "list", "--db", "tasks"]) else {
        panic!()
    };
    let now = DatabaseView::try_from(&args.read)
        .unwrap()
        .open(&repo)
        .unwrap();
    let item = now.items().show(&[id]).unwrap().next().unwrap().unwrap();
    assert_eq!(
        item.field("name"),
        Some(&crate::Value::Scalar(Scalar::from("b")))
    );

    let Command::Item(ItemCommand::List(args)) = command(&[
        "item",
        "list",
        "--db",
        "tasks",
        "--at",
        &synced,
        "--schema-version",
        v1.as_str(),
    ]) else {
        panic!()
    };
    let view = DatabaseView::try_from(&args.read).unwrap();
    assert_eq!(view.at, Some(Revision::Database(synced.clone())));
    let past = view.open(&repo).unwrap();
    let item = past.items().show(&[id]).unwrap().next().unwrap().unwrap();
    assert_eq!(
        item.field("title"),
        Some(&crate::Value::Scalar(Scalar::from("a")))
    );
    assert!(matches!(
        past.items().update(id, &Change::new()),
        Err(Error::ReadOnly)
    ));

    repo.set_default("tasks").unwrap();
    let default = DatabaseView::from(&DbArgs::default()).open(&repo).unwrap();
    assert_eq!(default.show().unwrap().summary.name, "tasks");
    repo.clear_default().unwrap();
    assert!(matches!(
        DatabaseView::default().open(&repo),
        Err(Error::NoDefaultDatabase)
    ));

    let read = |at: Option<&str>, version: Option<&str>| ReadArgs {
        db: DbArgs::default(),
        at: at.map(str::to_owned),
        schema_version: version.map(str::to_owned),
    };
    refused(DatabaseView::try_from(&read(Some(""), None)), "a revision");
    refused(
        DatabaseView::try_from(&read(None, Some("x"))),
        "not a schema version",
    );
}
