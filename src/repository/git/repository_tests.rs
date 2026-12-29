use std::path::Path;
use std::sync::Arc;

use super::tests::{expect_git_dir, git_dir, repository};
use super::*;
use crate::store::FakeDriver;
use crate::sync::git::scripted::{Answer, ScriptedGit, prints};
use crate::{Change, FieldType, Kind, KindSchema, Lens};

const CONFIG: [&str; 3] = ["config", "--list", "-z"];
const SHARED: [&str; 6] = [
    "ls-remote",
    "--refs",
    "--",
    "origin",
    "refs/sidedb/db/*",
    "refs/heads/sidedb/db/*",
];
/// A clone's configuration with an `origin` and a git user.
const WITH_ORIGIN: &str =
    "user.name\nAda\0user.email\nada@example.com\0remote.origin.url\n/srv/x.git\0";

/// Creates the database `tasks` with no schema, and drops it: its due sync then finds no remote.
fn created_and_dropped(git: &ScriptedGit, repo: &GitRepository, dir: &Path) {
    expect_git_dir(git, dir, 1);
    git.expect(&CONFIG, prints(""));
    repo.create("tasks").unwrap();
}

fn schema() -> SchemaChange {
    SchemaChange::first().kind("task", KindSchema::new().field("title", FieldType::Scalar))
}

