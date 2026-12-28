//! The task manager's model and commands on databases in memory (`cargo test --example tasks`): an
//! `InMemoryRepository`, and its replicas for the syncs. The built binary, run as a user runs it on git, is in
//! `tests/example_tasks.rs`.

use super::*;
use model::{Date, Due, NewTask, TaskFilter, TaskUpdate};
use sidedb::{Change, Kind, Scalar, Settings, SyncMode};
use sidedb::{InMemoryRepository, Repository};

/// The tasks of `repo`, made there, at the example's schema version. They sync only when a test says `sync`, so what
/// each command pulls and pushes is the test's to say.
fn tasks_of(repo: &InMemoryRepository) -> Database {
    let db = repo.create(model::NAME).unwrap();
    db.update(&Settings::new().sync(SyncMode::Manual)).unwrap();
    model::at_own_version(&db).unwrap()
}

/// A repository in memory, kept while its tasks are used, and its tasks.
fn store() -> (InMemoryRepository, Database) {
    let repo = InMemoryRepository::new();
    let db = tasks_of(&repo);
    (repo, db)
}

fn date(text: &str) -> Date {
    text.parse().unwrap()
}

fn add(db: &Database, title: &str) -> ItemId {
    model::add(
        db,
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

#[test]
fn recent_reads_every_task_once_a_page_at_a_time() {
    let (_repo, db) = store();
    let page = |limit, after| run(&db, Command::Recent(PageArgs { limit, after })).unwrap();
    assert_eq!(page(2, None), ["no tasks"]);
    let ids: Vec<ItemId> = ["A", "B", "C"].map(|title| add(&db, title)).into();
    model::complete(&db, ids[0], 1_000).unwrap();

    let first = page(2, None);
    assert_eq!(first.len(), 3, "{first:?}");
    let next = first[2].strip_prefix("more: recent --after ").unwrap();
    let last = page(2, Some(next.parse().unwrap()));
    assert_eq!(last.len(), 1, "{last:?}");
    // Each once, a done one too; which comes first is the clock's to say
    let read = [&first[..2], &last[..]].concat().join("\n");
    for id in ids {
        assert_eq!(read.matches(&model::short_id(id)).count(), 1, "{read}");
    }
}

#[test]
fn the_log_is_read_newest_first_a_page_at_a_time() {
    let (_repo, db) = store();
    for (title, day) in [("A", 1), ("B", 3), ("C", 2)] {
        let id = add(&db, title);
        model::complete(&db, id, day * 86_400_000).unwrap();
    }
    let first = lines(&db, &["log", "--limit", "2"]);
    assert_eq!(first.len(), 3, "{first:?}");
    assert!(first[0].starts_with("1970-01-04") && first[0].ends_with("  B"));
    assert!(first[1].starts_with("1970-01-03") && first[1].ends_with("  C"));
    let next = first[2].strip_prefix("more: log --after ").unwrap();
    let last = lines(&db, &["log", "--after", next]);
    assert_eq!(last.len(), 1, "{last:?}");
    assert!(last[0].ends_with("  A"));
}

#[test]
fn find_reads_the_matches_best_first_a_page_at_a_time() {
    let (_repo, db) = store();
    for title in ["Pay the bill and post it", "Pay", "Pay rent"] {
        add(&db, title);
    }
    assert_eq!(lines(&db, &["find", "absent"]), ["nothing found"]);
    let first = lines(&db, &["find", "pay", "OR", "absent", "--limit", "2"]);
    assert_eq!(first.len(), 3, "{first:?}");
    assert!(first[0].ends_with("  Pay") && first[1].ends_with("  Pay rent"));
    let next = first[2]
        .strip_prefix("more: find 'pay OR absent' --after ")
        .unwrap();
    let last = lines(&db, &["find", "pay OR absent", "--after", next]);
    assert_eq!(last.len(), 1, "{last:?}");
    assert!(last[0].ends_with("  Pay the bill and post it"));
    // Another search's position
    fails(&db, &["find", "rent", "--after", next]);
}

#[test]
fn a_history_is_read_oldest_first_a_page_at_a_time() {
    let (_repo, db) = store();
    let short = model::short_id(add(&db, "First"));
    lines(&db, &["update", &short, "--title", "Second"]);
    lines(&db, &["complete", &short]);
    let whole = lines(&db, &["history", &short]);
    assert_eq!(whole.len(), 3, "{whole:?}");
    let first = lines(&db, &["history", &short, "--limit", "2"]);
    assert_eq!(first[..2], whole[..2]);
    let next = first[2]
        .strip_prefix(&format!("more: history {short} --after "))
        .unwrap();
    let last = lines(&db, &["history", &short, "--after", next]);
    assert_eq!(last, whole[2..]);
    // Another task's position
    let other = model::short_id(add(&db, "Other"));
    fails(&db, &["history", &other, "--after", next]);
}

fn lines(db: &Database, args: &[&str]) -> Vec<String> {
    let mut argv = vec!["tasks"];
    argv.extend(args);
    run(db, Cli::try_parse_from(argv).unwrap().command).unwrap()
}

fn fails(db: &Database, args: &[&str]) -> String {
    let mut argv = vec!["tasks"];
    argv.extend(args);
    format!(
        "{:#}",
        run(db, Cli::try_parse_from(argv).unwrap().command).unwrap_err()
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
    let (_repo, store) = store();
    let parent = add(&store, "Move house");
    let subs: Vec<ItemId> = ["Pack", "Rent a van", "Clean"]
        .iter()
        .map(|title| {
            model::add(
                &store,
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
    model::complete(&store, subs[0], 1_765_843_200_000).unwrap();
    assert_eq!(model::open_subtasks(&store, parent).unwrap(), 2);
    model::remove(&store, subs[1]).unwrap();
    assert_eq!(model::open_subtasks(&store, parent).unwrap(), 1);
    assert_eq!(
        titles(&model::subtasks(&store, parent).unwrap()),
        ["Pack", "Clean"]
    );
    assert_eq!(model::get(&store, subs[2]).unwrap().parent, Some(parent));
    assert_eq!(
        model::completions(&store, 10, None).unwrap(),
        (vec![(subs[0], 1_765_843_200_000, "Pack".to_owned())], None)
    );
    model::restore(&store, subs[1]).unwrap();
    model::reopen(&store, subs[0]).unwrap();
    assert_eq!(model::open_subtasks(&store, parent).unwrap(), 3);
    assert_eq!(
        model::completions(&store, 10, None).unwrap(),
        (vec![], None)
    );
    // A project derives nothing
    let project = model::add_project(&store, "Home", "#e44").unwrap();
    let item = model::item(&store, project).unwrap().unwrap();
    assert_eq!(item.derived_fields().count(), 0);
}

#[test]
fn lists_filter_by_project_label_priority_due_and_done_and_sort_by_due_then_priority() {
    let (_repo, store) = store();
    let home = model::add_project(&store, "Home", "#e44").unwrap();
    let today = Date::today();
    let add_task = |title: &str, project, priority, due: Option<Date>, labels: &[&str]| {
        model::add(
            &store,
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
    model::complete(&store, done, 0).unwrap();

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
    let (now, _) = model::find(&store, "now", 10, None).unwrap();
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
    let (_repo, store) = store();
    let home = model::add_project(&store, "Home", "#e44").unwrap();
    let id = model::add(
        &store,
        NewTask {
            title: "Paint".into(),
            project: Some(home),
            due: Some(date("2026-05-01")),
            labels: vec!["a".into(), "b".into()],
            ..NewTask::default()
        },
    )
    .unwrap();
    let read = model::get(&store, id).unwrap();
    model::update(
        &store,
        id,
        &read.version,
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
        &store,
        id,
        &task.version,
        TaskUpdate {
            project: model::Edit::Clear,
            due: model::Edit::Clear,
            ..TaskUpdate::default()
        },
    )
    .unwrap();
    let task = model::get(&store, id).unwrap();
    assert_eq!((task.project, task.due), (None, None));
    // Loro folds a peer's consecutive changes of one message: the two updates may be one revision
    let messages: Vec<Option<String>> = store
        .items()
        .history(id, &HistoryQuery::new())
        .unwrap()
        .revisions
        .into_iter()
        .map(|c| c.message)
        .collect();
    assert_eq!(messages.first(), Some(&Some("add".to_owned())));
    assert_eq!(messages.last(), Some(&Some("update".to_owned())));
}

#[test]
fn what_isnt_allowed_is_refused_saying_why() {
    let (_repo, store) = store();
    let id = add(&store, "T");
    let read = model::get(&store, id).unwrap();
    let message = |result: anyhow::Result<()>| format!("{:#}", result.unwrap_err());
    assert_eq!(
        message(model::update(
            &store,
            id,
            &read.version,
            TaskUpdate {
                priority: Some(5),
                ..TaskUpdate::default()
            }
        )),
        "priority 5 isn't one of 1 (highest) to 4"
    );
    assert_eq!(
        message(model::update(
            &store,
            id,
            &read.version,
            TaskUpdate {
                title: Some("  ".into()),
                ..TaskUpdate::default()
            }
        )),
        "a task needs a title"
    );
    assert!(model::add(&store, NewTask::default()).is_err());
    assert!(
        model::add(
            &store,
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
            &store,
            NewTask {
                title: "x".into(),
                parent: Some(missing),
                ..NewTask::default()
            }
        )
        .is_err()
    );
    for result in [
        model::complete(&store, missing, 0),
        model::reopen(&store, missing),
        model::remove(&store, missing),
        model::restore(&store, missing),
    ] {
        assert_eq!(message(result), format!("no task {missing}"));
    }
    model::add_project(&store, "Home", "#e44").unwrap();
    assert_eq!(
        format!(
            "{:#}",
            model::add_project(&store, "#home", "#000").unwrap_err()
        ),
        "there is a project \"home\" already"
    );
    assert!(model::add_project(&store, " ", "#000").is_err());
    assert_eq!(
        format!("{:#}", model::require_project(&store, "Work").unwrap_err()),
        "no project \"Work\": add it first (`project-add Work`)"
    );
    assert!(model::find(&store, "\"unclosed", 10, None).is_err());
}

#[test]
fn the_commands_run_end_to_end_on_a_store() {
    let (_repo, store) = store();
    assert_eq!(lines(&store, &["list"]), ["no tasks"]);
    assert_eq!(lines(&store, &["labels"]), ["no labels"]);
    assert_eq!(lines(&store, &["log"]), ["nothing completed yet"]);
    assert_eq!(
        lines(&store, &["project-add", "Home", "--color", "#e44"]),
        ["added the project Home"]
    );
    let added = lines(
        &store,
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
        &store,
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
        lines(&store, &["list", "--project", "Home"]),
        [format!(
            "[ ] {short}  p1  2026-01-31  Pay rent  #Home  @bills"
        )]
    );
    assert_eq!(lines(&store, &["list", "--inbox"]).len(), 1);
    assert_eq!(
        lines(
            &store,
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
    assert_eq!(lines(&store, &["list", "--due", "overdue"]).len(), 1);
    assert_eq!(lines(&store, &["find", "rent"]).len(), 1);
    assert_eq!(lines(&store, &["find", "nothing"]), ["nothing found"]);

    let shown = lines(&store, &["show", &short]);
    assert_eq!(shown[0], "Pay rent");
    assert!(shown.contains(&"project   Home".to_owned()), "{shown:?}");
    assert!(shown.contains(&"subtasks, 1 open:".to_owned()), "{shown:?}");

    assert_eq!(
        lines(
            &store,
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
        lines(&store, &["complete", &short]),
        [format!("completed {short}")]
    );
    assert_eq!(lines(&store, &["list"]).len(), 1);
    assert_eq!(
        lines(&store, &["list", "--all"])
            .iter()
            .filter(|l| l.starts_with("[x] "))
            .count(),
        1
    );
    assert!(lines(&store, &["log"])[0].ends_with(&format!("{short}  Pay rent")));
    assert_eq!(
        lines(&store, &["reopen", &short]),
        [format!("reopened {short}")]
    );
    assert_eq!(
        lines(&store, &["remove", &short]),
        [format!("removed {short} (restore {short} brings it back)")]
    );
    assert!(
        lines(&store, &["show", &short])
            .iter()
            .any(|l| l.starts_with("removed"))
    );
    assert_eq!(
        lines(&store, &["restore", &short]),
        [format!("restored {short}")]
    );

    let history = lines(&store, &["history", &short]);
    assert!(history.iter().any(|l| l.contains("  add  ")), "{history:?}");
    assert!(
        history.iter().any(|l| l.contains("  restore  ")),
        "{history:?}"
    );
    assert_eq!(lines(&store, &["projects"]), ["Inbox  2", "Home  0  #e44"]);
    assert_eq!(lines(&store, &["labels"]), ["@bills  1", "@home  1"]);

    assert_eq!(fails(&store, &["show", "zzzzzzzz"]), "no task zzzzzzzz");
    assert!(fails(&store, &["list", "--project", "Work"]).starts_with("no project"));
    assert!(fails(&store, &["list", "--due", "someday"]).contains("no date"));
    assert!(fails(&store, &["update", &short, "--due", "2026-02-30"]).contains("no day"));
    assert!(fails(&store, &["add", "x", "--project", "Work"]).starts_with("no project"));
}

#[test]
fn two_replicas_sync_and_report_what_both_changed() {
    let repo = InMemoryRepository::new();
    let other = repo.replica();
    let (a, b) = (tasks_of(&repo), tasks_of(&other));
    let added = lines(&a, &["add", "Shared"]);
    let short = added[0].strip_prefix("added ").unwrap().to_owned();
    assert_eq!(lines(&a, &["sync"]), ["pulled 0, pushed 1"]);
    assert_eq!(lines(&b, &["sync"]), ["pulled 1, pushed 0"]);
    lines(&a, &["update", &short, "--title", "From a"]);
    lines(&b, &["update", &short, "--title", "From b"]);
    lines(&a, &["sync"]);
    let report = lines(&b, &["sync"]);
    assert_eq!(report[0], "pulled 1, pushed 1");
    // The sides in the order every replica has them in, which depends on the replicas' own IDs
    let both = [r#""From a" and "From b""#, r#""From b" and "From a""#]
        .map(|sides| format!("both changed title of {short}: {sides}, kept \"From "));
    assert!(
        both.iter().any(|line| report[1].starts_with(line)),
        "{report:?}"
    );
}

/// What an earlier build of the example wrote: labels as typed.
fn add_as_typed(db: &Database, title: &str, labels: &[&str]) -> ItemId {
    db.items()
        .create(
            &Kind::new(model::TASK),
            &Change::new()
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

fn labels_of(db: &Database, id: ItemId) -> Vec<String> {
    model::get(db, id).unwrap().labels
}

#[test]
fn a_task_an_older_build_wrote_reads_with_lower_case_labels_and_lists_by_them() {
    let repo = InMemoryRepository::new();
    let other = repo.replica();
    let old = tasks_of(&repo);
    let mixed = add_as_typed(&old, "Pay the bills", &["Bills", "bills", "Home"]);
    let lower = add_as_typed(&old, "Read", &["reading"]);
    let none = add_as_typed(&old, "Rest", &[]);
    lines(&old, &["sync"]);

    // The current build pulls them, and reads their labels as it writes them; the documents keep what was typed
    let new = tasks_of(&other);
    lines(&new, &["sync"]);
    assert_eq!(labels_of(&new, mixed), ["bills", "home"]);
    assert_eq!(labels_of(&new, lower), ["reading"]);
    assert!(labels_of(&new, none).is_empty());
    assert_eq!(
        model::item(&new, mixed).unwrap().unwrap().field("labels"),
        Some(&sidedb::Value::Scalar(Scalar::List(
            ["Bills", "bills", "Home"].map(Scalar::from).to_vec()
        )))
    );
    assert_eq!(
        lines(&new, &["labels"]),
        ["@bills  1", "@home  1", "@reading  1"]
    );
    let found = |db: &Database, label: &str| lines(db, &["list", "--label", label]).len();
    assert_eq!(found(&new, "Bills"), 1, "a label is looked up as it's kept");
    assert_eq!(found(&new, "@HOME"), 1);
    // What the current build writes is in lower case from the start
    let short = model::short_id(mixed);
    lines(
        &new,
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

    // The older build may still write the task: what it writes as typed reads in lower case
    lines(&new, &["sync"]);
    lines(&old, &["sync"]);
    assert_eq!(labels_of(&old, mixed), ["bills", "urgent"]);
    let read = model::item(&old, mixed).unwrap().unwrap();
    old.items()
        .update(
            mixed,
            read.version(),
            &Change::new().set(
                "labels",
                Scalar::List(vec![Scalar::from("bills"), Scalar::from("Later")]),
            ),
        )
        .unwrap();
    lines(&old, &["sync"]);
    lines(&new, &["sync"]);
    assert_eq!(labels_of(&new, mixed), ["bills", "later"]);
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
fn a_revision_line_shows_when_who_why_and_how_much() {
    assert_eq!(
        revision_line(
            Some(1_765_843_261_000),
            ItemRevisionId {
                peer: 4660,
                counter: 7
            },
            Some("Ada"),
            Some("add"),
            3
        ),
        "2025-12-16 00:01:01  4660:7  Ada  add  (3 ops)"
    );
    assert_eq!(
        revision_line(
            None,
            ItemRevisionId {
                peer: 1,
                counter: 0
            },
            None,
            None,
            1
        ),
        format!("{}  1:0  -  -  (1 op)", "-".repeat(19))
    );
}

#[test]
fn undo_goes_back_one_revision_or_to_the_one_named() {
    let (_repo, store) = store();
    let added = lines(&store, &["add", "First title"]);
    let short = added[0].strip_prefix("added ").unwrap().to_owned();
    assert_eq!(
        fails(&store, &["undo", &short]),
        format!("nothing to undo: {short} has one revision")
    );
    let first = lines(&store, &["history", &short])[0]
        .split("  ")
        .nth(1)
        .unwrap()
        .to_owned();
    // Commands with other messages: two of one message in one millisecond are one revision (Loro folds them)
    lines(&store, &["update", &short, "--title", "Second"]);
    lines(&store, &["complete", &short]);

    let undone = lines(&store, &["undo", &short]);
    assert!(
        undone[0].starts_with(&format!("{short} is back as it was after ")),
        "{undone:?}"
    );
    assert_eq!(lines(&store, &["show", &short])[0], "Second");
    assert_eq!(
        lines(&store, &["undo", &short, "--to", &first]),
        [format!("{short} is back as it was after {first}")]
    );
    assert!(lines(&store, &["show", &short])[0].starts_with("First title"));
    assert!(fails(&store, &["undo", &short, "--to", "1:999999"]).contains("has no revision"));
}

#[test]
fn a_revert_report_says_what_changed_and_what_was_left() {
    let id: ItemId = "0190f0e0-1111-7000-8000-0000aaaa0001".parse().unwrap();
    let mut report = RevertReport::default();
    report.changed = vec![id, id];
    report.deleted = vec![id];
    report.refused = vec![sidedb::RefusedItem {
        item: id,
        reason: sidedb::Refusal::WrongItem,
    }];
    assert_eq!(
        revert_lines(&report, "v1"),
        [
            "back to v1: 2 changed, 1 removed (created since), 0 as they were, 0 brought in",
            "refused aaaa0001: its document holds another item",
            "sync to share it"
        ]
    );
}

#[test]
fn the_arguments_parse_and_wrong_ones_are_refused() {
    let cli = Cli::try_parse_from(["tasks", "list"]).unwrap();
    assert_eq!(cli.repo, PathBuf::from("."));
    let cli = Cli::try_parse_from(["tasks", "sync", "-C", "elsewhere"]).unwrap();
    assert_eq!(cli.repo, PathBuf::from("elsewhere"));
    assert!(matches!(cli.command, Command::Sync));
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
        &["tasks", "sync", "--remote", "x"],
        &["tasks", "sync", "--ref", "refs/x"],
        // Syncing is sidedb's: no flag picks where or when
        &["tasks", "sync", "--folder", "shared"],
        &["tasks", "add", "x", "--sync"],
        &["tasks", "list", "--sync-folder", "."],
        &["tasks", "revert", "--to", "v1", "--remote", "x"],
        &["tasks", "list", "--db", "x.sqlite"],
        &["tasks", "list", "--project", "a", "--inbox"],
    ] {
        assert!(Cli::try_parse_from(wrong).is_err(), "{wrong:?}");
    }
}
