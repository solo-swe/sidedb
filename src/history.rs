//! An item's history as its document keeps it: one revision per write a replica made, read from Loro's change
//! metadata. What a trim (design §4.2) dropped isn't there.

use std::fmt;
use std::str::FromStr;

use std::collections::BTreeSet;

use loro::{ChangeMeta, ContainerID, Frontiers, ID, IdSpan, JsonMapOp, JsonOpContent, LoroDoc};

use crate::author::Stamp;
use crate::item::{COUNTER_PREFIX, FIELDS, ITEM, LINKS, LIST_PREFIX, TEXT_PREFIX};
use crate::page::{RevisionPlace, page_of};
use crate::{Author, HistoryQuery, ItemId, Page, Position};

/// The revisions of an item a [`HistoryQuery`] asks for, by Lamport time, then peer.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[non_exhaustive]
pub struct History {
    pub revisions: Page<ItemRevision>,
    /// Whether the item was trimmed: the revisions before the trim are gone, their result kept as its state. It's
    /// about the whole history, whichever page this is.
    pub trimmed: bool,
}

/// One revision of an item: a write a replica made to it ([`Items::create`](crate::Items::create), [`Items::update`](
/// crate::Items::update) and the like).
///
/// Writes by one author with one message in one millisecond are one revision: each write's message starts with its
/// stamp, and Loro folds a peer's consecutive changes with one message into one.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[non_exhaustive]
pub struct ItemRevision {
    /// Names it for [`Items::revert`](crate::Items::revert) ([`Revision::Item`]).
    pub id: ItemRevisionId,
    /// The Loro peer that wrote it: a store draws a new one each time it opens (design §3.4).
    pub peer: u64,
    pub lamport: u32,
    /// When it was written, in milliseconds since the Unix epoch (UTC), by its writer's clock: to the millisecond when
    /// the writer recorded its stamp (SDB-39), to the second for one written before; `None` when the writer recorded
    /// no time.
    pub time: Option<i64>,
    /// Who wrote it, as its writer claimed: [`Database::with_author`](crate::Database::with_author)'s author, or the
    /// clone's git user for a [`GitRepository`](crate::GitRepository)'s database. `None` when the writer had none, or
    /// wrote before sidedb recorded one.
    pub author: Option<Author>,
    /// The [`Change::message`](crate::Change::message) it was written with.
    pub message: Option<String>,
    /// How many operations it holds.
    pub operations: u32,
    /// The fields it changed, by name at the store's schema version (a field the version doesn't know, by the key the
    /// document holds it under), in order, one it wrote and set back too; `links` when it changed a link, `deleted` when it set or took away the
    /// tombstone. Only [`Items::history`](crate::Items::history) reads them: `None` elsewhere, and for a revision whose
    /// state before it a trim dropped.
    pub changed: Option<Vec<String>>,
}

/// Names a revision of an item's history (design §4.5) in every replica: its writer's peer and its last operation's
/// counter. Written and read as `<peer>:<counter>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ItemRevisionId {
    pub peer: u64,
    pub counter: i32,
}

impl ItemRevisionId {
    pub(crate) fn id(self) -> ID {
        ID::new(self.peer, self.counter)
    }
}

impl fmt::Display for ItemRevisionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.peer, self.counter)
    }
}

/// As its text, `<peer>:<counter>`.
impl serde::Serialize for ItemRevisionId {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl FromStr for ItemRevisionId {
    type Err = MalformedItemRevisionId;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let (peer, counter) = s.split_once(':').ok_or(MalformedItemRevisionId)?;
        let digits = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
        if !digits(peer) || !digits(counter) {
            return Err(MalformedItemRevisionId);
        }
        Ok(Self {
            peer: peer.parse().map_err(|_| MalformedItemRevisionId)?,
            counter: counter.parse().map_err(|_| MalformedItemRevisionId)?,
        })
    }
}

/// A point in a database's past (ADR-006), read from text: what [`Database::at`](crate::Database::at),
/// [`Database::revert`](crate::Database::revert) and [`Items::revert`](crate::Items::revert) go back to.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Revision {
    /// One of the database's syncs, as [`Database::log`](crate::Database::log) lists them, by its ID (hex digits,
    /// abbreviated or not), or a tag's name: every item as that sync left them.
    Database(String),
    /// One of an item's revisions ([`Items::history`](crate::Items::history)), `<peer>:<counter>`: that item as the
    /// revision left it. A tag's name never holds a `:`.
    Item(ItemRevisionId),
}

