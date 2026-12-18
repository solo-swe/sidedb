//! A database's settings (ADR-006): how it syncs on its own, and how much of its author its writes record. Each
//! replica keeps its own, in its local store: they never sync.

use std::time::Duration;

use crate::{Author, SyncPolicy};

/// Whether a database syncs on its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SyncMode {
    /// When a sync is due by its policy, inside its methods: what a database does unless told otherwise.
    #[default]
    Scheduled,
    /// Only when asked ([`Database::sync`](crate::api::Database::sync)).
    Manual,
}

/// How much of its author a database's writes record. An author syncs to every replica and is never purged
/// (design §3.6): a person who would rather not share an email records the name alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthorMode {
    /// The name and the email.
    #[default]
    Full,
    /// The name alone.
    NameOnly,
}

impl AuthorMode {
    /// What of `author` a write records.
    #[must_use]
    pub fn of(self, author: &Author) -> Author {
        match self {
            Self::Full => author.clone(),
            Self::NameOnly => Author::new(author.name.clone()),
        }
    }
}

/// A change to a database's settings ([`Database::update`](crate::api::Database::update)): what it names changes,
/// and the rest stays as it is.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Settings {
    pub(crate) sync: Option<SyncMode>,
    pub(crate) every: Option<Duration>,
    pub(crate) after_write: Option<Duration>,
    pub(crate) backoff_cap: Option<Duration>,
    pub(crate) author_mode: Option<AuthorMode>,
}

impl Settings {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn sync(mut self, mode: SyncMode) -> Self {
        self.sync = Some(mode);
        self
    }

    /// The interval between scheduled syncs ([`SyncPolicy::every`]).
    #[must_use]
    pub fn sync_every(mut self, interval: Duration) -> Self {
        self.every = Some(interval);
        self
    }

    /// How long after a write a scheduled sync is due ([`SyncPolicy::after_write`]).
    #[must_use]
    pub fn sync_after_write(mut self, delay: Duration) -> Self {
        self.after_write = Some(delay);
        self
    }

    /// The longest interval backing off after failures reaches ([`SyncPolicy::backoff_cap`]).
    #[must_use]
    pub fn backoff_cap(mut self, cap: Duration) -> Self {
        self.backoff_cap = Some(cap);
        self
    }

    #[must_use]
    pub fn author_mode(mut self, mode: AuthorMode) -> Self {
        self.author_mode = Some(mode);
        self
    }

    /// `policy` with what this changes of it.
    pub(crate) fn applied_to(&self, mut policy: SyncPolicy) -> SyncPolicy {
        if let Some(every) = self.every {
            policy = policy.every(every);
        }
        if let Some(delay) = self.after_write {
            policy = policy.after_write(delay);
        }
        if let Some(cap) = self.backoff_cap {
            policy = policy.backoff_cap(cap);
        }
        policy
    }
}
