//! A database's settings (ADR-006), kept by each replica in its store's `meta` table: they never sync. Written by
//! sidedb alone; a value that doesn't read, which only tampering with the file makes, reads as its default.

use std::time::Duration;

use rusqlite::{Transaction, TransactionBehavior};
use serde_json::{Value as Json, json};

use super::{Store, db};
use crate::{AuthorMode, Error, Result, Settings, SyncMode, SyncPolicy};

/// The `meta` key the settings are kept under, as one JSON object.
const KEY: &str = "settings";

/// A database's settings as its replica keeps them: each one, its default where none was set.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct DatabaseSettings {
    pub(crate) sync: SyncMode,
    pub(crate) policy: SyncPolicy,
    pub(crate) author_mode: AuthorMode,
}

impl DatabaseSettings {
    fn read(text: &str) -> Self {
        let Ok(json) = serde_json::from_str::<Json>(text) else {
            return Self::default();
        };
        let millis = |key: &str| {
            json.get(key)
                .and_then(Json::as_u64)
                .map(Duration::from_millis)
        };
        let mut policy = SyncPolicy::default();
        if let Some(every) = millis("every_ms") {
            policy = policy.every(every);
        }
        if let Some(delay) = millis("after_write_ms") {
            policy = policy.after_write(delay);
        }
        if let Some(cap) = millis("backoff_cap_ms") {
            policy = policy.backoff_cap(cap);
        }
        Self {
            sync: match json.get("sync").and_then(Json::as_str) {
                Some("manual") => SyncMode::Manual,
                _ => SyncMode::Scheduled,
            },
            // One that doesn't hold is the default
            policy: if policy.invalid().is_none() {
                policy
            } else {
                SyncPolicy::default()
            },
            author_mode: match json.get("author").and_then(Json::as_str) {
                Some("name-only") => AuthorMode::NameOnly,
                _ => AuthorMode::Full,
            },
        }
    }

    fn text(&self) -> String {
        let millis = |d: Duration| u64::try_from(d.as_millis()).unwrap_or(u64::MAX);
        json!({
            "sync": match self.sync {
                SyncMode::Scheduled => "scheduled",
                SyncMode::Manual => "manual",
            },
            "every_ms": millis(self.policy.every),
            "after_write_ms": millis(self.policy.after_write),
            "backoff_cap_ms": millis(self.policy.backoff_cap),
            "author": match self.author_mode {
                AuthorMode::Full => "full",
                AuthorMode::NameOnly => "name-only",
            },
        })
        .to_string()
    }
}

impl Store {
    /// The database's settings, as this replica keeps them.
    pub(crate) fn settings(&self) -> Result<DatabaseSettings> {
        Ok(db::meta(&self.conn, KEY)?
            .map(|text| DatabaseSettings::read(&text))
            .unwrap_or_default())
    }

    /// Changes the settings `change` names, and returns them all.
    ///
    /// # Errors
    /// [`Error::InvalidPolicy`] for a schedule that doesn't hold (as [`SyncPolicy`] says), nothing changed; as a
    /// write, for a store that may not write.
    pub(crate) fn update_settings(&mut self, change: &Settings) -> Result<DatabaseSettings> {
        self.writable()?;
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        let current = db::meta(&tx, KEY)?
            .map(|text| DatabaseSettings::read(&text))
            .unwrap_or_default();
        let settings = DatabaseSettings {
            sync: change.sync.unwrap_or(current.sync),
            policy: change.applied_to(current.policy),
            author_mode: change.author_mode.unwrap_or(current.author_mode),
        };
        if let Some(reason) = settings.policy.invalid() {
            return Err(Error::InvalidPolicy(reason));
        }
        db::set_meta(&tx, KEY, &settings.text())?;
        tx.commit()?;
        Ok(settings)
    }
}

#[cfg(test)]
mod tests;
