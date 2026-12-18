//! The real `git` program, and the transport that runs it. This file is the transport's one edge with the system:
//! starting a process is what it does, so no unit test reaches it. It is left out of the unit coverage figure
//! (`cargo make coverage`), and the git integration tests (`tests/git_*.rs`) run it.

use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::OnceLock;

use super::{Git, GitConfig, GitOutput, GitRepository, GitTransport, RefSource};
use crate::sync::TransportError;

/// The commands that reach the remote, where ssh may run.
const NETWORK_COMMANDS: [&str; 3] = ["fetch", "push", "ls-remote"];

/// ssh as sidedb runs it when the user named no ssh command of their own: never asking for a host key or a passphrase.
const BATCH_SSH: &str = "ssh -o BatchMode=yes";

/// The `git` program, run in a clone.
#[derive(Debug)]
pub(super) struct GitCommandLine {
    pub(super) repo: PathBuf,
    /// Whether the user names their own ssh command (`GIT_SSH_COMMAND`, `GIT_SSH` or `core.sshCommand`): read once,
    /// at the first command that reaches the remote.
    own_ssh: OnceLock<bool>,
}

impl GitCommandLine {
    pub(super) fn new(repo: impl Into<PathBuf>) -> Self {
        Self {
            repo: repo.into(),
            own_ssh: OnceLock::new(),
        }
    }

    /// The command git starts, never waiting on anyone (design §5): no console window on Windows (`CREATE_NO_WINDOW`:
    /// git, and the ssh or credential helper it starts, share a console no one sees), no terminal prompt, no askpass
    /// program (an empty `GIT_ASKPASS` is git's "none", over `core.askPass` and `SSH_ASKPASS`), no Git Credential
    /// Manager dialog. A credential helper still answers from what it holds.
    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new("git");
        command
            .current_dir(&self.repo)
            .env("LC_ALL", "C")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_ASKPASS", "")
            .env("GCM_INTERACTIVE", "never")
            .env("SSH_ASKPASS_REQUIRE", "never");
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(CREATE_NO_WINDOW);
        }
        command.args(args);
        command
    }

    /// Whether the user names their own ssh command, which sidedb runs as it is.
    fn own_ssh(&self) -> bool {
        *self.own_ssh.get_or_init(|| {
            ["GIT_SSH_COMMAND", "GIT_SSH"]
                .iter()
                .any(|name| std::env::var_os(name).is_some_and(|value| !value.is_empty()))
                || self
                    .command(&["config", "--get", "core.sshCommand"])
                    .stdin(Stdio::null())
                    .output()
                    // A git that can't start fails the command itself, saying why: nothing to choose then
                    .map_or(true, |output| !output.stdout.trim_ascii().is_empty())
        })
    }
}

impl Git for GitCommandLine {
    fn run(
        &self,
        args: &[&str],
        input: Option<&[u8]>,
        env: &[(&str, &std::ffi::OsStr)],
    ) -> std::io::Result<GitOutput> {
        let mut command = self.command(args);
        if args.first().is_some_and(|c| NETWORK_COMMANDS.contains(c)) && !self.own_ssh() {
            command.env("GIT_SSH_COMMAND", BATCH_SSH);
        }
        command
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
            Box::new(GitCommandLine::new(repo)),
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
        Self::for_database_with_git(Box::new(GitCommandLine::new(repo)), name)
    }
}