impl fmt::Display for Revision {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Database(rev) => f.write_str(rev),
            Self::Item(revision) => revision.fmt(f),
        }
    }
}

impl FromStr for Revision {
    type Err = crate::Error;

    /// # Errors
    /// [`Error::InvalidArgument`](crate::Error::InvalidArgument) for empty text, or text with a `:` that isn't an item's
    /// revision.
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        if s.is_empty() {
            return Err(crate::Error::InvalidArgument(
                "a revision is a sync's ID, a tag's name or an item's <peer>:<counter>".into(),
            ));
        }
        if s.contains(':') {
            return s
                .parse()
                .map(Self::Item)
                .map_err(|e: MalformedItemRevisionId| {
                    crate::Error::InvalidArgument(e.to_string())
                });
        }
        Ok(Self::Database(s.to_owned()))
    }
}

/// An [`ItemRevisionId`]'s text that isn't `<peer>:<counter>`, both decimal, in range.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("not an item's revision: expected <peer>:<counter>")]
pub struct MalformedItemRevisionId;

impl ItemRevision {
    /// The revision `change` is, without what it changed.
    fn of(change: &ChangeMeta) -> Self {
        let (stamp, message) = match change.message.as_deref() {
            Some(message) => Stamp::of_message(message),
            None => (None, None),
        };
        let len = i32::try_from(change.len).unwrap_or(i32::MAX);
        let loro_time = (change.timestamp != 0).then(|| change.timestamp.saturating_mul(1000));
        Self {
            id: ItemRevisionId {
                peer: change.id.peer,
                counter: change.id.counter.saturating_add(len.saturating_sub(1)),
            },
            peer: change.id.peer,
            lamport: change.lamport,
            time: stamp.as_ref().map(|s| s.at).or(loro_time),
            author: stamp.and_then(|s| s.author),
            message: unstamped(message).map(str::to_owned),
            operations: u32::try_from(change.len).unwrap_or(u32::MAX),
            changed: None,
        }
    }

    fn place(&self) -> RevisionPlace {
        RevisionPlace {
            lamport: self.lamport,
            peer: self.peer,
        }
    }
}

impl History {
    /// What `query` asks for of the history of `item`, whose document is `doc`, without what each revision changed.
    ///
    /// # Errors
    /// [`Error::InvalidArgument`](crate::Error::InvalidArgument) for a limit of 0, or a position that isn't in this
    /// item's history in this order.
    pub(crate) fn of(doc: &LoroDoc, item: ItemId, query: &HistoryQuery) -> crate::Result<Self> {
        let mut revisions = revisions_of(doc);
        if query.newest_first {
            revisions.reverse();
        }
        if let Some(position) = &query.after {
            let read = position.in_history(item, query.newest_first)?;
            revisions.retain(|revision| {
                if query.newest_first {
                    revision.place() < read
                } else {
                    revision.place() > read
                }
            });
        }
        let (entries, more) = page_of(query.limit, |limit| {
            if let Some(limit) = limit {
                revisions.truncate(usize::try_from(limit).unwrap_or(usize::MAX));
            }
            Ok(revisions)
        })?;
        let next = entries
            .last()
            .filter(|_| more)
            .map(|last| Position::of_revision(query.newest_first, item, last.place()));
        Ok(Self {
            revisions: Page { entries, next },
            trimmed: doc.is_shallow(),
        })
    }
}

/// Every revision `doc` holds, oldest first, without what each changed.
pub(crate) fn revisions_of(doc: &LoroDoc) -> Vec<ItemRevision> {
    let since = doc.shallow_since_vv();
    let mut revisions = Vec::new();
    for (peer, end) in doc.oplog_vv().iter() {
        let mut counter = since.get(peer).copied().unwrap_or(0);
        while counter < *end {
            let Some(change) = doc.get_change(ID::new(*peer, counter)) else {
                break;
            };
            revisions.push(ItemRevision::of(&change));
            let len = i32::try_from(change.len).unwrap_or(i32::MAX);
            let next = change.id.counter.saturating_add(len);
            if next <= counter {
                break;
            }
            counter = next;
        }
    }
    revisions.sort_by_key(ItemRevision::place);
    revisions
}

