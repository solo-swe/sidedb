//! ssh never waits on anyone during a sync (design §5): sidedb runs it in batch mode, so it fails rather than ask for
//! a host key or a passphrase, unless the user names their own ssh command, which runs as it is. Each sync runs in a
//! child process (this binary's `ssh_sync`), given the environment its case needs: `PATH`, `GIT_SSH_COMMAND`.
//! Unix only: the stand-in for ssh is a shell script, and on Windows git puts its own ssh before `PATH`.
#![cfg(unix)]

#[path = "common/git.rs"]
mod common;

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

use common::{DATA_REF, Scratch, git};
use sidedb::{Change, GitTransport, Store};

/// The clone the child syncs, through a remote reached over ssh.
const CLONE_ENV: &str = "SIDEDB_SSH_TEST_CLONE";
/// The child's store.
const STORE_ENV: &str = "SIDEDB_SSH_TEST_STORE";

#[test]
#[ignore = "run by ssh_runs_in_batch_mode_unless_the_user_names_their_own, never alone"]
fn ssh_sync() {
    let clone = std::env::var_os(CLONE_ENV).expect("run by the test that sets it");
    let folder = std::env::var_os(STORE_ENV).expect("run by the test that sets it");
    let mut store = Store::open(folder, common::schema()).unwrap();
    store.put(Change::create("task").set("title", "T")).unwrap();
    let mut transport =
        GitTransport::new(clone, "ssh://git@example.invalid/remote.git", DATA_REF).unwrap();
    assert!(matches!(
        store.sync(&mut transport),
        Err(sidedb::Error::Transport(_))
    ));
}

/// A program at `path` that logs `<name> <its arguments>` to `log` and fails, as ssh does when it can't connect.
fn logging_program(path: &Path, name: &str, log: &Path) {
    std::fs::write(
        path,
        format!(
            "#!/bin/sh\necho \"{name} $*\" >> '{}'\nexit 1\n",
            log.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn ssh_runs_in_batch_mode_unless_the_user_names_their_own() {
    let scratch = Scratch::new("ssh");
    let clone = scratch.clone_dir("a");
    let log = scratch.0.join("ssh.log");
    let bin = scratch.0.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    logging_program(&bin.join("ssh"), "ssh", &log);
    let mut dirs = vec![bin];
    dirs.extend(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    ));
    let path = std::env::join_paths(dirs).unwrap();
    // Runs the sync in a child with `env`, and gives what ssh logged
    let sync = |env: &[(&str, &std::ffi::OsStr)]| {
        let mut child = Command::new(std::env::current_exe().unwrap());
        child
            .args(["ssh_sync", "--exact", "--ignored", "--nocapture"])
            .env(CLONE_ENV, &clone)
            .env(STORE_ENV, scratch.0.join("store"))
            .env("PATH", &path)
            .env_remove("GIT_SSH_COMMAND")
            .env_remove("GIT_SSH");
        for (key, value) in env {
            child.env(key, value);
        }
        let output = child.output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stdout)
        );
        let ran = std::fs::read_to_string(&log).unwrap_or_default();
        let _ = std::fs::remove_file(&log);
        ran
    };

    // No ssh command of the user's: the ssh on PATH, in batch mode
    let ran = sync(&[]);
    assert!(
        ran.starts_with("ssh -o BatchMode=yes ") && ran.contains("example.invalid"),
        "{ran}"
    );

    // The clone's core.sshCommand: run as it is, with nothing added
    let mine = scratch.0.join("my-ssh");
    logging_program(&mine, "mine", &log);
    git(
        &clone,
        &["config", "core.sshCommand", mine.to_str().unwrap()],
    );
    let ran = sync(&[]);
    assert!(
        ran.starts_with("mine ") && !ran.contains("BatchMode"),
        "{ran}"
    );
    git(&clone, &["config", "--unset", "core.sshCommand"]);

    // GIT_SSH_COMMAND in the environment: the same
    let theirs = scratch.0.join("env-ssh");
    logging_program(&theirs, "env", &log);
    let ran = sync(&[("GIT_SSH_COMMAND", theirs.as_os_str())]);
    assert!(
        ran.starts_with("env ") && !ran.contains("BatchMode"),
        "{ran}"
    );
}
