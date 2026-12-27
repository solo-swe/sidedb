//! [`GitRepository`] against a scripted git (`sync::git::scripted`), in a folder of its own. Real git is in `tests/`.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::*;
use crate::store::FakeDriver;
use crate::sync::git::scripted::{Answer, ScriptedGit, prints};
use crate::{ItemId, TransportError};

const GIT_DIR: [&str; 3] = ["rev-parse", "--path-format=absolute", "--git-common-dir"];

/// A clone's git folder, of the test's own.
pub(super) fn git_dir() -> PathBuf {
    std::env::temp_dir().join(format!("sidedb-git-repository-{}", ItemId::generate()))
}

/// Expects git to be asked for the clone's git folder, `n` times.
pub(super) fn expect_git_dir(git: &ScriptedGit, dir: &Path, n: usize) {
    for _ in 0..n {
        git.expect(&GIT_DIR, prints(&format!("{}\n", dir.display())));
    }
}

/// A repository writing as Ada, so opening a database reads no configuration.
pub(super) fn repository(git: &ScriptedGit, dir: &Path) -> GitRepository {
    expect_git_dir(git, dir, 1);
    let driver = Arc::new(FakeDriver::default());
    GitRepository::with_git(Arc::new(git.clone()), driver, Some(Author::new("Ada"))).unwrap()
}

#[test]
fn a_folder_outside_a_clone_is_refused_at_once() {
    let git = ScriptedGit::default();
    git.expect(&GIT_DIR, Answer::Fails("fatal: not a git repository"));
    assert!(matches!(
        GitRepository::with_git(
            Arc::new(git.clone()),
            Arc::new(FakeDriver::default()),
            None
        ),
        Err(Error::Transport(TransportError::Git { command, .. })) if command == "rev-parse"
    ));
    git.assert_done();
}

#[test]
fn a_default_that_cant_be_read_is_an_error_not_none() {
    let git = ScriptedGit::default();
    let dir = git_dir();
    let repo = repository(&git, &dir);
    expect_git_dir(&git, &dir, 1);
    std::fs::create_dir_all(stores_folder(&git).unwrap().join(DEFAULT_FILE)).unwrap();
    expect_git_dir(&git, &dir, 1);
    assert!(matches!(repo.show_default(), Err(Error::Io(_))));
    git.assert_done();
    std::fs::remove_dir_all(&dir).unwrap();
}
