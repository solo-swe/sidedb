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

    /// The database `name` of the clone at `repo` (as [`Store::open_in_repository`] names it), synced through a ref
    /// sidedb names after it, `refs/sidedb/db/<name>`, on `origin`; `git config sidedb.<name>.remote <remote>` names
    /// another remote.
    ///
    /// [`Store::open_in_repository`]: crate::Store::open_in_repository
    ///
    /// # Errors
    /// [`TransportError::Git`] when `repo` isn't a git repository, git can't read its configuration, or `name` makes no
    /// valid ref.
    pub fn for_database(repo: impl Into<PathBuf>, name: &str) -> Result<Self, TransportError> {
        Self::for_database_with_git(Box::new(GitCommandLine { repo: repo.into() }), name)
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
        Self::open_named(&folder, name, schema)
    }

    /// Opens the database `name` of the clone at `repo` to read it, without its application's schema, as
    /// [`Store::open_read_only`] does: what the `sidedb` command exports.
    ///
    /// [`Store::open_read_only`]: crate::Store::open_read_only
    ///
    /// # Errors
    /// [`Error::DatabaseNotFound`](crate::Error::DatabaseNotFound) for a name no application opened there; otherwise
    /// as [`Store::open_read_only`] and [`Store::open_in_repository`](crate::Store::open_in_repository).
    pub fn open_read_only_in_repository(
        repo: impl Into<PathBuf>,
        name: &str,
    ) -> crate::Result<Self> {
        let folder = super::store_folder(&GitCommandLine { repo: repo.into() }, name)?;
        crate::store::open_read_only_named(&folder, name)
    }

    /// The databases applications opened with [`Store::open_in_repository`] in the clone at `repo`, by name: deleted
    /// ones only with `include_deleted` (design §3.6).
    ///
    /// [`Store::open_in_repository`]: crate::Store::open_in_repository
    ///
    /// # Errors
    /// [`Error::Transport`](crate::Error::Transport) when `repo` isn't in a git clone or git can't run;
    /// [`Error::Io`](crate::Error::Io) when the clone's stores can't be listed.
    pub fn databases_in_repository(
        repo: impl Into<PathBuf>,
        include_deleted: bool,
    ) -> crate::Result<Vec<crate::DatabaseSummary>> {
        let folder = super::stores_folder(&GitCommandLine { repo: repo.into() })?;
        let mut found = crate::store::summaries_in(&folder)?;
        found.retain(|summary| include_deleted || !summary.deleted);
        Ok(found)
    }

    /// Deletes the database `name` of the clone at `repo` (design §3.6): every item is set aside, kept in its history
    /// and in what sync shares, and the database reads as empty. Its application's next sync carries the deletion to
    /// every replica. Returns how many items it set aside.
    ///
    /// # Errors
    /// [`Error::DatabaseNotFound`](crate::Error::DatabaseNotFound) for a name no application opened there;
    /// [`Error::DatabaseDeleted`](crate::Error::DatabaseDeleted) for a database deleted already; otherwise as
    /// [`Store::open_in_repository`](crate::Store::open_in_repository).
    pub fn delete_in_repository(repo: impl Into<PathBuf>, name: &str) -> crate::Result<usize> {
        let folder = super::store_folder(&GitCommandLine { repo: repo.into() }, name)?;
        crate::store::delete_in(&folder, name)
    }

    /// Restores the database `name` of the clone at `repo`: its latest deletion is undone, and its items come back
    /// when its application next opens it, syncs or looks for changes. Its next sync carries the restore to every
    /// replica. Returns how many items come back.
    ///
    /// # Errors
    /// [`Error::DatabaseNotFound`](crate::Error::DatabaseNotFound) for a name no application opened there;
    /// [`Error::DatabaseNotDeleted`](crate::Error::DatabaseNotDeleted) for a database no deletion is in force for;
    /// otherwise as [`Store::open_in_repository`](crate::Store::open_in_repository).
    pub fn restore_in_repository(repo: impl Into<PathBuf>, name: &str) -> crate::Result<usize> {
        let folder = super::store_folder(&GitCommandLine { repo: repo.into() }, name)?;
        crate::store::restore_in(&folder, name)
    }

    /// Adds a version to the schema of the database `name` of the clone at `repo` (ADR-004), as
    /// [`Store::set_schema`](crate::Store::set_schema) does for an open store: no application needed. Its next sync
    /// carries it to every replica, and each application reads the database at its own version still. Returns the
    /// version it adds.
    ///
    /// # Errors
    /// [`Error::DatabaseNotFound`](crate::Error::DatabaseNotFound) for a name no application opened there; otherwise
    /// as [`Store::set_schema`](crate::Store::set_schema) and
    /// [`Store::open_in_repository`](crate::Store::open_in_repository).
    pub fn set_schema_in_repository(
        repo: impl Into<PathBuf>,
        name: &str,
        change: &crate::SchemaChange,
    ) -> crate::Result<crate::VersionId> {
        let folder = super::store_folder(&GitCommandLine { repo: repo.into() }, name)?;
        crate::store::set_schema_in(&folder, name, change)
    }
}

impl GitRepository {
    /// The databases of the git repository at `repo` (a clone, or any folder in one), read from `source`.
    pub fn new(repo: impl Into<PathBuf>, source: RefSource) -> Self {
        Self::with_git(Box::new(GitCommandLine { repo: repo.into() }), source)
    }

    /// The history the database `name` of the clone at `repo` shares, as the clone's last sync with its remote (as
    /// [`GitTransport::for_database`] picks it) left it: no network, and nothing written. Read it with
    /// [`GitRepository::database`].
    ///
    /// # Errors
    /// [`TransportError::Git`] when `repo` isn't a git repository or git can't read its configuration.
    pub fn last_sync_of(repo: impl Into<PathBuf>, name: &str) -> Result<Self, TransportError> {
        Self::last_sync_of_with_git(Box::new(GitCommandLine { repo: repo.into() }), name)
    }
}
