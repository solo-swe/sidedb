//! What the examples' end-to-end tests share: the examples' binaries, folders and repositories of their own.

#![allow(dead_code, reason = "each test file uses its own part")]

use std::path::PathBuf;
use std::process::Command;

/// The example's binary, built first (cargo doesn't build examples for `cargo test --test`), in the same profile and
/// target folder as this test. With `SIDEDB_PREBUILT_EXAMPLES` set it's there already: `ci/macos/run.sh` runs the tests
/// on a machine without cargo.
pub fn example(name: &str) -> PathBuf {
    let deps = std::env::current_exe()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();
    let profile_dir = deps.parent().unwrap();
    if std::env::var_os("SIDEDB_PREBUILT_EXAMPLES").is_none() {
        let mut build = Command::new(env!("CARGO"));
        build.args(["build", "--quiet", "--example", name]);
        if profile_dir.file_name().is_some_and(|dir| dir == "release") {
            build.arg("--release");
        }
        let status = build.status().unwrap();
        assert!(status.success(), "cargo build --example {name}: {status}");
    }
    profile_dir
        .join("examples")
        .join(format!("{name}{}", std::env::consts::EXE_SUFFIX))
}

/// Runs git in `dir`, panicking with its stderr when it fails
pub fn git(dir: &std::path::Path, args: &[&str]) {
    let output = Command::new("git")
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// A new git repository `name` in `dir`, whose `origin` is `remote` when one is given
pub fn repository(dir: &std::path::Path, name: &str, remote: Option<&std::path::Path>) -> PathBuf {
    let repo = dir.join(name);
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "--quiet"]);
    if let Some(remote) = remote {
        git(
            &repo,
            &["remote", "add", "origin", remote.to_str().unwrap()],
        );
    }
    repo
}

/// A folder of the test's own, removed when dropped
pub struct Scratch(pub PathBuf);

impl Scratch {
    pub fn new(name: &str) -> Self {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("sidedb-{name}-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The variable that gives the examples the day it is, as days since 1970-01-01: a test that goes on past midnight has
/// one day all along
pub const TODAY: (&str, &str) = ("SIDEDB_EXAMPLE_TODAY", "20600");
