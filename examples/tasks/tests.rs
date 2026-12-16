//! The task manager's model and commands on a store in memory (`cargo test --example tasks`). The built binary, run
//! as a user runs it, is in `tests/example_tasks.rs`.

use super::*;
use model::{Date, Due, NewTask, TaskFilter, TaskUpdate};
use sidedb::{Change, Scalar};

fn store() -> Store {
    Store::in_memory(model::schema()).unwrap()
}

fn date(text: &str) -> Date {
    text.parse().unwrap()
}

fn add(store: &mut Store, title: &str) -> ItemId {
    model::add(
        store,
        NewTask {
            title: title.into(),
            ..NewTask::default()
        },
    )
    .unwrap()
}

fn titles(tasks: &[Task]) -> Vec<&str> {
    tasks.iter().map(|t| t.title.as_str()).collect()
}

fn lines(store: &mut Store, args: &[&str]) -> Vec<String> {
    let mut argv = vec!["tasks"];
    argv.extend(args);
    run(
        store,
        Path::new(REPO),
        Cli::try_parse_from(argv).unwrap().command,
    )
    .unwrap()
}

/// The repository a command runs for: only git commands read it, and no unit test runs git
const REPO: &str = ".";

fn fails(store: &mut Store, args: &[&str]) -> String {
    let mut argv = vec!["tasks"];
    argv.extend(args);
    format!(
        "{:#}",
        run(
            store,
            Path::new(REPO),
            Cli::try_parse_from(argv).unwrap().command
        )
        .unwrap_err()
    )
}

#[test]
fn dates_read_and_print_as_days_of_the_calendar() {
    for text in [
        "1970-01-01",
        "2000-02-29",
        "2024-12-31",
        "2026-03-01",
        "1969-12-31",
        "2400-02-29",
    ] {
        assert_eq!(date(text).to_string(), text);
    }
    assert_eq!(date("1970-01-02"), Date::of_millis(86_400_000));
    assert_eq!(Date::of_millis(-1).to_string(), "1969-12-31");
    assert_eq!(date("2026-12-31").plus_days(1).to_string(), "2027-01-01");
    assert_eq!(date("today"), Date::today());
    assert_eq!(date("tomorrow"), Date::today().plus_days(1));
    for (text, days) in [
        ("+0", 0),
        ("+3", 3),
        ("-2", -2),
        ("+99999", 99_999),
        ("-14", -14),
    ] {
        assert_eq!(date(text), Date::today().plus_days(days), "{text}");
    }
    for wrong in [
        "+",
        "-",
        "+x",
        "++1",
        "+-1",
        "+1d",
        "+100000",
        "+ 1",
        "",
        "x",
        "2026-1-01",
        "26-01-01",
        "2026-13-01",
        "2026-00-10",
        "2026-02-29",
        "2026-04-31",
        "2026-01-01-01",
        "２０２６-01-01",
    ] {
        assert!(wrong.parse::<Date>().is_err(), "{wrong:?}");
    }
}

#[test]
fn a_short_id_is_the_random_end_of_an_id_and_names_one_task() {
    let a: ItemId = "0190f0e0-1111-7000-8000-0000aaaa0001".parse().unwrap();
    let b: ItemId = "0190f0e0-2222-7000-8000-1111aaaa0001".parse().unwrap();
    let c: ItemId = "0190f0e0-3333-7000-8000-2222bbbb0002".parse().unwrap();
    assert_eq!(model::short_id(a), "aaaa0001");
    let ids = [a, b, c];
    assert_eq!(model::resolve_among(&ids, "bbbb0002").unwrap(), c);
    assert_eq!(model::resolve_among(&ids, " BBBB0002 ").unwrap(), c);
    assert_eq!(model::resolve_among(&ids, "1111aaaa0001").unwrap(), b);
    assert_eq!(model::resolve_among(&ids, &a.to_string()).unwrap(), a);
    let message = |text| format!("{:#}", model::resolve_among(&ids, text).unwrap_err());
    assert_eq!(
        message("aaaa0001"),
        "aaaa0001 names 2 tasks: give more of its ID"
    );
    assert_eq!(message("cccc0003"), "no task cccc0003");
    assert!(message("0001").contains("too short"));
}

