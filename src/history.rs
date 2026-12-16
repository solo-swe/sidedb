//! An item's history as its document keeps it: one commit per write or merge a replica made, read from Loro's change
//! metadata. What a trim (design §4.2) dropped isn't there.

use std::fmt;
use std::str::FromStr;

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
    /// Names it for [`Store::revert_item`](crate::Store::revert_item).
    pub id: CommitId,
    /// The Loro peer that wrote it: a store draws a new one each time it opens (design §3.4).
    pub peer: u64,
    pub lamport: u32,
    /// When it was written, in milliseconds since the Unix epoch, to the second; `None` when the writer didn't record
    /// it (sidedb records it from 0.1).
    pub time: Option<i64>,
    /// The [`Change::message`](crate::Change::message) it was written with, without sidedb's own first line.
    pub message: Option<String>,
    /// The version of its item's kind the writer's schema had (design §2.6): 0 for a commit that records none.
    pub schema_version: u32,
    /// How many operations it holds.
    pub operations: u32,
}

/// A commit of an item's history (design §4.5): its peer and its last operation's counter, which together name it in
/// every replica's copy of the document. Written and read as `<peer>:<counter>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CommitId {
    pub peer: u64,
    pub counter: i32,
}

impl CommitId {
    pub(crate) fn id(self) -> ID {
        ID::new(self.peer, self.counter)
    }
}

impl fmt::Display for CommitId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.peer, self.counter)
    }
}

impl FromStr for CommitId {
    type Err = MalformedCommitId;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let (peer, counter) = s.split_once(':').ok_or(MalformedCommitId)?;
        let digits = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
        if !digits(peer) || !digits(counter) {
            return Err(MalformedCommitId);
        }
        Ok(Self {
            peer: peer.parse().map_err(|_| MalformedCommitId)?,
            counter: counter.parse().map_err(|_| MalformedCommitId)?,
        })
    }
}

