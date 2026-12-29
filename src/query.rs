//! What the index answers: lists filtered by indexed fields, links both ways, and full-text search (design §2.4).

use crate::{ItemId, Kind, LinkId, Position, Scalar};

/// A list of items: of one kind or any, matching every condition on indexed fields and on who wrote them when, in ID
/// order (creation order) unless [`Query::order`] says another.
///
/// Items with the tombstone are left out unless [`Query::with_deleted`] asks for them.
///
/// ```
/// use sidedb::{Order, Query, Scalar};
/// let open_in_s3 = Query::kind("task")
///     .is_in("status", [Scalar::from("todo"), Scalar::from("in_progress")])
///     .eq("sprint", "S3");
/// let adas_latest = Query::kind("task")
///     .last_updated_by("ada@example.com")
///     .order(Order::LastUpdateNewestFirst)
///     .limit(10);
/// ```
#[derive(Debug, Clone, Default)]
pub struct Query {
    pub(crate) kind: Option<Kind>,
    /// An item matches one condition at least of each group.
    pub(crate) conditions: Vec<Vec<Condition>>,
    pub(crate) writes: Vec<(Write, WriteCondition)>,
    pub(crate) with_deleted: bool,
    pub(crate) limit: Option<u32>,
    pub(crate) order: Order,
    pub(crate) after: Option<Position>,
}

/// A condition on an indexed field, for [`Query::any_of`]: what the [`Query`] method of the same name asks for.
#[derive(Debug, Clone)]
pub struct Condition {
    pub(crate) field: String,
    pub(crate) wanted: WantedValue,
}

#[derive(Debug, Clone)]
pub(crate) enum WantedValue {
    Equal(Scalar),
    OneOf(Vec<Scalar>),
    Nothing,
}

impl Condition {
    /// As [`Query::eq`].
    #[must_use]
    pub fn eq(field: impl Into<String>, value: impl Into<Scalar>) -> Self {
        Self {
            field: field.into(),
            wanted: WantedValue::Equal(value.into()),
        }
    }

    /// As [`Query::is_in`].
    #[must_use]
    pub fn is_in(field: impl Into<String>, values: impl IntoIterator<Item = Scalar>) -> Self {
        Self {
            field: field.into(),
            wanted: WantedValue::OneOf(values.into_iter().collect()),
        }
    }

    /// As [`Query::empty`].
    #[must_use]
    pub fn empty(field: impl Into<String>) -> Self {
        Self {
            field: field.into(),
            wanted: WantedValue::Nothing,
        }
    }
}

/// Which of an item's recorded writes a condition is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Write {
    Creation,
    LastUpdate,
}

#[derive(Debug, Clone)]
pub(crate) enum WriteCondition {
    /// Its author's email or name is this.
    By(String),
    /// Its time is at or after the first, and before the second.
    Between(i64, i64),
}

/// A field to order by, and which way: a name alone is ascending.
///
/// Values go numbers first, then strings by their bytes, then lists and maps; a boolean is the number 0 or 1. In text (a
/// schema's JSON, the command's `--order`) it is the name, with `:desc` after it when it's descending.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct SortKey {
    pub(crate) field: String,
    pub(crate) descending: bool,
}

const DESCENDING: &str = ":desc";
/// Written only after a name that itself ends as a direction does.
const ASCENDING: &str = ":asc";

impl SortKey {
    #[must_use]
    pub fn ascending(field: impl Into<String>) -> Self {
        Self {
            field: field.into(),
            descending: false,
        }
    }

    #[must_use]
    pub fn descending(field: impl Into<String>) -> Self {
        Self {
            field: field.into(),
            descending: true,
        }
    }

    /// The key a text names.
    pub(crate) fn read(text: &str) -> Self {
        match (text.strip_suffix(DESCENDING), text.strip_suffix(ASCENDING)) {
            (Some(field), _) => Self::descending(field),
            (None, Some(field)) => Self::ascending(field),
            (None, None) => Self::ascending(text),
        }
    }
}

