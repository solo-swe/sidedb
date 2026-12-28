//! The real `git` program, and the transport that runs it. This file is the transport's one edge with the system:
//! starting a process is what it does, so no unit test reaches it. It is left out of the unit coverage figure
//! (`cargo make coverage`), and the git integration tests (`tests/git_*.rs`) run it.

use std::io::Write;
use std::path::PathBuf;
use std::process::{Child, Command, Output, Stdio};
use std::sync::OnceLock;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};

use super::{Git, GitConfig, GitOutput, NETWORK_COMMANDS, NetworkSettings};

/// The `git` program, run in a clone.
#[derive(Debug)]
pub(super) struct GitCommandLine {
    pub(super) repo: PathBuf,
    /// Read once, at the first command that reaches the remote.
    network: OnceLock<NetworkSettings>,
}

impl GitCommandLine {
    pub(super) fn new(repo: impl Into<PathBuf>) -> Self {
        Self {
            repo: repo.into(),
            network: OnceLock::new(),
        }
    }

    /// The command git starts, never waiting on anyone (design §5): no console window on Windows (`CREATE_NO_WINDOW`:
    /// git, and the ssh or credential helper it starts, share a console no one sees), no terminal prompt, no askpass
    /// program (an empty `GIT_ASKPASS` is git's "none", over `core.askPass` and `SSH_ASKPASS`), no Git Credential
    /// Manager dialog. A credential helper still answers from what it holds.
    ///
    /// One that reaches the remote doesn't wait on a silent connection either, as [`NetworkSettings`] says.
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
        if let Some(network) = self.network_of(args) {
            command.args(network.git_options());
            if let Some(ssh) = network.ssh_command() {
                command.env("GIT_SSH_COMMAND", ssh);
            }
        }
        command.args(args);
        command
    }

    /// `None` for a command that doesn't reach the remote.
    fn network_of(&self, args: &[&str]) -> Option<NetworkSettings> {
        let reaches = args.first().is_some_and(|c| NETWORK_COMMANDS.contains(c));
        reaches.then(|| {
            *self.network.get_or_init(|| {
                // A git that can't read its configuration fails the command itself, saying why
                let config = GitConfig::read(self).unwrap_or_default();
                let names_ssh =
                    |name| std::env::var_os(name).is_some_and(|value| !value.is_empty());
                let ssh_in_environment = names_ssh("GIT_SSH_COMMAND") || names_ssh("GIT_SSH");
                NetworkSettings::beside(&config, ssh_in_environment)
            })
        })
    }
}

/// How often a git that runs long lets its caller do something.
const BEAT: Duration = Duration::from_secs(1);

impl Git for GitCommandLine {
    fn run(
        &self,
        args: &[&str],
        input: Option<&[u8]>,
        env: &[(&str, &std::ffi::OsStr)],
    ) -> std::io::Result<GitOutput> {
        self.start(args, input, env, Child::wait_with_output)
    }

    fn run_beating(
        &self,
        args: &[&str],
        input: Option<&[u8]>,
        heartbeat: &dyn Fn(),
    ) -> std::io::Result<GitOutput> {
        let network = self.network_of(args);
        self.start(args, input, &[], |child| {
            let started = Instant::now();
            // Its output is read in a thread, which ends with git: a full pipe would stall it
            let (done, output) = mpsc::channel();
            std::thread::spawn(move || done.send(child.wait_with_output()));
            loop {
                match output.recv_timeout(BEAT) {
                    Ok(output) => return output,
                    Err(RecvTimeoutError::Timeout) => {
                        if network.is_none_or(|n| n.vouches_for(started.elapsed())) {
                            heartbeat();
                        }
                    }
                    Err(RecvTimeoutError::Disconnected) => {
                        return Err(std::io::Error::other("reading git's output panicked"));
                    }
                }
            }
        })
    }
}

impl GitCommandLine {
    /// Starts git and feeds it `input`; `wait` gives what it printed once it ended.
    fn start(
        &self,
        args: &[&str],
        input: Option<&[u8]>,
        env: &[(&str, &std::ffi::OsStr)],
        wait: impl FnOnce(Child) -> std::io::Result<Output>,
    ) -> std::io::Result<GitOutput> {
        let mut command = self.command(args);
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
        let output = wait(child)?;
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

impl crate::GitRepository {
    /// The clone `options.repo` names (or the clone a folder in it belongs to), its databases' writes by
    /// `options.author` or the clone's git user.
    ///
    /// # Errors
    /// [`Error::Transport`](crate::Error::Transport) when it isn't in a git clone, or git can't run.
    pub fn open(options: &crate::RepositoryOptions) -> crate::Result<Self> {
        Self::with_git(
            std::sync::Arc::new(GitCommandLine::new(options.repo.clone())),
            std::sync::Arc::new(crate::store::SqliteDriver),
            options.author.clone(),
        )
    }
}