/// A [`CommitId`]'s text that isn't `<peer>:<counter>`, both decimal, in range.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("not a commit ID: expected <peer>:<counter>")]
pub struct MalformedCommitId;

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
                let (schema_version, message) = unstamped(change.message.as_deref());
                let len = i32::try_from(change.len).unwrap_or(i32::MAX);
                commits.push(Commit {
                    id: CommitId {
                        peer: *peer,
                        counter: change.id.counter.saturating_add(len.saturating_sub(1)),
                    },
                    peer: *peer,
                    lamport: change.lamport,
                    time: (change.timestamp != 0).then(|| change.timestamp.saturating_mul(1000)),
                    message: message.map(str::to_owned),
                    schema_version,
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

/// The start of sidedb's line in a commit's message (design §2.6), followed by the version.
const STAMP: &str = "sidedb:v";

/// A commit's message as sidedb writes it: its line with the writer's version, then the application's message.
pub(crate) fn stamped(version: u32, message: Option<&str>) -> String {
    match message {
        Some(message) => format!("{STAMP}{version}\n{message}"),
        None => format!("{STAMP}{version}"),
    }
}

/// The writer's version and the application's message from a commit's message. A message without sidedb's line, or
/// with one sidedb didn't write (a version that isn't decimal, signed or with a leading zero, or past `u32`), is all the
/// application's, at version 0: a message is data from a remote (design §5), and the most a forged one does is
/// misstate its own commit's version.
pub(crate) fn unstamped(message: Option<&str>) -> (u32, Option<&str>) {
    let Some(message) = message else {
        return (0, None);
    };
    let Some(rest) = message.strip_prefix(STAMP) else {
        return (0, Some(message));
    };
    let (number, own) = match rest.split_once('\n') {
        Some((number, own)) => (number, Some(own)),
        None => (rest, None),
    };
    match number.parse::<u32>() {
        Ok(version) if version.to_string() == number => (version, own),
        _ => (0, Some(message)),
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
    fn a_stamped_message_splits_into_the_version_and_the_applications_message() {
        type VersionAndMessage<'a> = (u32, Option<&'a str>);
        let cases: [(Option<&str>, VersionAndMessage); 12] = [
            (None, (0, None)),
            (Some("plain"), (0, Some("plain"))),
            (Some(""), (0, Some(""))),
            (Some("sidedb:v0"), (0, None)),
            (Some("sidedb:v3"), (3, None)),
            (Some("sidedb:v3\nadd the task"), (3, Some("add the task"))),
            (Some("sidedb:v3\n"), (3, Some(""))),
            (Some("sidedb:v3\ntwo\nlines"), (3, Some("two\nlines"))),
            (Some("sidedb:v4294967295\nx"), (u32::MAX, Some("x"))),
            // Not sidedb's line: the whole message is the application's
            (Some("sidedb:v03\nx"), (0, Some("sidedb:v03\nx"))),
            (Some("sidedb:v-1"), (0, Some("sidedb:v-1"))),
            (Some("sidedb:v4294967296"), (0, Some("sidedb:v4294967296"))),
        ];
        for (message, want) in cases {
            assert_eq!(unstamped(message), want, "{message:?}");
        }
        for (version, message) in [(0, None), (7, None), (7, Some("m")), (2, Some("a\nb"))] {
            assert_eq!(
                unstamped(Some(&stamped(version, message))),
                (version, message)
            );
        }
        assert_eq!(unstamped(Some("sidedb:vx")), (0, Some("sidedb:vx")));
        assert_eq!(unstamped(Some("sidedb:v+1")), (0, Some("sidedb:v+1")));
    }

    #[test]
    fn a_commits_version_and_message_are_read_from_its_stamp() {
        let doc = LoroDoc::new();
        commit(&doc, "a", Some(&stamped(2, Some("by sidedb"))));
        commit(&doc, "b", Some("by hand"));
        let history = History::of(&doc);
        let read: Vec<(u32, Option<&str>)> = history
            .commits
            .iter()
            .map(|c| (c.schema_version, c.message.as_deref()))
            .collect();
        assert_eq!(read, [(2, Some("by sidedb")), (0, Some("by hand"))]);
    }

    #[test]
    fn a_commit_id_reads_back_from_its_text_and_nothing_else_does() {
        for id in [
            CommitId {
                peer: 0,
                counter: 0,
            },
            CommitId {
                peer: u64::MAX,
                counter: i32::MAX,
            },
            CommitId {
                peer: 7,
                counter: 12,
            },
        ] {
            assert_eq!(id.to_string().parse::<CommitId>(), Ok(id));
        }
        assert_eq!(
            CommitId {
                peer: 7,
                counter: 12
            }
            .to_string(),
            "7:12"
        );
        for text in [
            "",
            ":",
            "7",
            "7:",
            ":12",
            "7:12:1",
            "a:1",
            "1:b",
            "-1:2",
            "1:-2",
            "+1:2",
            "1: 2",
            "18446744073709551616:0",
            "0:2147483648",
        ] {
            assert_eq!(text.parse::<CommitId>(), Err(MalformedCommitId), "{text:?}");
        }
        assert_eq!(
            MalformedCommitId.to_string(),
            "not a commit ID: expected <peer>:<counter>"
        );
    }

    #[test]
    fn a_commit_is_named_by_its_peer_and_its_last_operations_counter() {
        let doc = LoroDoc::new();
        doc.set_peer_id(5).unwrap();
        commit(&doc, "a", Some("one op"));
        doc.get_map("m").insert("b", 1).unwrap();
        doc.get_map("m").insert("c", 1).unwrap();
        doc.set_next_commit_message("two ops");
        doc.commit();
        let ids: Vec<CommitId> = History::of(&doc).commits.iter().map(|c| c.id).collect();
        assert_eq!(
            ids,
            [
                CommitId {
                    peer: 5,
                    counter: 0
                },
                CommitId {
                    peer: 5,
                    counter: 2
                }
            ]
        );
        assert_eq!(ids[1].id(), ID::new(5, 2));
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
