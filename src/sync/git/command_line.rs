//! The real `git` program, and the transport that runs it. This file is the transport's one edge with the system:
//! starting a process is what it does, so no unit test reaches it. It is left out of the unit coverage figure
//! (`cargo make coverage`), and the git integration tests (`tests/git_*.rs`) run it.

use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use super::{Git, GitOutput, GitRepository, GitTransport, RefSource};
use crate::sync::TransportError;

/// The `git` program, run in a clone.
#[derive(Debug)]
pub(super) struct GitCommandLine {
    pub(super) repo: PathBuf,
}

impl Git for GitCommandLine {
    fn run(
        &self,
        args: &[&str],
        input: Option<&[u8]>,
        env: &[(&str, &std::ffi::OsStr)],
    ) -> std::io::Result<GitOutput> {
        let mut command = Command::new("git");
        command
            .current_dir(&self.repo)
            .env("LC_ALL", "C")
            .args(args)
            .stdin(if input.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for (key, value) in env {
            command.env(key, value);
        }
        let mut child = command.spawn()?;
        // Written from a thread: git may answer while it reads, and a full pipe both ways would stall
        let writer = input.map(|input| {
            let mut stdin = child
                .stdin
                .take()
                .expect("stdin is piped when there is input");
            let input = input.to_vec();
            std::thread::spawn(move || stdin.write_all(&input))
        });
        let output = child.wait_with_output()?;
        if let Some(writer) = writer {
            let written = writer
                .join()
                .unwrap_or_else(|_| Err(std::io::Error::other("writing to git's stdin panicked")));
            // A git that failed may have stopped reading: its own error says more than the broken pipe
            if output.status.success() {
                written?;
            }
        }
        Ok(GitOutput {
            success: output.status.success(),
            stdout: output.stdout,
            stderr: output.stderr,
        })
    }
}

impl GitTransport {
    /// The ref `data_ref` (atm: `refs/atm/data`) of `remote` (a remote's name or URL), through the clone at `repo`.
    ///
    /// # Errors
    /// [`TransportError::Git`] when `repo` isn't a git repository or `data_ref` isn't a valid ref outside
    /// `refs/heads/` and `refs/tags/`.
    pub fn new(
        repo: impl Into<PathBuf>,
        remote: impl Into<String>,
        data_ref: impl Into<String>,
    ) -> Result<Self, TransportError> {
        Self::with_git(
            Box::new(GitCommandLine { repo: repo.into() }),
            remote.into(),
            data_ref.into(),
        )
    }
}

impl crate::Store {
    /// Opens the store of the application named `name` (one store per name and clone), creating it when there is
    /// none, for the git clone at `repo` (or any folder in one): what a store syncs through [`GitTransport`]. sidedb
    /// chooses where it is kept, in the clone's git folder, never committed and shared by the clone's worktrees; the
    /// place and what it holds are sidedb's own, and change between releases. Opening is as [`Store::open`] says.
    ///
    /// [`Store::open`]: crate::Store::open
    ///
    /// # Errors
    /// [`Error::Transport`](crate::Error::Transport) when `repo` isn't in a git clone or git can't run; otherwise as
    /// [`Store::open`].
    pub fn open_in_repository(
        repo: impl Into<PathBuf>,
        name: &str,
        schema: crate::Schema,
    ) -> crate::Result<Self> {
        let folder = super::store_folder(&GitCommandLine { repo: repo.into() }, name)?;
        Self::open(folder, schema)
    }
}

impl GitRepository {
    /// The databases of the git repository at `repo` (a clone, or any folder in one), read from `source`.
    pub fn new(repo: impl Into<PathBuf>, source: RefSource) -> Self {
        Self::with_git(Box::new(GitCommandLine { repo: repo.into() }), source)
    }
}