/// Ascending, whatever the name ends with.
impl From<&str> for SortKey {
    fn from(field: &str) -> Self {
        Self::ascending(field)
    }
}

/// As from a `&str`.
impl From<String> for SortKey {
    fn from(field: String) -> Self {
        Self::ascending(field)
    }
}

/// As its text.
impl serde::Serialize for SortKey {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> serde::Deserialize<'de> for SortKey {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer).map(|text| Self::read(&text))
    }
}

impl std::fmt::Display for SortKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let direction = if self.descending {
            DESCENDING
        } else if self.field.ends_with(DESCENDING) || self.field.ends_with(ASCENDING) {
            ASCENDING
        } else {
            ""
        };
        write!(f, "{}{direction}", self.field)
    }
}

/// The order of a [`Query`]'s items. An item that has nothing to go by comes after the others, in either direction: one
/// that records no time (written before sidedb recorded one), or without a value for a field. Ties go by ID.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[non_exhaustive]
pub enum Order {
    /// By ID: creation order, whichever replica created them.
    #[default]
    Id,
    /// By the time each was created, oldest first.
    Creation,
    /// By the time each was created, newest first.
    CreationNewestFirst,
    /// By the time of each one's latest change, oldest first.
    LastUpdate,
    /// By the time of each one's latest change, newest first.
    LastUpdateNewestFirst,
    /// By fields of the kind, the first one first: see [`Order::by`].
    By(Vec<SortKey>),
}

/// Each order's name, in a [`Position`]'s text and the command's `--order`.
const ORDERS: [(&str, Order); 5] = [
    ("id", Order::Id),
    ("created", Order::Creation),
    ("created:desc", Order::CreationNewestFirst),
    ("last-updated", Order::LastUpdate),
    ("last-updated:desc", Order::LastUpdateNewestFirst),
];

impl Order {
    /// By indexed and derived fields of the query's kind, each its own way.
    ///
    /// A page costs the same wherever it starts when the kind declares an index with these keys
    /// ([`KindSchema::index_by`](crate::KindSchema::index_by)), after any fields the query filters to one value. Without
    /// one the list is the same, and every page sorts all the items.
    ///
    /// A list refuses ([`Error::InvalidArgument`](crate::Error::InvalidArgument)) no keys, a field named twice, a list
    /// field, one that isn't indexed or derived, and a query without a kind.
    ///
    /// ```
    /// use sidedb::{Order, Query, SortKey};
    /// let next_tasks = Query::kind("task")
    ///     .eq("sprint", "S3")
    ///     .order(Order::by([SortKey::descending("ready"), "rank".into(), "number".into()]))
    ///     .limit(50);
    /// ```
    #[must_use]
    pub fn by<K: Into<SortKey>>(keys: impl IntoIterator<Item = K>) -> Self {
        Self::By(keys.into_iter().map(Into::into).collect())
    }

    /// As an error names it.
    pub(crate) fn name(&self) -> String {
        if let Self::By(keys) = self {
            let keys: Vec<String> = keys.iter().map(ToString::to_string).collect();
            return keys.join(",");
        }
        ORDERS
            .iter()
            .find_map(|(name, order)| (order == self).then_some(*name))
            .unwrap_or_default()
            .to_owned()
    }

    /// One of those that go by no field.
    pub(crate) fn named(text: &str) -> Option<Self> {
        ORDERS
            .into_iter()
            .find_map(|(name, order)| (name == text).then_some(order))
    }
}

impl Query {
    /// Every item, of any kind.
    #[must_use]
    pub fn all() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn kind(kind: impl Into<Kind>) -> Self {
        Self {
            kind: Some(kind.into()),
            ..Self::default()
        }
    }