#[test]
fn subtasks_open_are_derived_and_completions_are_events() {
    let mut store = store();
    let parent = add(&mut store, "Move house");
    let subs: Vec<ItemId> = ["Pack", "Rent a van", "Clean"]
        .iter()
        .map(|title| {
            model::add(
                &mut store,
                NewTask {
                    title: (*title).into(),
                    parent: Some(parent),
                    ..NewTask::default()
                },
            )
            .unwrap()
        })
        .collect();
    assert_eq!(model::open_subtasks(&store, parent).unwrap(), 3);
    model::complete(&mut store, subs[0], 1_765_843_200_000).unwrap();
    assert_eq!(model::open_subtasks(&store, parent).unwrap(), 2);
    model::remove(&mut store, subs[1]).unwrap();
    assert_eq!(model::open_subtasks(&store, parent).unwrap(), 1);
    assert_eq!(
        titles(&model::subtasks(&store, parent).unwrap()),
        ["Pack", "Clean"]
    );
    assert_eq!(model::get(&store, subs[2]).unwrap().parent, Some(parent));
    assert_eq!(
        model::completions(&store).unwrap(),
        [(subs[0], 1_765_843_200_000, "Pack".to_owned())]
    );
    model::restore(&mut store, subs[1]).unwrap();
    model::reopen(&mut store, subs[0]).unwrap();
    assert_eq!(model::open_subtasks(&store, parent).unwrap(), 3);
    assert_eq!(model::completions(&store).unwrap(), []);
    // A project derives nothing
    let project = model::add_project(&mut store, "Home", "#e44").unwrap();
    assert_eq!(store.derived(project).unwrap(), BTreeMap::new());
}

#[test]
fn lists_filter_by_project_label_priority_due_and_done_and_sort_by_due_then_priority() {
    let mut store = store();
    let home = model::add_project(&mut store, "Home", "#e44").unwrap();
    let today = Date::today();
    let mut add_task = |title: &str, project, priority, due: Option<Date>, labels: &[&str]| {
        model::add(
            &mut store,
            NewTask {
                title: title.into(),
                project,
                priority: Some(priority),
                due,
                labels: labels.iter().map(|l| (*l).to_owned()).collect(),
                ..NewTask::default()
            },
        )
        .unwrap()
    };
    add_task("Late", Some(home), 2, Some(today.plus_days(-2)), &["bills"]);
    add_task("Now", None, 1, Some(today), &["@errand", "errand", " "]);
    add_task("Soon low", Some(home), 4, Some(today.plus_days(3)), &[]);
    add_task("Soon high", None, 1, Some(today.plus_days(3)), &["bills"]);
    add_task("Someday", None, 3, None, &[]);
    let done = add_task("Done", Some(home), 1, Some(today), &[]);
    model::complete(&mut store, done, 0).unwrap();

    let list = |filter: TaskFilter| titles(&model::tasks(&store, &filter).unwrap()).join(", ");
    assert_eq!(
        list(TaskFilter::default()),
        "Late, Now, Soon high, Soon low, Someday"
    );
    assert_eq!(
        list(TaskFilter {
            done: true,
            ..TaskFilter::default()
        }),
        "Late, Now, Done, Soon high, Soon low, Someday"
    );
    assert_eq!(
        list(TaskFilter {
            project: Some(home),
            ..TaskFilter::default()
        }),
        "Late, Soon low"
    );
    assert_eq!(
        list(TaskFilter {
            inbox: true,
            ..TaskFilter::default()
        }),
        "Now, Soon high, Someday"
    );
    assert_eq!(
        list(TaskFilter {
            label: Some("bills".into()),
            ..TaskFilter::default()
        }),
        "Late, Soon high"
    );
    assert_eq!(
        list(TaskFilter {
            priority: Some(1),
            ..TaskFilter::default()
        }),
        "Now, Soon high"
    );
    assert_eq!(
        list(TaskFilter {
            due: Some(Due::Overdue),
            ..TaskFilter::default()
        }),
        "Late"
    );
    assert_eq!(
        list(TaskFilter {
            due: Some(Due::ByToday),
            ..TaskFilter::default()
        }),
        "Late, Now"
    );
    assert_eq!(
        list(TaskFilter {
            due: Some(Due::On(today)),
            ..TaskFilter::default()
        }),
        "Now"
    );
    assert_eq!(
        list(TaskFilter {
            due: Some(Due::Upcoming),
            ..TaskFilter::default()
        }),
        "Now, Soon high, Soon low"
    );
    // Labels are cleaned: no @, no blanks, each once
    let now = model::find(&store, "now").unwrap();
    assert_eq!(now[0].labels, ["errand"]);
    assert_eq!(
        model::labels(&store).unwrap(),
        BTreeMap::from([("bills".into(), 2), ("errand".into(), 1)])
    );
    assert_eq!(
        model::open_counts(&store).unwrap(),
        BTreeMap::from([(None, 3), (Some(home), 2)])
    );
}