/// What `revision` of `doc` changed (design §2.1's layout): the fields, by `name_of` their key; `links`; and `deleted`
/// for the tombstone. Sorted, each once. `None` when the document no longer holds the state before it (a trim dropped
/// it) or holds no such revision.
///
/// Read from the revision's own operations, never by comparing two states, which replays the document for each
/// revision (SDB-65). So a field the revision wrote and set back is among them.
pub(crate) fn changed_in(
    doc: &LoroDoc,
    revision: ItemRevisionId,
    name_of: impl Fn(&str) -> String,
) -> Option<Vec<String>> {
    let change = doc.get_change(revision.id())?;
    if is_trimmed_away(doc, &change.deps) {
        return None;
    }
    let len = i32::try_from(change.len).unwrap_or(i32::MAX);
    let span = IdSpan::new(
        change.id.peer,
        change.id.counter,
        change.id.counter.saturating_add(len),
    );
    let mut changed = BTreeSet::new();
    for op in doc
        .export_json_in_id_span(span)
        .into_iter()
        .flat_map(|change| change.ops)
    {
        let ContainerID::Root { name, .. } = &op.container else {
            continue;
        };
        let map_key = match &op.content {
            JsonOpContent::Map(JsonMapOp::Insert { key, .. } | JsonMapOp::Delete { key }) => {
                Some(key.as_str())
            }
            _ => None,
        };
        match name.as_str() {
            FIELDS => changed.extend(map_key.map(&name_of)),
            LINKS => {
                changed.insert("links".to_owned());
            }
            ITEM if map_key == Some("deleted") => {
                changed.insert("deleted".to_owned());
            }
            other => {
                if let Some(key) = [TEXT_PREFIX, LIST_PREFIX, COUNTER_PREFIX]
                    .iter()
                    .find_map(|prefix| other.strip_prefix(prefix))
                {
                    changed.insert(name_of(key));
                }
            }
        }
    }
    Some(changed.into_iter().collect())
}

/// Whether a trim dropped the state at `version`: Loro's own rule for a version it can no longer show, which it
/// checks inside `LoroDoc::diff` and doesn't export.
pub(crate) fn is_trimmed_away(doc: &LoroDoc, version: &Frontiers) -> bool {
    if !doc.is_shallow() {
        return false;
    }
    let (dropped, trimmed_at) = (doc.shallow_since_vv(), doc.shallow_since_frontiers());
    version.is_empty()
        || version
            .iter()
            .any(|id| dropped.get(&id.peer).is_some_and(|end| id.counter < *end))
        || (version != &trimmed_at && version.iter().any(|id| trimmed_at.contains(&id)))
}

/// The revision that holds the operation `op` of `doc`, without what it changed; `None` when the document lacks it.
pub(crate) fn revision_of(doc: &LoroDoc, op: ID) -> Option<ItemRevision> {
    doc.get_change(op).map(|change| ItemRevision::of(&change))
}

/// The first line sidedb wrote in a commit's message before ADR-004, followed by the writer's kind version.
const STAMP: &str = "sidedb:v";

