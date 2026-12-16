//! What the examples' end-to-end tests share: the examples' binaries, and folders of their own.

use std::path::PathBuf;
use std::process::Command;

/// The example's binary, built first (cargo doesn't build examples for `cargo test --test`), in the same profile and
/// target folder as this test.
pub fn example(name: &str) -> PathBuf {
    let deps = std::env::current_exe()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();
    let profile_dir = deps.parent().unwrap();
    let mut build = Command::new(env!("CARGO"));
    build.args(["build", "--quiet", "--example", name]);
    if profile_dir.file_name().is_some_and(|dir| dir == "release") {
        build.arg("--release");
    }
    let status = build.status().unwrap();
    assert!(status.success(), "cargo build --example {name}: {status}");
    profile_dir
        .join("examples")
        .join(format!("{name}{}", std::env::consts::EXE_SUFFIX))
}

/// A folder of the test's own, emptied first
pub fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("sidedb-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}