#[test]
fn an_update_writes_what_it_names_and_leaves_the_rest() {
    let mut store = store();
    let home = model::add_project(&mut store, "Home", "#e44").unwrap();
    let id = model::add(
        &mut store,
        NewTask {
            title: "Paint".into(),
            project: Some(home),
            due: Some(date("2026-05-01")),
            labels: vec!["a".into(), "b".into()],
            ..NewTask::default()
        },
    )
    .unwrap();
    model::update(
        &mut store,
        id,
        TaskUpdate {
            title: Some(" Paint the fence ".into()),
            description: Some("White.".into()),
            priority: Some(2),
            add_labels: vec!["c".into(), "a".into()],
            remove_labels: vec!["@b".into()],
            ..TaskUpdate::default()
        },
    )
    .unwrap();
    let task = model::get(&store, id).unwrap();
    assert_eq!(
        (
            task.title.as_str(),
            task.description.as_str(),
            task.priority,
            task.labels.clone()
        ),
        (
            "Paint the fence",
            "White.",
            2,
            vec!["a".to_owned(), "c".to_owned()]
        )
    );
    assert_eq!(
        (task.project, task.due),
        (Some(home), Some(date("2026-05-01")))
    );
    model::update(
        &mut store,
        id,
        TaskUpdate {
            project: model::Edit::Clear,
            due: model::Edit::Clear,
            ..TaskUpdate::default()
        },
    )
    .unwrap();
    let task = model::get(&store, id).unwrap();
    assert_eq!((task.project, task.due), (None, None));
    // Loro folds a peer's consecutive commits of one message: the two updates may be one commit
    let messages: Vec<Option<String>> = store
        .history(id)
        .unwrap()
        .unwrap()
        .commits
        .into_iter()
        .map(|c| c.message)
        .collect();
    assert_eq!(messages.first(), Some(&Some("add".to_owned())));
    assert_eq!(messages.last(), Some(&Some("update".to_owned())));
}