    /// Items whose indexed `field` equals `value`, or is a list with an element that does. Integers and floats compare by
    /// number: `2` matches `2.0`. Null matches as [`Query::empty`].
    ///
    /// ```
    /// use sidedb::Query;
    /// // The tasks with both labels
    /// let both = Query::kind("task").eq("labels", "ui").eq("labels", "urgent");
    /// ```
    #[must_use]
    pub fn eq(self, field: impl Into<String>, value: impl Into<Scalar>) -> Self {
        self.any_of([Condition::eq(field, value)])
    }

    /// Items with nothing in the indexed `field`: no value, null, or an empty list. An item of a kind without the field
    /// isn't one, nor is any item when the field isn't indexed.
    #[must_use]
    pub fn empty(self, field: impl Into<String>) -> Self {
        self.any_of([Condition::empty(field)])
    }

    /// Items whose indexed `field` equals any of `values`, or is a list with an element that does; none matches nothing.
    #[must_use]
    pub fn is_in(self, field: impl Into<String>, values: impl IntoIterator<Item = Scalar>) -> Self {
        self.any_of([Condition::is_in(field, values)])
    }

    /// Items that match at least one of `conditions`, on one field or several: an OR, where the query's other conditions
    /// are all required, another `any_of` too. An item that matches several is listed, and counted, once. No conditions
    /// match nothing, and one on a field that isn't indexed adds nothing to the others.
    ///
    /// ```
    /// use sidedb::{Condition, Query};
    /// // The open tasks of two sprints and of the backlog, which are in no sprint
    /// let planned_or_not = Query::kind("task")
    ///     .eq("status", "open")
    ///     .any_of([
    ///         Condition::is_in("sprint", ["S3".into(), "S4".into()]),
    ///         Condition::empty("sprint"),
    ///     ]);
    /// ```
    #[must_use]
    pub fn any_of(mut self, conditions: impl IntoIterator<Item = Condition>) -> Self {
        self.conditions.push(conditions.into_iter().collect());
        self
    }

    /// Items whose creator's email or name is `who` (SDB-39).
    #[must_use]
    pub fn created_by(mut self, who: impl Into<String>) -> Self {
        self.writes
            .push((Write::Creation, WriteCondition::By(who.into())));
        self
    }

    /// Items whose latest change's author has the email or name `who`.
    #[must_use]
    pub fn last_updated_by(mut self, who: impl Into<String>) -> Self {
        self.writes
            .push((Write::LastUpdate, WriteCondition::By(who.into())));
        self
    }

    /// Items created at or after `start` and before `end`, in milliseconds since the Unix epoch (UTC). An item that
    /// records no time matches none.
    #[must_use]
    pub fn created_between(mut self, start: i64, end: i64) -> Self {
        self.writes
            .push((Write::Creation, WriteCondition::Between(start, end)));
        self
    }

    /// Items whose latest change was written at or after `start` and before `end`, as [`Query::created_between`].
    #[must_use]
    pub fn last_updated_between(mut self, start: i64, end: i64) -> Self {
        self.writes
            .push((Write::LastUpdate, WriteCondition::Between(start, end)));
        self
    }

    #[must_use]
    pub fn order(mut self, order: Order) -> Self {
        self.order = order;
        self
    }

    #[must_use]
    pub fn with_deleted(mut self) -> Self {
        self.with_deleted = true;
        self
    }

    /// At most `limit` items; the [`Page`](crate::Page) they come in says where the rest starts. A list refuses 0.
    #[must_use]
    pub fn limit(mut self, limit: u32) -> Self {
        self.limit = Some(limit);
        self
    }

    /// Only the items after `position`, which a page's [`next`](crate::Page::next) gave. A position made in another
    /// order is refused when the query runs ([`Error::InvalidArgument`](crate::Error::InvalidArgument)).
    #[must_use]
    pub fn after(mut self, position: Position) -> Self {
        self.after = Some(position);
        self
    }
}

/// How many of a query's items have each value of a field ([`Items::count_by`](crate::Items::count_by)).
///
/// ```
/// use sidedb::{CountQuery, Query};
/// let labels_of_s3 = CountQuery::new(Query::kind("task").eq("sprint", "S3"), "labels");
/// ```
#[derive(Debug, Clone)]
pub struct CountQuery {
    pub(crate) items: Query,
    pub(crate) field: String,
    pub(crate) limit: Option<u32>,
    pub(crate) after: Option<Position>,
}

