//! What the git transport's integration tests share: repositories of their own under the system's temporary folder.

#![allow(dead_code, reason = "each test file uses its own part")]

use std::path::{Path, PathBuf};
use std::process::Command;

use sidedb::{FieldType, GitTransport, KindSchema, Schema, Store};

pub const DATA_REF: &str = "refs/sidedb-test/data";

pub fn schema() -> Schema {
    Schema::new().kind(
        "task",
        KindSchema::new()
            .field("title", FieldType::Scalar)
            .field("status", FieldType::Scalar)
            .field("priority", FieldType::Scalar)
            .field("description", FieldType::Text)
            .index("status"),
    )
}

/// Runs git in `dir`, panicking with its stderr when it fails; returns its stdout
pub fn git(dir: &Path, args: &[&str]) -> String {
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
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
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
            std::env::temp_dir().join(format!("sidedb-git-{name}-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    pub fn bare(&self, name: &str) -> PathBuf {
        let path = self.0.join(name);
        std::fs::create_dir_all(&path).unwrap();
        git(&path, &["init", "--bare", "--quiet"]);
        path
    }

    /// A repository with a git user of its own: a test commits in it, and a machine such as a CI runner may have none
    pub fn clone_dir(&self, name: &str) -> PathBuf {
        let path = self.0.join(name);
        std::fs::create_dir_all(&path).unwrap();
        git(&path, &["init", "--quiet"]);
        git(&path, &["config", "user.name", "Ada"]);
        git(&path, &["config", "user.email", "ada@example.com"]);
        path
    }

    pub fn store(&self, name: &str) -> Store {
        Store::open(self.0.join(format!("store-{name}")), schema()).unwrap()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub fn transport(clone: &Path, remote: &Path) -> GitTransport {
    GitTransport::new(clone, remote.to_str().unwrap(), DATA_REF)
        .unwrap()
        .with_author("sidedb test", "test@example.invalid")
}
