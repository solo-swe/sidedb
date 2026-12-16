//! The page's live view: a thread runs sidedb's `Store::watch` on its own store, which syncs when due, and records
//! what the page asks for at `GET /api/live`: how many changes it has seen, the sync status, and the last notice.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use sidedb::{FolderTransport, GitTransport, SyncPolicy, SyncStatus, Update};

use crate::json::Json;
use crate::model;

/// Where the watch syncs, from the command line.
#[derive(Debug, Clone)]
pub enum SyncTarget {
    Folder(PathBuf),
    /// The repository's `origin`, at `refs/tasks/data`, as the CLI's `--sync` does
    Git,
}

/// What the watch has seen, for the page.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct WatchState {
    /// Raised at every item shown or hidden, and at a reset: the page reloads its view when it moves.
    pub changes: usize,
    /// A remote is configured: without one, nothing syncs.
    pub syncing: bool,
    /// The last status the watch gave; none before its first.
    pub sync: Option<SyncStatus>,
    /// The last notice's sentence, and how many came: the page shows one it hasn't.
    pub notice: Option<(usize, String)>,
    /// Why the watch stopped, when it did: the page says so, and stops expecting news.
    pub stopped: Option<String>,
}

impl WatchState {
    pub fn record(&mut self, update: &Update<'_>) {
        match update {
            Update::Reset | Update::Show { .. } | Update::Hide(_) => self.changes += 1,
            Update::Status { sync, .. } => self.sync = Some((*sync).clone()),
            Update::Notice(notice) => {
                let count = self.notice.as_ref().map_or(0, |(n, _)| *n) + 1;
                self.notice = Some((count, notice.to_string()));
            }
            _ => {}
        }
    }

    pub fn to_json(&self) -> Json {
        let millis = |t: Option<i64>| t.map_or(Json::Null, Json::from);
        let sync = self.sync.as_ref().map_or(Json::Null, |s| {
            Json::object([
                ("last_success", millis(s.last_success)),
                (
                    "failures",
                    usize::try_from(s.failures).unwrap_or(usize::MAX).into(),
                ),
                (
                    "failure",
                    s.last_failure
                        .as_ref()
                        .map_or(Json::Null, |f| f.message.clone().into()),
                ),
                ("next_due", millis(s.next_due)),
                ("pending_writes", s.pending_writes.into()),
            ])
        });
        Json::object([
            ("changes", self.changes.into()),
            ("syncing", self.syncing.into()),
            ("sync", sync),
            (
                "notice",
                self.notice.as_ref().map_or(Json::Null, |(n, text)| {
                    Json::object([("n", (*n).into()), ("text", text.clone().into())])
                }),
            ),
            (
                "stopped",
                self.stopped.clone().map_or(Json::Null, Json::from),
            ),
        ])
    }
}

/// Watches the tasks of the repository `repo` on this thread until the store fails, syncing through `target` when
/// it's given.
pub fn run(
    repo: &Path,
    target: Option<SyncTarget>,
    state: &Arc<Mutex<WatchState>>,
) -> anyhow::Result<()> {
    let mut store = model::open(repo)?;
    match target {
        Some(SyncTarget::Folder(folder)) => {
            store.sync_through(FolderTransport::new(folder), SyncPolicy::default())?;
        }
        Some(SyncTarget::Git) => store.sync_through(
            GitTransport::new(repo, "origin", "refs/tasks/data")?.with_message("tasks: sync"),
            SyncPolicy::default(),
        )?,
        None => {}
    }
    // A sync that brings nothing doesn't end a wait, so the wait's length is how late the status line may be
    store
        .watching()
        .timeout(Duration::from_secs(5))
        .watch(|update| {
            if let Ok(mut state) = state.lock() {
                state.record(&update);
            }
        })?;
    Ok(())
}
