//! The page's live view: a thread follows the tasks' changes feed (`Database::changes`, with `follow`) on a database
//! handle of its own, and records what the page asks for at `GET /api/live`: how many changes it has seen, the sync
//! status, and the last notice. sidedb syncs the tasks on its own schedule while the feed waits.

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use sidedb::SyncSchedule;
use sidedb::SyncStatus;
use sidedb::{ChangesQuery, Database, DatabaseStatus, LoroSqliteDatabase, Update};

use crate::json::Json;
use crate::model;

/// What the watch has seen, for the page.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct WatchState {
    /// Raised at every item changed or set aside, and at a reset: the page reloads its view when it moves.
    pub changes: usize,
    /// The tasks have something to sync with: without it, nothing syncs.
    pub syncing: bool,
    /// The last status the watch read; none before its first.
    pub sync: Option<SyncStatus>,
    /// The last notice's sentence, and how many came: the page shows one it hasn't.
    pub notice: Option<(usize, String)>,
    /// Why the watch stopped, when it did: the page says so, and stops expecting news.
    pub stopped: Option<String>,
}

impl WatchState {
    pub fn record(&mut self, update: &Update) {
        let notice = match update {
            Update::Reset { .. } | Update::Item { .. } | Update::Removed { .. } => {
                self.changes += 1;
                return;
            }
            // Settled: the item's own update says it changed
            Update::Clashes { clashes, .. } if clashes.is_empty() => return,
            Update::Clashes { item, clashes, .. } => {
                let fields: Vec<&str> = clashes.iter().map(|c| c.field.as_str()).collect();
                format!(
                    "both changed {} of {}: one value kept",
                    fields.join(", "),
                    model::short_id(*item)
                )
            }
            Update::Refused { refused, .. } => format!(
                "refused {}: {}",
                model::short_id(refused.item),
                refused.reason
            ),
            Update::SyncFailed { failure, .. } => format!("not synced: {}", failure.message),
            Update::SyncRecovered { .. } => "synced again".to_owned(),
            _ => return,
        };
        let count = self.notice.as_ref().map_or(0, |(n, _)| *n) + 1;
        self.notice = Some((count, notice));
    }

    pub fn record_status(&mut self, status: &DatabaseStatus) {
        self.syncing = status.schedule != SyncSchedule::Never;
        self.sync = Some(status.status.clone());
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

/// Follows the tasks of the repository `repo` on this thread until the database fails.
pub fn run(repo: &Path, state: &Arc<Mutex<WatchState>>) -> anyhow::Result<()> {
    let db = model::open(repo)?;
    let mut since = None;
    loop {
        // The feed ends after 5 quiet seconds, so the status line is that late at most: a sync that brings nothing
        // changes no item
        record_status(&db, state)?;
        let mut query = ChangesQuery::new().follow().timeout(Duration::from_secs(5));
        if let Some(cursor) = since {
            query = query.since(cursor);
        }
        for update in db.changes(&query)? {
            let update = update?;
            since = Some(update.cursor());
            if let Ok(mut state) = state.lock() {
                state.record(&update);
            }
        }
    }
}

fn record_status(db: &LoroSqliteDatabase, state: &Mutex<WatchState>) -> anyhow::Result<()> {
    let status = db.status()?;
    if let Ok(mut state) = state.lock() {
        state.record_status(&status);
    }
    Ok(())
}
