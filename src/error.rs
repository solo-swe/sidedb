//! What a store's operations refuse. Every message is safe to print: names, IDs and positions, never item text.

use crate::{FieldType, ItemId, Kind, LinkId};

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    #[error("no kind {0} in the schema")]
    UnknownKind(Kind),
    #[error("kind {kind} has no field {field}")]
    UnknownField { kind: Kind, field: String },
    #[error("field {field} is {actual:?}, written as {written:?}")]
    FieldTypeMismatch {
        field: String,
        actual: FieldType,
        written: FieldType,
    },
    #[error("kind {kind} has no link relation {rel}")]
    UnknownRelation { kind: Kind, rel: String },
    #[error("a {rel} link may not point to {target}, a {target_kind}")]
    LinkTargetKind {
        rel: String,
        target: ItemId,
        target_kind: Kind,
    },
    #[error("item {item} has no link {link}")]
    UnknownLink { item: ItemId, link: LinkId },
    #[error("no item {0}")]
    ItemNotFound(ItemId),
    /// A [`CommitId`](crate::CommitId) the item's document doesn't hold: never there, or dropped by a trim (design §4.2).
    #[error("item {item} has no commit {commit} (a trim may have dropped it)")]
    UnknownCommit {
        item: ItemId,
        commit: crate::CommitId,
    },
    /// A change to an item a newer application wrote, whose version only an application at `writable_from` or later
    /// may write (design §2.6): it's read, and synced, never written by this one.
    #[error(
        "item {item} is a {kind} at version {item_version}, writable from version {writable_from}: this application's {kind} is version {schema_version}; upgrade it to change the item"
    )]
    NewerItem {
        item: ItemId,
        kind: Kind,
        item_version: u32,
        writable_from: u32,
        schema_version: u32,
    },
    /// A migration step (design §2.6) wrote what a step may not: text, a list entry or a counter change, which two
    /// replicas migrating the same item would each write, or another item than its own. The open or the sync failed,
    /// and nothing of it was written.
    #[error("migrating item {item}, a {kind}, to version {step}: a step may not write {write}")]
    MigrationWrite {
        item: ItemId,
        kind: Kind,
        step: u32,
        write: String,
    },
    /// A migration step's change the schema refuses, as `cause` says: a field the kind lacks, a mismatched type, a link
    /// the kind doesn't allow. The open or the sync failed, and nothing of it was written.
    #[error("migrating item {item}, a {kind}, to version {step}: {cause}")]
    MigrationStep {
        item: ItemId,
        kind: Kind,
        step: u32,
        cause: Box<Error>,
    },
    #[error("text field {field} is {len} characters long: {position} is past its end")]
    TextOutOfRange {
        field: String,
        position: usize,
        len: usize,
    },
    #[error("item {0}'s document has no valid ID, kind or schema versions")]
    MalformedDocument(ItemId),
    #[error("Loro refused the change: {0}")]
    Loro(#[from] loro::LoroError),
    #[error("Loro couldn't export a document: {0}")]
    LoroExport(#[from] loro::LoroEncodeError),
    #[error(transparent)]
    Transport(#[from] crate::TransportError),
    #[error("the store's file: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error(
        "the store's file is in format {found}, written by a later sidedb: this one reads format {supported}"
    )]
    NewerStoreFormat { found: i64, supported: i64 },
    /// The store was written with a later Loro than this sidedb's (design §4.3): it reads the store, and never writes
    /// it, which an older Loro's documents might not be readable by the newer.
    #[error(
        "the store was written with Loro {found}, later than this sidedb's {supported}: it's read, never written; upgrade sidedb to write to it"
    )]
    NewerLoro { found: String, supported: String },
    /// A write to a store opened with [`Store::open_read_only`](crate::Store::open_read_only).
    #[error("the store was opened read-only")]
    ReadOnly,
    /// [`Store::open_read_only`](crate::Store::open_read_only) of a file in an earlier format, which it can't migrate.
    #[error(
        "the store's file is in format {found}, earlier than this sidedb's {current}: open it with Store::open once to upgrade it"
    )]
    OlderStoreFormat { found: i64, current: i64 },
    /// A [`SyncPolicy`](crate::SyncPolicy) [`Store::sync_through`](crate::Store::sync_through) refused, and why.
    #[error("invalid sync policy: {0}")]
    InvalidPolicy(String),
    /// No database of that name in the repository: no application opened one by it there.
    #[error("no database {0} in this repository")]
    DatabaseNotFound(String),
    /// A deletion of a database that is deleted already (design §3.6).
    #[error("database {0} is deleted already: restore it, or write to it")]
    DatabaseDeleted(String),
    /// A restore of a database no deletion is in force for.
    #[error("database {0} isn't deleted: there is nothing to restore")]
    DatabaseNotDeleted(String),
    /// Creating a store's folder, or writing the export, failed.
    #[error("{0}")]
    Io(#[from] std::io::Error),
}

pub type Result<T, E = Error> = std::result::Result<T, E>;
