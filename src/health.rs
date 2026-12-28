//! What a check of a database's health gives (ADR-017).

use serde::Serialize;

use crate::ItemId;

/// What [`Repository::check`](crate::Repository::check) found in a database, and what it looked at.
///
/// It prints as `sidedb doctor` does: a line saying whether the database is sound, one for each finding, and one for what
/// was checked.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct HealthReport {
    /// `None` for one too damaged to say its name, which only [`Repository::check_all`](crate::Repository::check_all)
    /// comes upon.
    pub database: Option<String>,
    /// Errors first, then in the order of the checks. One problem is one finding, with every item it's about.
    pub findings: Vec<HealthFinding>,
    /// Every check, in order, with what it looked at, or why it didn't run.
    pub checks: Vec<CheckSummary>,
}

impl HealthReport {
    /// Whether no finding is an error, whatever the warnings.
    #[must_use]
    pub fn is_sound(&self) -> bool {
        self.count_of(Severity::Error) == 0
    }

    pub(crate) fn count_of(&self, severity: Severity) -> usize {
        self.findings
            .iter()
            .filter(|finding| finding.severity == severity)
            .count()
    }
}

/// A problem a check found.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct HealthFinding {
    pub severity: Severity,
    pub check: HealthCheck,
    /// What is wrong, and what to do about it where there is something to do.
    pub message: String,
    /// Every item it's about; empty when it's about the database.
    pub items: Vec<ItemId>,
}

/// How bad a finding is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub enum Severity {
    /// The database is damaged, wrong, or can't be written.
    Error,
    /// Something to know of, which a sync, an open or a person settles.
    Warning,
}

/// One of the checks, in the order they run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub enum HealthCheck {
    /// The database's file is intact.
    File,
    /// This sidedb reads the database's format and every version of its schema.
    Schema,
    /// Every document reads, and is the item it's stored as.
    Documents,
    /// What lists, searches and derived data are read from is what the documents give.
    Index,
    /// Every link points to an item that is here.
    Links,
    /// Syncing works, and refused nothing.
    Sync,
    /// Every clash is settled.
    Clashes,
}

impl HealthCheck {
    pub(crate) const ALL: [Self; 7] = [
        Self::File,
        Self::Schema,
        Self::Documents,
        Self::Index,
        Self::Links,
        Self::Sync,
        Self::Clashes,
    ];

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::File => "file",
            Self::Schema => "schema",
            Self::Documents => "documents",
            Self::Index => "index",
            Self::Links => "links",
            Self::Sync => "sync",
            Self::Clashes => "clashes",
        }
    }
}

/// What a check looked at.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct CheckSummary {
    pub check: HealthCheck,
    /// How many documents, items or links it looked at; 1 for a check of the database as a whole, 0 for one that didn't
    /// run.
    pub examined: usize,
    /// Why it didn't run: it then says nothing about the database, good or bad.
    pub skipped: Option<String>,
}