impl crate::Store {
    /// Opens the store of the application named `name` (one store per name and clone), creating it when there is
    /// none, for the git clone at `repo` (or any folder in one): what a store syncs through [`GitTransport`]. sidedb
    /// chooses where it is kept, in the clone's git folder, never committed and shared by the clone's worktrees; the
    /// place and what it holds are sidedb's own, and change between releases. Opening is as [`Store::open`] says.
    ///
    /// Its writes are by the clone's git user ([`Store::with_author`]): `user.name` and `user.email` as git's
    /// configuration gives them, read when it opens; the name alone with `git config sidedb.<name>.author name-only`.
    /// Without a `user.name`, they record their time alone.
    ///
    /// [`Store::open`]: crate::Store::open
    /// [`Store::with_author`]: crate::Store::with_author
    ///
    /// # Errors
    /// [`Error::Transport`](crate::Error::Transport) when `repo` isn't in a git clone or git can't run; otherwise as
    /// [`Store::open`].
    pub fn open_in_repository(
        repo: impl Into<PathBuf>,
        name: &str,
        schema: crate::Schema,
    ) -> crate::Result<Self> {
        let git = GitCommandLine::new(repo);
        let folder = super::store_folder(&git, name)?;
        let store = Self::open_named(&folder, name, schema)?;
        Ok(
            match super::database_author(&GitConfig::read(&git)?, name) {
                Some(author) => store.with_author(author),
                None => store,
            },
        )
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
        let folder = super::store_folder(&GitCommandLine::new(repo), name)?;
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
        let folder = super::stores_folder(&GitCommandLine::new(repo))?;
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
        let git = GitCommandLine::new(repo);
        let folder = super::store_folder(&git, name)?;
        let author = super::database_author(&GitConfig::read(&git)?, name);
        crate::store::delete_in(&folder, name, author.as_ref())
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
        let git = GitCommandLine::new(repo);
        let folder = super::store_folder(&git, name)?;
        let author = super::database_author(&GitConfig::read(&git)?, name);
        crate::store::restore_in(&folder, name, author.as_ref())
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
        let git = GitCommandLine::new(repo);
        let folder = super::store_folder(&git, name)?;
        let author = super::database_author(&GitConfig::read(&git)?, name);
        crate::store::set_schema_in(&folder, name, change, author.as_ref())
    }

    /// Syncs the database `name` of the clone at `repo` now, with no application open: what `sidedb sync` does. It
    /// syncs through [`GitTransport::for_database`]'s ref and remote, whatever `sidedb.<name>.sync` says. Documents are
    /// merged and pushed; its application's store indexes and derives what came in, at its own version and with its own
    /// hook, when it next opens, syncs or looks for changes. A database the clone doesn't hold yet is taken from the
    /// remote, when it shares one.
    ///
    /// # Errors
    /// [`Error::NoRemote`](crate::Error::NoRemote) when the clone has no such remote;
    /// [`Error::DatabaseNotShared`](crate::Error::DatabaseNotShared) for a database neither the clone nor the remote
    /// has; otherwise as [`Store::sync`](crate::Store::sync).
    pub fn sync_in_repository(
        repo: impl Into<PathBuf>,
        name: &str,
    ) -> crate::Result<crate::SyncReport> {
        let repo = repo.into();
        let git = GitCommandLine::new(repo.clone());
        let folder = super::store_folder(&git, name)?;
        let config = GitConfig::read(&git)?;
        let author = super::database_author(&config, name);
        let mut transport =
            match super::DatabaseSync::of(Box::new(GitCommandLine::new(repo)), &config, name)? {
                super::DatabaseSync::Scheduled(transport)
                | super::DatabaseSync::Manual(transport) => transport,
                super::DatabaseSync::NoRemote(remote) => {
                    return Err(crate::Error::NoRemote {
                        database: name.to_owned(),
                        remote,
                    });
                }
            };
        crate::store::sync_now(&folder, name, author.as_ref(), &mut transport)
    }

    /// Syncs the database `name` of the clone at `repo` as [`Store::sync_in_repository`] does, when a sync is due: the
    /// schedule every store of the database shares, [`SyncPolicy::default`](crate::SyncPolicy)'s, by which a write no
    /// sync pushed is due at once. What the `sidedb` command runs before each command. `None`, and nothing synced, when
    /// `git config sidedb.<name>.sync` is `manual` or the clone has no such remote; otherwise how syncing goes, a
    /// failed sync included ([`SyncStatus::last_failure`](crate::SyncStatus)).
    ///
    /// # Errors
    /// [`Error::DatabaseNotFound`](crate::Error::DatabaseNotFound) for a database the clone doesn't hold; otherwise
    /// the store's own errors, as [`Store::sync_if_due`](crate::Store::sync_if_due).
    pub fn sync_if_due_in_repository(
        repo: impl Into<PathBuf>,
        name: &str,
    ) -> crate::Result<Option<crate::SyncStatus>> {
        let repo = repo.into();
        let git = GitCommandLine::new(repo.clone());
        let folder = super::store_folder(&git, name)?;
        let config = GitConfig::read(&git)?;
        match super::DatabaseSync::of(Box::new(GitCommandLine::new(repo)), &config, name)? {
            super::DatabaseSync::Scheduled(transport) => {
                let author = super::database_author(&config, name);
                crate::store::sync_if_due(&folder, name, author.as_ref(), transport).map(Some)
            }
            super::DatabaseSync::Manual(_) | super::DatabaseSync::NoRemote(_) => Ok(None),
        }
    }

