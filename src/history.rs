//! An item's history as its document keeps it: one commit per write or merge a replica made, read from Loro's change
//! metadata. What a trim (design §4.2) dropped isn't there.

use loro::{ID, LoroDoc};

/// The commits of an item's document, oldest first: by Lamport time, then peer.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct History {
    pub commits: Vec<Commit>,
    /// Whether the document was trimmed: the commits before the trim are gone, their result kept as its state.
    pub trimmed: bool,
}

/// One commit: a write a replica made, as [`Store::put`](crate::Store::put) wrote it.
///
/// Loro may fold a peer's consecutive commits without a message into one, so a commit can hold several writes.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Commit {
    /// The Loro peer that wrote it: a store draws a new one each time it opens (design §3.4).
    pub peer: u64,
    pub lamport: u32,
    /// When it was written, in milliseconds since the Unix epoch, to the second; `None` when the writer didn't record
    /// it (sidedb records it from 0.1).
    pub time: Option<i64>,
    /// The [`Change::message`](crate::Change::message) it was written with.
    pub message: Option<String>,
    /// How many operations it holds.
    pub operations: u32,
}

impl History {
    pub(crate) fn of(doc: &LoroDoc) -> Self {
        let trimmed = doc.is_shallow();
        let since = doc.shallow_since_vv();
        let mut commits = Vec::new();
        for (peer, end) in doc.oplog_vv().iter() {
            let mut counter = since.get(peer).copied().unwrap_or(0);
            while counter < *end {
                let Some(change) = doc.get_change(ID::new(*peer, counter)) else {
                    break;
                };
                commits.push(Commit {
                    peer: *peer,
                    lamport: change.lamport,
                    time: (change.timestamp != 0).then(|| change.timestamp.saturating_mul(1000)),
                    message: change.message.as_deref().map(str::to_owned),
                    operations: u32::try_from(change.len).unwrap_or(u32::MAX),
                });
                let next = change
                    .id
                    .counter
                    .saturating_add(i32::try_from(change.len).unwrap_or(i32::MAX));
                if next <= counter {
                    break;
                }
                counter = next;
            }
        }
        commits.sort_by_key(|commit| (commit.lamport, commit.peer));
        Self { commits, trimmed }
    }
}

#[cfg(test)]
mod tests {
    use loro::ExportMode;

    use super::*;

    fn commit(doc: &LoroDoc, key: &str, message: Option<&str>) {
        doc.get_map("m").insert(key, 1).unwrap();
        if let Some(message) = message {
            doc.set_next_commit_message(message);
        }
        doc.commit();
    }

    #[test]
    fn an_empty_document_has_no_commits() {
        assert_eq!(
            History::of(&LoroDoc::new()),
            History {
                commits: vec![],
                trimmed: false
            }
        );
    }

    #[test]
    fn a_commit_written_without_its_time_has_none() {
        let doc = LoroDoc::new();
        commit(&doc, "a", Some("untimed"));
        let history = History::of(&doc);
        assert_eq!(history.commits.len(), 1);
        assert_eq!(history.commits[0].time, None);
        assert_eq!(history.commits[0].message.as_deref(), Some("untimed"));
    }

    #[test]
    fn a_peers_commits_without_a_message_may_be_folded_into_one() {
        let doc = LoroDoc::new();
        doc.set_record_timestamp(true);
        commit(&doc, "a", None);
        commit(&doc, "b", None);
        commit(&doc, "c", Some("kept apart"));
        let history = History::of(&doc);
        let operations: u32 = history.commits.iter().map(|c| c.operations).sum();
        assert_eq!(operations, 3);
        assert_eq!(
            history.commits.last().unwrap().message.as_deref(),
            Some("kept apart")
        );
    }

    #[test]
    fn a_trimmed_document_keeps_only_the_commits_since_its_trim() {
        let doc = LoroDoc::new();
        commit(&doc, "a", Some("before"));
        commit(&doc, "b", Some("at the trim"));
        let at = doc.oplog_frontiers();
        commit(&doc, "c", Some("after"));
        let trimmed = LoroDoc::new();
        trimmed
            .import(&doc.export(ExportMode::shallow_snapshot(&at)).unwrap())
            .unwrap();
        let history = History::of(&trimmed);
        assert!(history.trimmed);
        let messages: Vec<_> = history
            .commits
            .iter()
            .map(|c| c.message.as_deref())
            .collect();
        assert!(!messages.contains(&Some("before")), "{messages:?}");
        assert_eq!(messages.last(), Some(&Some("after")));
    }
}