#[test]
fn what_isnt_allowed_is_refused_saying_why() {
    let mut store = store();
    let id = add(&mut store, "T");
    let message = |result: anyhow::Result<()>| format!("{:#}", result.unwrap_err());
    assert_eq!(
        message(model::update(
            &mut store,
            id,
            TaskUpdate {
                priority: Some(5),
                ..TaskUpdate::default()
            }
        )),
        "priority 5 isn't one of 1 (highest) to 4"
    );
    assert_eq!(
        message(model::update(
            &mut store,
            id,
            TaskUpdate {
                title: Some("  ".into()),
                ..TaskUpdate::default()
            }
        )),
        "a task needs a title"
    );
    assert!(model::add(&mut store, NewTask::default()).is_err());
    assert!(
        model::add(
            &mut store,
            NewTask {
                title: "x".into(),
                priority: Some(0),
                ..NewTask::default()
            }
        )
        .is_err()
    );
    let missing: ItemId = "0190f0e0-1111-7000-8000-000000000001".parse().unwrap();
    assert!(
        model::add(
            &mut store,
            NewTask {
                title: "x".into(),
                parent: Some(missing),
                ..NewTask::default()
            }
        )
        .is_err()
    );
    for result in [
        model::complete(&mut store, missing, 0),
        model::reopen(&mut store, missing),
        model::remove(&mut store, missing),
        model::restore(&mut store, missing),
    ] {
        assert_eq!(message(result), format!("no task {missing}"));
    }
    model::add_project(&mut store, "Home", "#e44").unwrap();
    assert_eq!(
        format!(
            "{:#}",
            model::add_project(&mut store, "#home", "#000").unwrap_err()
        ),
        "there is a project \"home\" already"
    );
    assert!(model::add_project(&mut store, " ", "#000").is_err());
    assert_eq!(
        format!("{:#}", model::require_project(&store, "Work").unwrap_err()),
        "no project \"Work\": add it first (`project-add Work`)"
    );
    assert!(model::find(&store, "\"unclosed").is_err());
}

#[test]
fn the_commands_run_end_to_end_on_a_store() {
    let mut store = store();
    assert_eq!(lines(&mut store, &["list"]), ["no tasks"]);
    assert_eq!(lines(&mut store, &["labels"]), ["no labels"]);
    assert_eq!(lines(&mut store, &["log"]), ["nothing completed yet"]);
    assert_eq!(
        lines(&mut store, &["project-add", "Home", "--color", "#e44"]),
        ["added the project Home"]
    );
    let added = lines(
        &mut store,
        &[
            "add",
            "Pay rent",
            "-p",
            "home",
            "-P",
            "1",
            "-d",
            "2026-01-31",
            "-l",
            "bills",
        ],
    );
    let short = added[0].strip_prefix("added ").unwrap().to_owned();
    lines(
        &mut store,
        &[
            "add",
            "Receipts",
            "--parent",
            &short,
            "--description",
            "Two lines\nof text",
        ],
    );
    assert_eq!(
        lines(&mut store, &["list", "--project", "Home"]),
        [format!(
            "[ ] {short}  p1  2026-01-31  Pay rent  #Home  @bills"
        )]
    );
    assert_eq!(lines(&mut store, &["list", "--inbox"]).len(), 1);
    assert_eq!(
        lines(
            &mut store,
            &[
                "list",
                "--label",
                "@bills",
                "--due",
                "2026-01-31",
                "-P",
                "1"
            ]
        )
        .len(),
        1
    );
    assert_eq!(lines(&mut store, &["list", "--due", "overdue"]).len(), 1);
    assert_eq!(lines(&mut store, &["find", "rent"]).len(), 1);
    assert_eq!(lines(&mut store, &["find", "nothing"]), ["nothing found"]);

    let shown = lines(&mut store, &["show", &short]);
    assert_eq!(shown[0], "Pay rent");
    assert!(shown.contains(&"project   Home".to_owned()), "{shown:?}");
    assert!(shown.contains(&"subtasks, 1 open:".to_owned()), "{shown:?}");

    assert_eq!(
        lines(
            &mut store,
            &[
                "update",
                &short,
                "--due",
                "none",
                "--project",
                "none",
                "--add-label",
                "home"
            ]
        ),
        [format!("updated {short}")]
    );
    assert_eq!(
        lines(&mut store, &["complete", &short]),
        [format!("completed {short}")]
    );
    assert_eq!(lines(&mut store, &["list"]).len(), 1);
    assert_eq!(
        lines(&mut store, &["list", "--all"])
            .iter()
            .filter(|l| l.starts_with("[x] "))
            .count(),
        1
    );
    assert!(lines(&mut store, &["log"])[0].ends_with(&format!("{short}  Pay rent")));
    assert_eq!(
        lines(&mut store, &["reopen", &short]),
        [format!("reopened {short}")]
    );
    assert_eq!(
        lines(&mut store, &["remove", &short]),
        [format!("removed {short} (restore {short} brings it back)")]
    );
    assert!(
        lines(&mut store, &["show", &short])
            .iter()
            .any(|l| l.starts_with("removed"))
    );
    assert_eq!(
        lines(&mut store, &["restore", &short]),
        [format!("restored {short}")]
    );

    let history = lines(&mut store, &["history", &short]);
    assert!(history.iter().any(|l| l.contains("  add  ")), "{history:?}");
    assert!(
        history.iter().any(|l| l.contains("  restore  ")),
        "{history:?}"
    );
    assert_eq!(
        lines(&mut store, &["projects"]),
        ["Inbox  2", "Home  0  #e44"]
    );
    assert_eq!(lines(&mut store, &["labels"]), ["@bills  1", "@home  1"]);

    assert_eq!(fails(&mut store, &["show", "zzzzzzzz"]), "no task zzzzzzzz");
    assert!(fails(&mut store, &["list", "--project", "Work"]).starts_with("no project"));
    assert!(fails(&mut store, &["list", "--due", "someday"]).contains("no date"));
    assert!(fails(&mut store, &["update", &short, "--due", "2026-02-30"]).contains("no day"));
    assert!(fails(&mut store, &["add", "x", "--project", "Work"]).starts_with("no project"));
}