    /// How the database `name` of the clone at `repo` syncs, and how syncing has gone, as its file records it: what
    /// `sidedb status` shows. Nothing is synced. The next sync due is the `sidedb` command's schedule
    /// ([`SyncPolicy::default`](crate::SyncPolicy)); an application that syncs by another policy keeps its own.
    ///
    /// # Errors
    /// [`Error::DatabaseNotFound`](crate::Error::DatabaseNotFound) for a database the clone doesn't hold; otherwise as
    /// [`Store::open_read_only_in_repository`].
    pub fn sync_status_in_repository(
        repo: impl Into<PathBuf>,
        name: &str,
    ) -> crate::Result<crate::DatabaseSyncStatus> {
        let repo = repo.into();
        let git = GitCommandLine::new(repo.clone());
        let folder = super::store_folder(&git, name)?;
        let config = GitConfig::read(&git)?;
        let schedule =
            match super::DatabaseSync::of(Box::new(GitCommandLine::new(repo)), &config, name)? {
                super::DatabaseSync::Scheduled(_) => crate::SyncSchedule::WhenDue,
                super::DatabaseSync::Manual(_) => crate::SyncSchedule::WhenAsked,
                super::DatabaseSync::NoRemote(_) => crate::SyncSchedule::Never,
            };
        crate::store::sync_status_in(&folder, name, schedule)
    }

    /// The databases a sync of the whole clone at `repo` takes, by name: those it holds, deleted ones too (their
    /// deletion syncs), and those its `origin` shares that it doesn't hold yet.
    ///
    /// # Errors
    /// As [`Store::databases_in_repository`]; [`Error::Transport`](crate::Error::Transport) when `origin` can't be
    /// asked.
    pub fn databases_to_sync_in_repository(repo: impl Into<PathBuf>) -> crate::Result<Vec<String>> {
        let git = GitCommandLine::new(repo);
        let mut names: Vec<String> = Self::databases_in_repository(git.repo.clone(), true)?
            .into_iter()
            .map(|summary| summary.name)
            .collect();
        names.extend(super::shared_databases(&git)?);
        names.sort();
        names.dedup();
        Ok(names)
    }
}

impl crate::api::GitRepository {
    /// The clone `options.repo` names (or the clone a folder in it belongs to), its databases' writes by
    /// `options.author` or the clone's git user.
    ///
    /// # Errors
    /// [`Error::Transport`](crate::Error::Transport) when it isn't in a git clone, or git can't run.
    pub fn open(options: &crate::api::RepositoryOptions) -> crate::Result<Self> {
        Self::with_git(
            std::sync::Arc::new(GitCommandLine::new(options.repo.clone())),
            options.author.clone(),
        )
    }
}

impl GitRepository {
    /// The databases of the git repository at `repo` (a clone, or any folder in one), read from `source`.
    pub fn new(repo: impl Into<PathBuf>, source: RefSource) -> Self {
        Self::with_git(Box::new(GitCommandLine::new(repo)), source)
    }

    /// The history the database `name` of the clone at `repo` shares, as the clone's last sync with its remote (as
    /// [`GitTransport::for_database`] picks it) left it: no network, and nothing written. Read it with
    /// [`GitRepository::database`].
    ///
    /// # Errors
    /// [`TransportError::Git`] when `repo` isn't a git repository or git can't read its configuration.
    pub fn last_sync_of(repo: impl Into<PathBuf>, name: &str) -> Result<Self, TransportError> {
        Self::last_sync_of_with_git(Box::new(GitCommandLine::new(repo)), name)
    }
}
