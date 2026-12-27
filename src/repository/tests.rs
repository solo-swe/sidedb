use std::path::Path;
use std::sync::Arc;

use super::*;
use crate::Error;
use crate::store::FakeDriver;

pub(super) fn repository_without_sqlite() -> InMemoryRepository {
    InMemoryRepository::on(Arc::new(FakeDriver::default()))
}

const NAMES: [&str; 10] = [
    "tasks",
    "main",
    "HEAD",
    "my-tasks_2",
    "v1.0",
    "@",
    "a@b",
    "ünïcode",
    "lock",
    "a.locks",
];

#[test]
fn a_repositorys_options_default_to_this_folder_and_its_git_user() {
    let options = RepositoryOptions::default();
    assert_eq!(options.repo, Path::new("."));
    assert_eq!(options.author, None);

    let options = RepositoryOptions::new("/a/clone").author(Author::new("Ada"));
    assert_eq!(options.repo, Path::new("/a/clone"));
    assert_eq!(options.author, Some(Author::new("Ada")));
}

#[test]
fn a_sync_runs_when_due_unless_told_now_with_sidedbs_message_unless_another() {
    let options = SyncOptions::new();
    assert!(!options.now);
    assert_eq!(options.message, None);

    let options = SyncOptions::new().now().message("nightly");
    assert!(options.now);
    assert_eq!(options.message.as_deref(), Some("nightly"));
}

#[test]
fn a_database_is_named_by_one_git_ref_component_in_every_repository() {
    for name in NAMES {
        let created = repository_without_sqlite().create(name).unwrap();
        assert_eq!(created.name(), name);
    }
    let refusals = [
        ("", "at least one character"),
        ("with space", "(' ')"),
        ("tab\there", "('\\t')"),
        ("bell\u{7}", "('\\u{7}')"),
        ("del\u{7f}", "('\\u{7f}')"),
        ("a~1", "('~')"),
        ("a^", "('^')"),
        ("a:b", "(':')"),
        ("a?", "('?')"),
        ("a*", "('*')"),
        ("a[b", "('[')"),
        ("a\\b", "('\\\\')"),
        ("team/tasks", "('/')"),
        (".hidden", "dot"),
        ("ends.", "dot"),
        ("bad..name", "dot"),
        ("ends.lock", ".lock"),
        ("ends.LOCK", ".lock (in any case)"),
        ("ends.Lock", ".lock"),
        ("a@{1}", "nor hold @{"),
    ];
    for (name, why) in refusals {
        let Err(Error::InvalidArgument(said)) = InMemoryRepository::new().create(name) else {
            panic!("{name:?} was taken");
        };
        assert!(said.contains("can't name a database: "), "{said}");
        assert!(said.contains(why), "{name:?}: {said}");
    }
    // The name is escaped where the refusal says it
    let Err(Error::InvalidArgument(said)) = check_database_name("bell\u{7}") else {
        panic!()
    };
    assert!(
        said.starts_with("\"bell\\u{7}\" can't name a database: "),
        "{said}"
    );
}