#[test]
fn two_stores_sync_through_a_folder_and_report_what_both_changed() {
    let folder = std::env::temp_dir().join(format!(
        "sidedb-example-tasks-{}",
        model::short_id(add(&mut store(), "x"))
    ));
    let path = folder.to_str().unwrap().to_owned();
    let (mut a, mut b) = (store(), store());
    let added = lines(&mut a, &["add", "Shared"]);
    let short = added[0].strip_prefix("added ").unwrap().to_owned();
    assert_eq!(
        lines(&mut a, &["sync", "--folder", &path]),
        ["pulled 0, pushed 1"]
    );
    assert_eq!(
        lines(&mut b, &["sync", "--folder", &path]),
        ["pulled 1, pushed 0"]
    );
    lines(&mut a, &["update", &short, "--title", "From a"]);
    lines(&mut b, &["update", &short, "--title", "From b"]);
    lines(&mut a, &["sync", "--folder", &path]);
    let report = lines(&mut b, &["sync", "--folder", &path]);
    assert_eq!(report[0], "pulled 1, pushed 1");
    assert!(
        report[1].starts_with(&format!(
            "both changed title of {short}: ours \"From b\", theirs \"From a\", kept"
        )),
        "{report:?}"
    );
    std::fs::remove_dir_all(folder).unwrap();
}

/// What a build before version 2 wrote: labels as typed.
fn add_as_typed(store: &mut Store, title: &str, labels: &[&str]) -> ItemId {
    store
        .put(
            Change::create(model::TASK)
                .set("title", title)
                .set("priority", 4)
                .set("done", false)
                .set(
                    "labels",
                    Scalar::List(labels.iter().map(|l| Scalar::from(*l)).collect()),
                ),
        )
        .unwrap()
}

fn labels_of(store: &Store, id: ItemId) -> Vec<String> {
    model::get(store, id).unwrap().labels
}