impl CountQuery {
    /// Of every item `items` matches, by `field`, one its kind indexes or derives. `items` names a kind and has no limit
    /// or position; its order makes no difference.
    #[must_use]
    pub fn new(items: Query, field: impl Into<String>) -> Self {
        Self {
            items,
            field: field.into(),
            limit: None,
            after: None,
        }
    }

    /// At most `limit` values; the [`Page`](crate::Page) they come in says where the rest starts. A count refuses 0.
    #[must_use]
    pub fn limit(mut self, limit: u32) -> Self {
        self.limit = Some(limit);
        self
    }

    /// Only the values after `position`, which a page of this field's gave ([`Page::next`](crate::Page::next)). Another
    /// field's is refused when the query runs ([`Error::InvalidArgument`](crate::Error::InvalidArgument)).
    #[must_use]
    pub fn after(mut self, position: Position) -> Self {
        self.after = Some(position);
        self
    }
}

/// A full-text search of the items' searched fields, best match first; items with the tombstone are left out.
///
/// ```
/// use sidedb::SearchQuery;
/// let best_twenty_tasks = SearchQuery::new("loro AND page").kind("task").limit(20);
/// ```
#[derive(Debug, Clone)]
pub struct SearchQuery {
    pub(crate) text: String,
    pub(crate) kind: Option<Kind>,
    pub(crate) limit: u32,
    pub(crate) after: Option<Position>,
}

/// The most matches a search gives when its query sets no limit.
const SEARCH_LIMIT: u32 = 1_000;

impl SearchQuery {
    /// `text` is an [FTS5 query](https://sqlite.org/fts5.html#full_text_query_syntax): words are all required, and
    /// `OR`, `NOT`, `"a phrase"` and `prefix*` work.
    #[must_use]
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            kind: None,
            limit: SEARCH_LIMIT,
            after: None,
        }
    }

    /// Only items of `kind`; without it, a search finds every kind's.
    #[must_use]
    pub fn kind(mut self, kind: impl Into<Kind>) -> Self {
        self.kind = Some(kind.into());
        self
    }

    /// At most `limit` items, 1,000 unless it's set; the [`Page`](crate::Page) they come in says where the rest starts.
    /// A search refuses 0.
    ///
    /// Each page runs the whole search again, as every match is ranked to find the best: to read all the matches of a
    /// common word, use large pages.
    #[must_use]
    pub fn limit(mut self, limit: u32) -> Self {
        self.limit = limit;
        self
    }

    /// Only the matches after `position`, which a page of the search for this same text and kind gave
    /// ([`Page::next`](crate::Page::next)). Another text's or kind's is refused when the search runs
    /// ([`Error::InvalidArgument`](crate::Error::InvalidArgument)).
    #[must_use]
    pub fn after(mut self, position: Position) -> Self {
        self.after = Some(position);
        self
    }
}

/// How an item's history is read: all of it, oldest revision first, unless it says otherwise.
///
/// ```
/// use sidedb::HistoryQuery;
/// let latest_twenty = HistoryQuery::new().newest_first().limit(20);
/// ```
#[derive(Debug, Clone, Default)]
pub struct HistoryQuery {
    pub(crate) newest_first: bool,
    pub(crate) limit: Option<u32>,
    pub(crate) after: Option<Position>,
}

impl HistoryQuery {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn newest_first(mut self) -> Self {
        self.newest_first = true;
        self
    }

    /// At most `limit` revisions; the [`Page`](crate::Page) they come in says where the rest starts. A history
    /// refuses 0.
    #[must_use]
    pub fn limit(mut self, limit: u32) -> Self {
        self.limit = Some(limit);
        self
    }

