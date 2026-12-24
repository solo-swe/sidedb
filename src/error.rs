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
    /// A clash to settle that isn't there as it was listed ([`Clashes::settle`](crate::Clashes::settle)): another side
    /// arrived, or it's settled. Nothing was written: the clash as it is now is for the person to look at.
    #[error("the clash {0} changed or is settled since it was listed: list the clashes again")]
    ClashChanged(crate::ClashId),
    /// A revision of the item it doesn't hold: never there, or dropped by a trim (design §4.2).
    #[error("item {item} has no revision {revision} (a trim may have dropped it)")]
    UnknownRevision {
        item: ItemId,
        revision: crate::ItemRevisionId,
    },
    /// A lens (ADR-004) whose operation number `op`, from 0, doesn't apply to the version before it, as `reason` says.
    #[error("schema version {version}: the lens's operation {op} is refused: {reason}")]
    LensRefused {
        version: String,
        op: usize,
        reason: String,
    },
    /// An expression of a kind's (ADR-005), for its derived field or event `name`, that a schema update
    /// ([`Schema::update`](crate::Schema::update), `sidedb schema update`) refuses, as `reason` says: it doesn't compile, it's past a limit, or it reads a name that
    /// is neither `item`, `neighbors` nor CEL's.
    #[error("kind {kind}, {name}: the expression is refused: {reason}")]
    ExpressionRefused {
        kind: String,
        name: String,
        reason: String,
    },
    /// A schema file, or a version a remote holds, that isn't one: JSON that doesn't parse as a schema change, or too
    /// large.
    #[error("not a schema: {0}")]
    MalformedSchema(String),
    /// A change in JSON ([`Change::from_json`](crate::Change::from_json)) that isn't one; `line` is its line in what
    /// [`Items::import`](crate::Items::import) read, from 1.
    #[error("not a change{}: {reason}", line.map(|n| format!(" at line {n}")).unwrap_or_default())]
    MalformedChange { line: Option<usize>, reason: String },
    /// A schema change naming a parent version the database doesn't have.
    #[error("the database has no schema version {0}")]
    UnknownSchemaVersion(crate::VersionId),
    /// A schema change without a parent, on a database whose schema has several heads (concurrent changes): it names
    /// the one it changes.
    #[error("the database's schema has several heads, {}: name the parent", .0.iter().map(ToString::to_string).collect::<Vec<_>>().join(", "))]
    SeveralSchemaHeads(Vec<crate::VersionId>),
    /// A lens for a database with no schema yet, or a first schema for one that has one.
    #[error("{0}")]
    SchemaChangeRefused(String),
    /// A schema change whose lens doesn't lead to the kinds it says it does.
    #[error("the lens leads to other kinds than the change gives: {0}")]
    SchemaMismatch(String),
    /// The database keeps schema versions this sidedb can't read: it reads the database at the versions it knows, and
    /// never writes it (ADR-004). A later sidedb may have written them, or one from before a format change this sidedb
    /// doesn't read (before 1.0, §4.3), or someone who forged them.
    #[error(
        "the database's schema has {0} version(s) this sidedb can't read: it's read, never written. A later sidedb may have written them (upgrade sidedb), or one from before a format change (before 1.0: create the database again)"
    )]
    UnreadableSchema(usize),
    #[error("text field {field} is {len} characters long: {position} is past its end")]
    TextOutOfRange {
        field: String,
        position: usize,
        len: usize,
    },
    #[error("item {0}'s document has no valid ID or kind")]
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
    /// A write or a sync of a database read as it was ([`Database::at`](crate::Database::at)).
    #[error("the store was opened read-only")]
    ReadOnly,
    /// A database whose file is in an earlier format, read without opening it ([`Repository::databases`](
    /// crate::Repository::databases)): reading can't migrate it.
    #[error(
        "the store's file is in format {found}, earlier than this sidedb's {current}: open the database once to upgrade it"
    )]
    OlderStoreFormat { found: i64, current: i64 },
    /// A [`SyncPolicy`](crate::SyncPolicy) [`Database::update`](crate::Database::update) refused, and why.
    #[error("invalid sync policy: {0}")]
    InvalidPolicy(String),
    /// No database of that name in the repository: no application opened one by it there.
    #[error("no database {0} in this repository")]
    DatabaseNotFound(String),
    /// A database asked for without a name, in a repository with no default (ADR-006): nothing is guessed.
    #[error("name a database, or set a default one (sidedb db set-default <name>)")]
    NoDefaultDatabase,
    /// An argument a method refuses, and why: a value no conversion makes sense of (a zero width, a malformed flag).
    #[error("{0}")]
    InvalidArgument(String),
    /// A database created with a name the repository keeps already.
    #[error("database {0} exists already")]
    DatabaseExists(String),
    /// A sync of a database the clone doesn't hold, and its remote doesn't share either.
    #[error("no database {0} in this repository, and none shared by the one it syncs with")]
    DatabaseNotShared(String),
    /// A sync of a database whose remote isn't one of the clone's: `origin`, or the one
    /// `git config sidedb.<database>.remote` names.
    #[error(
        "{database} can't sync: this clone has no remote {remote} (`git config sidedb.{database}.remote` names another)"
    )]
    NoRemote { database: String, remote: String },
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