#[test]
fn a_task_an_older_build_wrote_migrates_to_lower_case_labels_and_lists_by_them() {
    let folder = std::env::temp_dir().join(format!(
        "sidedb-example-migrate-{}",
        model::short_id(add(&mut store(), "x"))
    ));
    let path = folder.to_str().unwrap().to_owned();
    let mut old = Store::in_memory(model::schema_at(0)).unwrap();
    let mixed = add_as_typed(&mut old, "Pay the bills", &["Bills", "bills", "Home"]);
    let lower = add_as_typed(&mut old, "Read", &["reading"]);
    let none = add_as_typed(&mut old, "Rest", &[]);
    assert_eq!(labels_of(&old, mixed), ["Bills", "bills", "Home"]);
    lines(&mut old, &["sync", "--folder", &path]);

    // The current build pulls them: each is migrated as the merge brings it
    let mut new = store();
    lines(&mut new, &["sync", "--folder", &path]);
    assert_eq!(labels_of(&new, mixed), ["bills", "home"]);
    assert_eq!(labels_of(&new, lower), ["reading"]);
    assert!(labels_of(&new, none).is_empty());
    for id in [mixed, lower, none] {
        assert_eq!(
            new.get(id).unwrap().unwrap().schema_version(),
            model::TASK_VERSION
        );
    }
    assert_eq!(
        lines(&mut new, &["labels"]),
        ["@bills  1", "@home  1", "@reading  1"]
    );
    let found = |store: &mut Store, label: &str| lines(store, &["list", "--label", label]).len();
    assert_eq!(
        found(&mut new, "Bills"),
        1,
        "a label is looked up as it's kept"
    );
    assert_eq!(found(&mut new, "@HOME"), 1);
    // What the current build writes is in lower case from the start
    let short = model::short_id(mixed);
    lines(
        &mut new,
        &[
            "update",
            &short,
            "--add-label",
            "Urgent",
            "--remove-label",
            "HOME",
        ],
    );
    assert_eq!(labels_of(&new, mixed), ["bills", "urgent"]);

    // The older build may still write a task at version 2: what it writes as typed is lowercased at the next merge
    lines(&mut new, &["sync", "--folder", &path]);
    lines(&mut old, &["sync", "--folder", &path]);
    assert_eq!(labels_of(&old, mixed), ["bills", "urgent"]);
    old.put(Change::update(mixed).set(
        "labels",
        Scalar::List(vec![Scalar::from("bills"), Scalar::from("Later")]),
    ))
    .unwrap();
    lines(&mut old, &["sync", "--folder", &path]);
    lines(&mut new, &["sync", "--folder", &path]);
    assert_eq!(labels_of(&new, mixed), ["bills", "later"]);
    std::fs::remove_dir_all(folder).unwrap();
}

#[test]
fn a_sync_report_names_what_was_refused_and_left_for_later() {
    let id: ItemId = "0190f0e0-1111-7000-8000-0000aaaa0001".parse().unwrap();
    let report = SyncReport {
        refused: vec![sidedb::RefusedItem {
            item: id,
            reason: sidedb::Refusal::Corrupt,
        }],
        deferred: vec![id, id],
        ..SyncReport::default()
    };
    assert_eq!(
        report_lines(&report),
        [
            "pulled 0, pushed 0",
            "refused aaaa0001: its document is corrupt",
            "2 left for the next sync"
        ]
    );
}