    /// Only the revisions after `position`, which a page of this item's history gave
    /// ([`Page::next`](crate::Page::next)). Another item's is refused, and one made in the other order
    /// ([`Error::InvalidArgument`](crate::Error::InvalidArgument)).
    #[must_use]
    pub fn after(mut self, position: Position) -> Self {
        self.after = Some(position);
        self
    }
}

/// How a database's log is read: all of it, unless it says otherwise. A log is always newest first.
///
/// ```
/// use sidedb::LogQuery;
/// let latest_twenty = LogQuery::new().limit(20);
/// ```
#[derive(Debug, Clone, Default)]
pub struct LogQuery {
    pub(crate) limit: Option<u32>,
    pub(crate) after: Option<Position>,
}

impl LogQuery {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// At most `limit` syncs; the [`Page`](crate::Page) they come in says where the rest starts. A log refuses 0.
    #[must_use]
    pub fn limit(mut self, limit: u32) -> Self {
        self.limit = Some(limit);
        self
    }

    /// Only the syncs before the one at `position`, which a page of the log gave ([`Page::next`](crate::Page::next)).
    #[must_use]
    pub fn after(mut self, position: Position) -> Self {
        self.after = Some(position);
        self
    }
}

/// Which unsettled clashes to list, by item, then field: every one, unless it says otherwise.
///
/// ```
/// use sidedb::ClashQuery;
/// let first_twenty_of_tasks = ClashQuery::new().kind("task").limit(20);
/// ```
#[derive(Debug, Clone, Default)]
pub struct ClashQuery {
    pub(crate) kind: Option<Kind>,
    pub(crate) item: Option<ItemId>,
    pub(crate) limit: Option<u32>,
    pub(crate) after: Option<Position>,
}

impl ClashQuery {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Only the clashes of items of `kind`.
    #[must_use]
    pub fn kind(mut self, kind: impl Into<Kind>) -> Self {
        self.kind = Some(kind.into());
        self
    }

    /// Only the clashes of the item `id`.
    #[must_use]
    pub fn item(mut self, id: ItemId) -> Self {
        self.item = Some(id);
        self
    }

    /// At most `limit` clashes; the [`Page`](crate::Page) they come in says where the rest starts. A list refuses 0.
    #[must_use]
    pub fn limit(mut self, limit: u32) -> Self {
        self.limit = Some(limit);
        self
    }

    /// Only the clashes after `position`, which a page of clashes gave ([`Page::next`](crate::Page::next)). Another kind
    /// of list's is refused when the query runs ([`Error::InvalidArgument`](crate::Error::InvalidArgument)).
    #[must_use]
    pub fn after(mut self, position: Position) -> Self {
        self.after = Some(position);
        self
    }
}

/// Which end of its links an item is at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    /// Links the item holds, to their targets.
    Outgoing,
    /// Links other items hold to it.
    Incoming,
    /// Both: the links it holds and those held to it, a link of the item to itself once.
    Both,
}

/// A link as the index has it: from the item that holds it to its target.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Edge {
    pub link: LinkId,
    pub rel: String,
    pub from: ItemId,
    pub to: ItemId,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sort_key_is_written_and_read_back_whatever_its_name_ends_with() {
        for (key, text) in [
            (SortKey::ascending("rank"), "rank"),
            (SortKey::descending("rank"), "rank:desc"),
            (SortKey::ascending("a:desc"), "a:desc:asc"),
            (SortKey::descending("a:asc"), "a:asc:desc"),
            (SortKey::from("a:asc".to_owned()), "a:asc:asc"),
        ] {
            assert_eq!(key.to_string(), text);
            assert_eq!(SortKey::read(text), key);
            let json = serde_json::to_string(&key).unwrap();
            assert_eq!(json, format!("\"{text}\""));
            assert_eq!(serde_json::from_str::<SortKey>(&json).unwrap(), key);
        }
        assert_eq!(SortKey::read("rank:asc"), SortKey::ascending("rank"));
        assert!(serde_json::from_str::<SortKey>("5").is_err());
    }
}