#[test]
fn a_database_is_created_in_the_clones_git_folder_once_and_named_its_default() {
    let git = ScriptedGit::default();
    let dir = git_dir();
    let repo = repository(&git, &dir);

    // Created: its folder, then the due sync its schema's write makes first, which finds no remote
    expect_git_dir(&git, &dir, 1);
    git.expect(&CONFIG, prints(""));
    let db = repo.create_with("tasks").schema(&schema()).build().unwrap();
    let id = db
        .items()
        .create(&Kind::new("task"), &Change::new().set("title", "T"))
        .unwrap();
    // No remote, as it found: a sync names the one it lacks
    git.expect(&CONFIG, prints(""));
    assert!(matches!(
        db.sync_with(&SyncOptions::new().now()),
        Err(Error::NoRemote { database, remote }) if database == "tasks" && remote == "origin"
    ));
    drop(db);
    expect_git_dir(&git, &dir, 1);
    assert!(crate::store::database_in(&store_folder(&git, "tasks").unwrap()).is_file());

    expect_git_dir(&git, &dir, 1);
    assert!(matches!(
        repo.create("tasks"),
        Err(Error::DatabaseExists(name)) if name == "tasks"
    ));

    // The default: a database it keeps
    expect_git_dir(&git, &dir, 1);
    assert_eq!(repo.show_default().unwrap(), None);
    expect_git_dir(&git, &dir, 1);
    assert!(matches!(
        repo.set_default("notes"),
        Err(Error::DatabaseNotFound(_))
    ));
    expect_git_dir(&git, &dir, 2);
    repo.set_default("tasks").unwrap();
    expect_git_dir(&git, &dir, 1);
    assert_eq!(repo.show_default().unwrap().as_deref(), Some("tasks"));

    // Opened by default: its folder, then its first method's due sync
    expect_git_dir(&git, &dir, 2);
    git.expect(&CONFIG, prints(""));
    let db = repo.default_database().unwrap();
    let item = db.items().show(&[id]).unwrap().next().unwrap().unwrap();
    assert_eq!(item.created_by().map(|a| a.name.as_str()), Some("Ada"));
    drop(db);

    expect_git_dir(&git, &dir, 2);
    repo.clear_default().unwrap();
    // Cleared twice is cleared
    repo.clear_default().unwrap();
    expect_git_dir(&git, &dir, 1);
    assert!(matches!(
        repo.default_database(),
        Err(Error::NoDefaultDatabase)
    ));
    git.assert_done();
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_repository_with_no_author_of_its_own_writes_as_the_clones_git_user_or_as_no_one() {
    for (config, author) in [("user.name\nAda\0", Some("Ada")), ("", None)] {
        let git = ScriptedGit::default();
        let dir = git_dir();
        expect_git_dir(&git, &dir, 1);
        let driver = Arc::new(FakeDriver::default());
        let repo = GitRepository::with_git(Arc::new(git.clone()), driver, None).unwrap();
        // Its folder, the author the configuration names, then the due sync its schema's write makes
        expect_git_dir(&git, &dir, 1);
        git.expect(&CONFIG, prints(config));
        git.expect(&CONFIG, prints(config));
        let db = repo.create_with("tasks").schema(&schema()).build().unwrap();
        let id = db
            .items()
            .create(&Kind::new("task"), &Change::new().set("title", "T"))
            .unwrap();
        let item = db.items().show(&[id]).unwrap().next().unwrap().unwrap();
        assert_eq!(item.created_by().map(|a| a.name.as_str()), author);
        drop(db);
        git.assert_done();
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

#[test]
fn deleting_the_default_database_clears_the_clones_default_and_another_leaves_it() {
    let git = ScriptedGit::default();
    let dir = git_dir();
    let repo = repository(&git, &dir);
    for name in ["tasks", "notes"] {
        expect_git_dir(&git, &dir, 1);
        git.expect(&CONFIG, prints(""));
        drop(repo.create(name).unwrap());
    }
    expect_git_dir(&git, &dir, 2);
    repo.set_default("tasks").unwrap();
    for (name, default) in [("notes", Some("tasks")), ("tasks", None)] {
        // Opened, deleted (the default read, and cleared when it names it), then dropped: its push finds no remote
        expect_git_dir(&git, &dir, 1);
        git.expect(&CONFIG, prints(""));
        let db = repo.database(name).unwrap();
        expect_git_dir(&git, &dir, if default.is_some() { 1 } else { 2 });
        db.delete().unwrap();
        drop(db);
        expect_git_dir(&git, &dir, 1);
        assert_eq!(repo.show_default().unwrap().as_deref(), default);
    }
    git.assert_done();
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_refused_schema_creates_nothing() {
    let git = ScriptedGit::default();
    let dir = git_dir();
    let repo = repository(&git, &dir);
    expect_git_dir(&git, &dir, 1);
    git.expect(&CONFIG, prints(""));
    let lens = SchemaChange::new(Lens::new().add_field("task", "notes", FieldType::Text, None));
    assert!(matches!(
        repo.create_with("tasks").schema(&lens).build(),
        Err(Error::SchemaChangeRefused(_))
    ));
    expect_git_dir(&git, &dir, 1);
    assert!(!store_folder(&git, "tasks").unwrap().exists());
    git.assert_done();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_database_is_listed_kept_or_shared_and_opened_only_when_one_or_the_other() {
    let git = ScriptedGit::default();
    let dir = git_dir();
    let repo = repository(&git, &dir);
    created_and_dropped(&git, &repo, &dir);

    // Listed: those kept, then those origin shares that aren't
    expect_git_dir(&git, &dir, 1);
    git.expect(&CONFIG, prints(WITH_ORIGIN));
    git.expect(
        &SHARED,
        prints("c1\trefs/sidedb/db/notes\nc2\trefs/sidedb/db/tasks\n"),
    );
    let listed: Vec<(String, bool)> = repo
        .databases(false)
        .unwrap()
        .map(|s| s.map(|s| (s.name, s.kept)).unwrap())
        .collect();
    assert_eq!(
        listed,
        [("tasks".to_owned(), true), ("notes".to_owned(), false)]
    );

    // Offline: those kept, and why the rest aren't
    expect_git_dir(&git, &dir, 1);
    git.expect(&CONFIG, prints(WITH_ORIGIN));
    git.expect(&SHARED, Answer::Fails("fatal: unable to access"));
    let listed: Vec<_> = repo.databases(true).unwrap().collect();
    assert!(matches!(&listed[0], Ok(s) if s.name == "tasks"));
    assert!(matches!(&listed[1], Err(Error::Transport(_))));

    // One neither keeps nor shares isn't there
    expect_git_dir(&git, &dir, 1);
    git.expect(&CONFIG, prints(""));
    assert!(matches!(
        repo.database("bugs"),
        Err(Error::DatabaseNotFound(name)) if name == "bugs"
    ));
    git.assert_done();
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_check_is_of_a_database_it_keeps_and_of_a_damaged_one_too_with_all() {
    let git = ScriptedGit::default();
    let dir = git_dir();
    let repo = repository(&git, &dir);
    expect_git_dir(&git, &dir, 1);
    assert_eq!(repo.check_all().unwrap().count(), 0);
    created_and_dropped(&git, &repo, &dir);
    expect_git_dir(&git, &dir, 1);
    git.expect(&CONFIG, prints(""));
    drop(repo.create("notes").unwrap());

    expect_git_dir(&git, &dir, 1);
    let report = repo.check("tasks").unwrap();
    assert_eq!(report.database.as_deref(), Some("tasks"));
    assert!(report.is_sound(), "{report}");
    expect_git_dir(&git, &dir, 1);
    assert!(matches!(
        repo.check("ghost"),
        Err(Error::DatabaseNotFound(name)) if name == "ghost"
    ));

    expect_git_dir(&git, &dir, 1);
    let damaged = store_folder(&git, "damaged").unwrap();
    std::fs::create_dir_all(&damaged).unwrap();
    std::fs::write(database_in(&damaged), "not a database").unwrap();
    expect_git_dir(&git, &dir, 1);
    let reports: Vec<HealthReport> = repo.check_all().unwrap().collect();
    let checked: Vec<_> = reports
        .iter()
        .map(|report| (report.database.as_deref(), report.is_sound()))
        .collect();
    assert_eq!(
        checked,
        [(Some("notes"), true), (Some("tasks"), true), (None, false)]
    );
    expect_git_dir(&git, &dir, 1);
    let named = repo.check("damaged").unwrap();
    assert_eq!(named.database.as_deref(), Some("damaged"));
    assert!(!named.is_sound());
    git.assert_done();
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_clones_status_and_sync_take_each_database_and_say_when_there_is_no_remote() {
    let git = ScriptedGit::default();
    let dir = git_dir();
    let repo = repository(&git, &dir);
    expect_git_dir(&git, &dir, 1);
    git.expect(&CONFIG, prints(""));
    drop(repo.create_with("tasks").schema(&schema()).build().unwrap());

    // Its configuration alone is read, also with a remote and a write to push
    for (config, schedule) in [
        ("", crate::SyncSchedule::Never),
        (WITH_ORIGIN, crate::SyncSchedule::WhenDue),
    ] {
        expect_git_dir(&git, &dir, 2);
        git.expect(&CONFIG, prints(config));
        let statuses: Vec<DatabaseStatus> = repo.status().unwrap().map(Result::unwrap).collect();
        assert_eq!(statuses.len(), 1);
        assert_eq!(statuses[0].schedule, schedule);
        assert!(statuses[0].status.pending_writes);
        git.assert_done();
    }

    expect_git_dir(&git, &dir, 1);
    git.expect(&CONFIG, prints(""));
    expect_git_dir(&git, &dir, 1);
    git.expect(&CONFIG, prints(""));
    let synced: Vec<(String, Result<Option<SyncReport>>)> =
        repo.sync_with(&SyncOptions::new().now()).unwrap().collect();
    assert_eq!(synced.len(), 1);
    assert!(matches!(&synced[0], (name, Err(Error::NoRemote { .. })) if name == "tasks"));

    // Only when due: with nothing to sync with, none is, and dropped, the database doesn't ask again
    expect_git_dir(&git, &dir, 1);
    git.expect(&CONFIG, prints(""));
    expect_git_dir(&git, &dir, 1);
    git.expect(&CONFIG, prints(""));
    let synced: Vec<_> = repo.sync().unwrap().collect();
    assert!(matches!(&synced[..], [(name, Ok(None))] if name == "tasks"));
    git.assert_done();
    std::fs::remove_dir_all(&dir).unwrap();
}