#[test]
fn a_value_in_a_report_reads_as_written() {
    let cases = [
        (Scalar::Null, "null"),
        (Scalar::Bool(true), "true"),
        (Scalar::Int(-3), "-3"),
        (Scalar::Float(1.5), "1.5"),
        (Scalar::from("Say \"hi\""), r#""Say \"hi\"""#),
        (Scalar::List(vec![]), "[]"),
        (
            Scalar::List(vec![Scalar::from("a"), Scalar::Int(2)]),
            r#"["a", 2]"#,
        ),
        (
            Scalar::Map(
                [
                    ("k".to_owned(), Scalar::from("v")),
                    ("n".to_owned(), Scalar::List(vec![Scalar::Null])),
                ]
                .into(),
            ),
            r#"{k: "v", n: [null]}"#,
        ),
    ];
    for (value, text) in cases {
        assert_eq!(shown(&value), text, "{value:?}");
    }
}

#[test]
fn a_commit_line_shows_when_who_why_and_how_much() {
    assert_eq!(
        commit_line(
            Some(1_765_843_261_000),
            CommitId {
                peer: 4660,
                counter: 7
            },
            Some("add"),
            3
        ),
        "2025-12-16 00:01:01  4660:7  add  (3 ops)"
    );
    assert_eq!(
        commit_line(
            None,
            CommitId {
                peer: 1,
                counter: 0
            },
            None,
            1
        ),
        format!("{}  1:0  -  (1 op)", "-".repeat(19))
    );
}

#[test]
fn undo_goes_back_one_commit_or_to_the_one_named() {
    let mut store = store();
    let added = lines(&mut store, &["add", "First title"]);
    let short = added[0].strip_prefix("added ").unwrap().to_owned();
    assert_eq!(
        fails(&mut store, &["undo", &short]),
        format!("nothing to undo: {short} has one commit")
    );
    let first = lines(&mut store, &["history", &short])[0]
        .split("  ")
        .nth(1)
        .unwrap()
        .to_owned();
    // Commands with other messages: two of one message in one second are one commit (Loro folds them)
    lines(&mut store, &["update", &short, "--title", "Second"]);
    lines(&mut store, &["complete", &short]);

    let undone = lines(&mut store, &["undo", &short]);
    assert!(
        undone[0].starts_with(&format!("{short} is back as it was after ")),
        "{undone:?}"
    );
    assert_eq!(lines(&mut store, &["show", &short])[0], "Second");
    assert_eq!(
        lines(&mut store, &["undo", &short, "--to", &first]),
        [format!("{short} is back as it was after {first}")]
    );
    assert!(lines(&mut store, &["show", &short])[0].starts_with("First title"));
    assert!(fails(&mut store, &["undo", &short, "--to", "1:999999"]).contains("has no commit"));
}

#[test]
fn a_revert_report_says_what_changed_and_what_was_left() {
    let id: ItemId = "0190f0e0-1111-7000-8000-0000aaaa0001".parse().unwrap();
    let mut report = RevertReport::default();
    report.changed = vec![id, id];
    report.deleted = vec![id];
    report.newer = vec![id];
    report.refused = vec![sidedb::RefusedItem {
        item: id,
        reason: sidedb::Refusal::WrongItem,
    }];
    assert_eq!(
        revert_lines(&report, "v1"),
        [
            "back to v1: 2 changed, 1 removed (created since), 0 as they were, 0 brought in",
            "left aaaa0001: a newer version of tasks wrote it",
            "refused aaaa0001: its document holds another item",
            "sync to share it"
        ]
    );
}

#[test]
fn the_arguments_parse_and_wrong_ones_are_refused() {
    let cli = Cli::try_parse_from(["tasks", "list"]).unwrap();
    assert_eq!((cli.repo, cli.sync), (PathBuf::from("."), false));
    let cli = Cli::try_parse_from(["tasks", "sync", "-C", "elsewhere"]).unwrap();
    assert_eq!(cli.repo, PathBuf::from("elsewhere"));
    let Command::Sync(sync) = cli.command else {
        panic!()
    };
    assert_eq!(
        (sync.remote.as_str(), sync.data_ref.as_str(), sync.folder),
        ("origin", "refs/tasks/data", None)
    );
    let cli = Cli::try_parse_from(["tasks", "add", "x", "--sync"]).unwrap();
    assert!(cli.sync);
    // A due date before today starts with a hyphen, and is a value, not a flag
    let cli = Cli::try_parse_from(["tasks", "add", "x", "--due", "-2"]).unwrap();
    let Command::Add(add) = cli.command else {
        panic!()
    };
    assert_eq!(add.due, Some(Date::today().plus_days(-2)));
    for args in [
        &["tasks", "list", "-d", "-1"][..],
        &["tasks", "update", "abcd", "--due", "-3"],
    ] {
        assert!(Cli::try_parse_from(args).is_ok(), "{args:?}");
    }
    for wrong in [
        &["tasks"][..],
        &["tasks", "add"],
        &["tasks", "add", "x", "--due", "soon"],
        &["tasks", "sync", "--folder", ".", "--remote", "x"],
        &["tasks", "sync", "--folder", ".", "--ref", "refs/x"],
        &["tasks", "list", "--sync", "--sync-folder", "."],
        &["tasks", "list", "--db", "x.sqlite"],
        &["tasks", "list", "--project", "a", "--inbox"],
    ] {
        assert!(Cli::try_parse_from(wrong).is_err(), "{wrong:?}");
    }
}