/// The application's message from a commit's message: without the line sidedb wrote before ADR-004, when it has
/// one. A line sidedb didn't write (a version that isn't decimal, signed or with a leading zero, or past `u32`) is the
/// application's: a message is data from a remote (design §5).
pub(crate) fn unstamped(message: Option<&str>) -> Option<&str> {
    let message = message?;
    let Some(rest) = message.strip_prefix(STAMP) else {
        return Some(message);
    };
    let (number, own) = match rest.split_once('\n') {
        Some((number, own)) => (number, Some(own)),
        None => (rest, None),
    };
    match number.parse::<u32>() {
        Ok(version) if version.to_string() == number => own,
        _ => Some(message),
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
    fn a_revision_is_read_from_text() {
        assert_eq!(
            "abc123".parse::<Revision>().unwrap(),
            Revision::Database("abc123".into())
        );
        assert_eq!(
            "v1.0".parse::<Revision>().unwrap(),
            Revision::Database("v1.0".into())
        );
        let item: Revision = "12:3".parse().unwrap();
        assert_eq!(
            item,
            Revision::Item(ItemRevisionId {
                peer: 12,
                counter: 3
            })
        );
        assert_eq!(item.to_string(), "12:3");
        assert_eq!(Revision::Database("v1".into()).to_string(), "v1");
        for text in ["", "a:b", "1:", ":1"] {
            assert!(
                matches!(
                    text.parse::<Revision>(),
                    Err(crate::Error::InvalidArgument(_))
                ),
                "{text}"
            );
        }
    }

    #[test]
    fn only_the_items_own_containers_name_what_a_commit_changed() {
        // A document no store wrote: a child container, and a root named as the fields' but a list
        let doc = LoroDoc::new();
        let child = doc
            .get_map("other")
            .insert_container("nested", loro::LoroMap::new())
            .unwrap();
        child.insert("x", 1).unwrap();
        doc.get_list(crate::item::FIELDS).push(1).unwrap();
        doc.get_map(crate::item::FIELDS)
            .insert("title", "t")
            .unwrap();
        doc.commit();
        let commit = revisions_of(&doc)[0].id;
        assert_eq!(
            changed_in(&doc, commit, str::to_owned),
            Some(vec!["title".to_owned()])
        );
    }

    #[test]
    fn a_field_a_commit_wrote_and_set_back_is_among_its_changes() {
        let doc = LoroDoc::new();
        let fields = doc.get_map(crate::item::FIELDS);
        fields.insert("title", "a").unwrap();
        doc.set_next_commit_message("first");
        doc.commit();
        fields.insert("title", "b").unwrap();
        fields.insert("title", "a").unwrap();
        doc.set_next_commit_message("there and back");
        doc.commit();
        let last = revisions_of(&doc)[1].id;
        assert_eq!(
            changed_in(&doc, last, str::to_owned),
            Some(vec!["title".to_owned()])
        );
    }

    #[test]
    fn a_commit_the_document_doesnt_hold_changed_nothing_known() {
        let missing = ItemRevisionId {
            peer: 9,
            counter: 3,
        };
        assert_eq!(changed_in(&LoroDoc::new(), missing, str::to_owned), None);
    }

    #[test]
    fn an_empty_document_has_no_revisions() {
        for query in [HistoryQuery::new(), HistoryQuery::new().limit(1)] {
            assert_eq!(
                History::of(&LoroDoc::new(), ItemId::generate(), &query).unwrap(),
                History {
                    revisions: Page {
                        entries: vec![],
                        next: None
                    },
                    trimmed: false
                }
            );
        }
    }

    #[test]
    fn a_revision_written_without_its_time_has_none() {
        let doc = LoroDoc::new();
        commit(&doc, "a", Some("untimed"));
        let history = revisions_of(&doc);
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].time, None);
        assert_eq!(history[0].message.as_deref(), Some("untimed"));
    }

    #[test]
    fn a_peers_commits_without_a_message_may_be_folded_into_one() {
        let doc = LoroDoc::new();
        doc.set_record_timestamp(true);
        commit(&doc, "a", None);
        commit(&doc, "b", None);
        commit(&doc, "c", Some("kept apart"));
        let history = revisions_of(&doc);
        let operations: u32 = history.iter().map(|c| c.operations).sum();
        assert_eq!(operations, 3);
        assert_eq!(
            history.last().unwrap().message.as_deref(),
            Some("kept apart")
        );
    }

    #[test]
    fn the_line_sidedb_wrote_before_adr_004_is_left_out_of_a_message() {
        let cases: [(Option<&str>, Option<&str>); 14] = [
            (None, None),
            (Some("plain"), Some("plain")),
            (Some(""), Some("")),
            (Some("sidedb:v0"), None),
            (Some("sidedb:v3"), None),
            (Some("sidedb:v3\nadd the task"), Some("add the task")),
            (Some("sidedb:v3\n"), Some("")),
            (Some("sidedb:v3\ntwo\nlines"), Some("two\nlines")),
            (Some("sidedb:v4294967295\nx"), Some("x")),
            // Not sidedb's line: the whole message is the application's
            (Some("sidedb:v03\nx"), Some("sidedb:v03\nx")),
            (Some("sidedb:v-1"), Some("sidedb:v-1")),
            (Some("sidedb:v4294967296"), Some("sidedb:v4294967296")),
            (Some("sidedb:vx"), Some("sidedb:vx")),
            (Some("sidedb:v+1"), Some("sidedb:v+1")),
        ];
        for (message, want) in cases {
            assert_eq!(unstamped(message), want, "{message:?}");
        }
    }

    #[test]
    fn a_revisions_message_is_read_without_that_line() {
        let doc = LoroDoc::new();
        commit(&doc, "a", Some("sidedb:v2\nby sidedb"));
        commit(&doc, "b", Some("by hand"));
        let history = revisions_of(&doc);
        let read: Vec<Option<&str>> = history.iter().map(|c| c.message.as_deref()).collect();
        assert_eq!(read, [Some("by sidedb"), Some("by hand")]);
    }

    #[test]
    fn a_revision_id_reads_back_from_its_text_and_nothing_else_does() {
        for id in [
            ItemRevisionId {
                peer: 0,
                counter: 0,
            },
            ItemRevisionId {
                peer: u64::MAX,
                counter: i32::MAX,
            },
            ItemRevisionId {
                peer: 7,
                counter: 12,
            },
        ] {
            assert_eq!(id.to_string().parse::<ItemRevisionId>(), Ok(id));
        }
        assert_eq!(
            ItemRevisionId {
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
            assert_eq!(
                text.parse::<ItemRevisionId>(),
                Err(MalformedItemRevisionId),
                "{text:?}"
            );
        }
        assert_eq!(
            MalformedItemRevisionId.to_string(),
            "not an item's revision: expected <peer>:<counter>"
        );
    }

    #[test]
    fn a_revision_is_named_by_its_peer_and_its_last_operations_counter() {
        let doc = LoroDoc::new();
        doc.set_peer_id(5).unwrap();
        commit(&doc, "a", Some("one op"));
        doc.get_map("m").insert("b", 1).unwrap();
        doc.get_map("m").insert("c", 1).unwrap();
        doc.set_next_commit_message("two ops");
        doc.commit();
        let ids: Vec<ItemRevisionId> = revisions_of(&doc).iter().map(|c| c.id).collect();
        assert_eq!(
            ids,
            [
                ItemRevisionId {
                    peer: 5,
                    counter: 0
                },
                ItemRevisionId {
                    peer: 5,
                    counter: 2
                }
            ]
        );
        assert_eq!(ids[1].id(), ID::new(5, 2));
    }

    #[test]
    fn a_trimmed_document_keeps_only_the_revisions_since_its_trim() {
        let doc = LoroDoc::new();
        commit(&doc, "a", Some("before"));
        commit(&doc, "b", Some("at the trim"));
        let at = doc.oplog_frontiers();
        commit(&doc, "c", Some("after"));
        let trimmed = LoroDoc::new();
        trimmed
            .import(&doc.export(ExportMode::shallow_snapshot(&at)).unwrap())
            .unwrap();
        let history = History::of(&trimmed, ItemId::generate(), &HistoryQuery::new()).unwrap();
        assert!(history.trimmed);
        let messages: Vec<_> = history
            .revisions
            .entries
            .iter()
            .map(|c| c.message.as_deref())
            .collect();
        assert!(!messages.contains(&Some("before")), "{messages:?}");
        assert_eq!(messages.last(), Some(&Some("after")));
    }

    /// A document of `peer`'s with a revision for each message, in order
    fn written(peer: u64, messages: &[&str]) -> LoroDoc {
        let doc = LoroDoc::new();
        doc.set_peer_id(peer).unwrap();
        for message in messages {
            commit(&doc, message, Some(message));
        }
        doc
    }

    fn messages(page: &Page<ItemRevision>) -> Vec<&str> {
        page.entries
            .iter()
            .map(|revision| revision.message.as_deref().unwrap())
            .collect()
    }

    #[test]
    fn a_historys_pages_are_the_whole_of_it_both_ways_whatever_their_size() {
        let doc = written(5, &["1", "2", "3", "4", "5"]);
        let item = ItemId::generate();
        for (query, want) in [
            (HistoryQuery::new(), ["1", "2", "3", "4", "5"]),
            (
                HistoryQuery::new().newest_first(),
                ["5", "4", "3", "2", "1"],
            ),
        ] {
            let whole = History::of(&doc, item, &query).unwrap().revisions;
            assert_eq!((messages(&whole), &whole.next), (want.to_vec(), &None));
            for size in 1..=6 {
                let query = query.clone().limit(size);
                let mut page = History::of(&doc, item, &query).unwrap().revisions;
                let mut read = page.entries.clone();
                while let Some(next) = page.next {
                    assert_eq!(page.entries.len(), size as usize);
                    page = History::of(&doc, item, &query.clone().after(next))
                        .unwrap()
                        .revisions;
                    assert!(!page.entries.is_empty(), "a page of {size} after the last");
                    read.extend(page.entries.clone());
                }
                assert_eq!(read, whole.entries, "pages of {size}");
            }
        }
    }

    #[test]
    fn a_revision_merged_in_between_two_pages_is_read_if_it_sorts_after_the_position() {
        let item = ItemId::generate();
        let doc = written(5, &["1", "2", "3", "4"]);
        // Written apart, at the same Lamport time as "1": before it by its peer, and so before every other
        let other = written(1, &["apart"]);
        let first_page = |query: &HistoryQuery| {
            let page = History::of(&doc, item, query).unwrap().revisions;
            page.next.unwrap()
        };
        let oldest = HistoryQuery::new().limit(2);
        let newest = HistoryQuery::new().newest_first().limit(2);
        let (after_2, after_3) = (first_page(&oldest), first_page(&newest));
        doc.import(&other.export(ExportMode::all_updates()).unwrap())
            .unwrap();
        let rest = History::of(&doc, item, &HistoryQuery::new().after(after_2)).unwrap();
        assert_eq!(messages(&rest.revisions), ["3", "4"]);
        let query = HistoryQuery::new().newest_first().after(after_3);
        let rest = History::of(&doc, item, &query).unwrap();
        assert_eq!(messages(&rest.revisions), ["2", "1", "apart"]);
    }

    #[test]
    fn a_history_trimmed_between_two_pages_goes_on_with_what_is_left() {
        let item = ItemId::generate();
        let doc = written(5, &["1", "2", "3"]);
        let at = doc.oplog_frontiers();
        commit(&doc, "4", Some("4"));
        commit(&doc, "5", Some("5"));
        let position = |query: &HistoryQuery| {
            let page = History::of(&doc, item, query).unwrap().revisions;
            page.next.unwrap()
        };
        let after_1 = position(&HistoryQuery::new().limit(1));
        let after_5 = position(&HistoryQuery::new().newest_first().limit(1));
        let trimmed = LoroDoc::new();
        trimmed
            .import(&doc.export(ExportMode::shallow_snapshot(&at)).unwrap())
            .unwrap();

        let left = History::of(&trimmed, item, &HistoryQuery::new()).unwrap();
        assert!(left.trimmed && left.revisions.entries.len() < 5);
        // The position's own revision is gone: every one left comes after it
        let rest = History::of(&trimmed, item, &HistoryQuery::new().after(after_1)).unwrap();
        assert_eq!(rest, left);
        let query = HistoryQuery::new().newest_first().after(after_5);
        let rest = History::of(&trimmed, item, &query).unwrap();
        let mut want = messages(&left.revisions);
        want.pop();
        want.reverse();
        assert_eq!(messages(&rest.revisions), want);
    }

    #[test]
    fn a_history_refuses_another_items_position_another_orders_and_a_limit_of_0() {
        let doc = written(5, &["1", "2"]);
        let item = ItemId::generate();
        let page = History::of(&doc, item, &HistoryQuery::new().limit(1)).unwrap();
        let next = page.revisions.next.unwrap();
        for (item, query) in [
            (ItemId::generate(), HistoryQuery::new().after(next.clone())),
            (item, HistoryQuery::new().newest_first().after(next)),
            (item, HistoryQuery::new().limit(0)),
        ] {
            assert!(
                matches!(
                    History::of(&doc, item, &query),
                    Err(crate::Error::InvalidArgument(_))
                ),
                "{query:?}"
            );
        }
    }
}
