//! sidedb: a local-first item store, synced with Loro CRDTs over git refs.
//!
//! Each item is a [Loro](https://loro.dev) document: an ID, a kind, fields and links, with its history, merged with any
//! other replica's changes, and indexed, with full-text search. The design is in the repository,
//! <https://github.com/solo-swe/sidedb> (`docs/design.md`); the shape of the API in its ADR-006.
//!
//! # The shape
//!
//! A [`Repository`] keeps databases by name. Each is a [`Database`], whose items, clashes, schema and events are
//! handles of their own: [`Database::items`] ([`Items`]), [`Database::clashes`] ([`Clashes`]), [`Database::schema`]
//! ([`Schema`]) and [`Database::events`] ([`Events`]). Two repositories hand out the same [`LoroSqliteDatabase`]:
//!
//! - [`GitRepository`], a git clone: sidedb keeps each database in the clone's git folder, out of the working tree, and
//!   syncs it through the clone's remote. Where, and in what form, is sidedb's own and changes between releases: read
//!   the items through the API, never its files.
//! - [`InMemoryRepository`], nothing on disk, for unit tests: its replicas ([`InMemoryRepository::replica`]) sync with
//!   each other in memory.
//!
//! The `sidedb` command (the `sidedb-cli` crate) is the same tree: a group is a handle, a subcommand its method
//! (`sidedb item list`, `sidedb schema show`).
//!
//! ```
//! use sidedb::{
//!     Change, Database, FieldType, InMemoryRepository, Items, Kind, KindSchema, Repository, SchemaChange, Value,
//! };
//!
//! let schema = SchemaChange::first().kind(
//!     "task",
//!     KindSchema::new().field("title", FieldType::Scalar).field("description", FieldType::Text),
//! );
//! let repo = InMemoryRepository::new(); // or GitRepository::open(&RepositoryOptions::new("."))
//! let db = repo.create_with("tasks").schema(&schema).build()?; // later: repo.database("tasks")?
//! let id = db.items().create(
//!     &Kind::new("task"),
//!     &Change::new().set("title", "Sign-in page").set_text("description", "Signs people in."),
//! )?;
//! let task = db.items().show(&[id])?.next().expect("just written")?;
//! assert_eq!(task.field("description"), Some(&Value::Text("Signs people in.".into())));
//! # Ok::<(), sidedb::Error>(())
//! ```
//!
//! # The model
//!
//! - **An item** has an [`ItemId`] (a UUID v7, ordered by creation), a [`Kind`] set when it's created, fields and
//!   links. Deleting it sets a tombstone ([`Items::delete`]): its document stays, so a deletion merges like any edit
//!   and can be undone ([`Items::restore`]).
//! - **A field** is one of four types ([`FieldType`]):
//!   - a scalar ([`Scalar`]), the last write winning;
//!   - text, merged character by character;
//!   - a list, appended to from every side;
//!   - a counter, whose increments add up.
//! - **A link** is a typed edge to another item, with its own [`LinkId`], so links two replicas add are both kept.
//! - **The schema** says which kinds exist and which fields and links each has, and which are indexed and searched. A
//!   write it doesn't allow is refused. Fields a newer schema wrote are carried through untouched.
//! - **The schema lives in the database** (ADR-004): its versions are kept with the data and synced with it, each
//!   version after the first a [`Lens`] from the one before (a kind or field added, dropped, renamed, or converted from
//!   one type to another). An application opens the database at its own version ([`Database::at_schema`]), and every
//!   item reads at that version, whichever wrote it: items are translated as they're read, never rewritten, so
//!   applications at different versions share a database and all go on writing it. [`Schema::update`] adds a version.
//!   [The schema guide](https://github.com/solo-swe/sidedb/blob/main/docs/SideDBSchemaGuide.md) has every operation,
//!   what each reader sees, recommendations and examples.
//! - **A [`Change`]** is one revision of its item: its fields, links and an optional message, kept in the item's
//!   [`History`].
//! - **Derived data** (ADR-005): fields and [`Event`]s computed from an item and its linked neighbors, after every
//!   write and merge, by CEL expressions the schema holds ([`KindSchema::derived`], [`KindSchema::event`]), which
//!   sidedb evaluates wherever the database is opened. They're stored in the index, never in the document, so every
//!   replica derives the same.
//!
//! # Sync
//!
//! Sync is sidedb's: an application needn't sync a database itself. Each method syncs first when a sync is due by the
//! database's schedule ([`SyncPolicy`]: every minute, soon after a write, backing off up to 15 minutes while the remote
//! fails). A failed one doesn't fail the call: [`Database::status`] says what the remote said.
//!
//! An application that would rather decide opens the database with [`SyncControl::Manual`]
//! ([`Repository::database_with`]): that handle syncs only when asked, by [`Database::sync`] (if a sync is due) or
//! [`Database::sync_with`] (now, with [`SyncOptions::now`]). [`Database::update`] changes the schedule for every handle
//! and process, or makes the database itself sync only when asked ([`Settings`]).
//!
//! - A sync pulls what the remote has that the database lacks, merges it, and pushes what the database has that the
//!   remote lacks, by version vectors.
//! - Everything a remote returns is untrusted. A document is checked before its import: its size, its header, and that
//!   it is the item it's stored as. A bad one is refused and reported in [`SyncReport::refused`], and the sync goes on.
//! - Two replicas' changes always merge. Where both wrote the same scalar field since they last agreed, one value is
//!   kept (Loro's choice: the later Lamport time, then the higher peer), and the field has a [`Clash`]. A rule in the
//!   schema ([`KindSchema::resolve`], a CEL expression) may settle it by choosing one of the values: the replica whose
//!   sync finds the clash writes the choice as its own change, which is pushed like any other. One no rule settles is
//!   for a person: every replica lists it ([`Clashes::list`]), until someone writes the field again or settles it
//!   ([`Clashes::settle`]).
//! - Each database writes as a new random Loro peer each time it opens. Two writers sharing a peer would corrupt a
//!   document.
//!
//! # What changed
//!
//! [`Database::changes`] is one feed of what an application must not miss: each item as it changes, its unsettled
//! clashes, documents a sync refused, and sync failures, each an [`Update`] at a cursor to read on from. Every write,
//! merge and resolve goes in a change log in the database, so it carries another process's writes too. With
//! [`ChangesQuery::follow`] the feed waits for each next change, syncing whenever one is due; sidedb starts no threads:
//! the caller's thread waits.
//!
//! ```
//! use sidedb::{
//!     Change, ChangesQuery, Database, FieldType, InMemoryRepository, Items, Kind, KindSchema, Repository,
//!     SchemaChange, Update,
//! };
//!
//! let schema = SchemaChange::first().kind("task", KindSchema::new().field("title", FieldType::Scalar));
//! let db = InMemoryRepository::new().create_with("tasks").schema(&schema).build()?;
//! let id = db.items().create(&Kind::new("task"), &Change::new().set("title", "Sign-in page"))?;
//! let updates = db.changes(&ChangesQuery::new())?.collect::<Result<Vec<_>, _>>()?;
//! assert!(matches!(&updates[0], Update::Reset { .. }));
//! assert!(matches!(&updates[1], Update::Item { item, .. } if item.id() == id));
//! // An application keeps the last cursor, and reads on from it: ChangesQuery::new().since(cursor)
//! let cursor = updates[1].cursor();
//! assert_eq!(db.changes(&ChangesQuery::new().since(cursor))?.count(), 0);
//! # Ok::<(), sidedb::Error>(())
//! ```
//!
//! # Trimming
//!
//! There's no archive: an item's history is trimmed instead (design §4.2).
//!
//! - The remote records, for each replica, the last revision of the database it merged whole.
//! - At a push, a document larger than 1 MiB, or one [`Items::trim`] asked for, is trimmed to a shallow snapshot. The
//!   snapshot is only at a version every replica recorded in the last 90 days holds. Its state and every change after
//!   the trim are kept, and with them its unsettled clashes, unless the document is larger than 8 MiB.
//! - A replica unseen for longer is dropped from the record ([`SyncReport::dropped_replicas`]). If it comes back with
//!   edits from before a trim, they are refused as [`Refusal::TooFarBehind`] and stay on that replica, never lost
//!   silently.
//!
//! # The encoding caveat
//!
//! Loro doesn't promise that one 1.x reads what a later 1.x wrote, so sidedb pins `loro` at an exact version.
//!
//! - Documents written by each pinned version are kept as test fixtures, and every later sidedb must read them.
//! - The database and the git ref record the Loro version that wrote them. A sidedb with an older Loro reads them,
//!   and refuses to write with [`Error::NewerLoro`] (or [`TransportError::NewerLoro`]) until it's upgraded.
//!
//! # Deleting a database
//!
//! [`Database::delete`] deletes a database, and [`Database::restore`] undoes its latest deletion;
//! [`Repository::databases`] lists them. They are changes like any other: the next sync carries them to every
//! replica. A deletion sets the items aside, never removing them: a replica first adds what it hadn't pushed, and a
//! restore brings everything back with every change made to it. The feed says each item is removed, then changed
//! again. Nothing in sidedb purges data: it stays in the replicas and in the git history sync shares.
//!
//! # The past
//!
//! [`Database::at`] reads the database as it was at a [`Revision`] of its shared history (a sync, or a tag), every
//! document checked as a sync checks what it pulls; [`Database::log`] lists the syncs, and [`Items::history`] an item's
//! revisions. [`Database::revert`] and [`Items::revert`] set items back to a revision, as forward changes that merge
//! with everyone else's. An undo of one change is the application's to build, from these (ADR-007).
//!
//! # Items as JSON
//!
//! An [`Item`] serializes as one JSON object, which is what the command prints with `--json`, one line per item:
//!
//! ```json
//! {"id":"…","kind":"task","deleted":false,"schema_version":"0750c76c61e0ee80aea174a8425203e0","created_by":{"name":"Ada Lovelace","email":"ada@example.com"},"created_at":1765843200000,"last_updated_by":{"name":"Bob","email":null},"last_updated_at":1765843260000,"fields":{"title":"…","votes":2.0},"links":[{"id":"…","rel":"depends_on","target":"…","attrs":{}}],"derived":{"open_subtasks":1}}
//! ```
//!
//! - `created_by` and `last_updated_by` are who wrote the item first and last ([`Author`], [`Database::with_author`]):
//!   `email` is `null` when the author gave none or the database records names only ([`AuthorMode`]), and the whole
//!   is `null` when the item records none. `created_at` and `last_updated_at` are their times, UTC milliseconds since
//!   the Unix epoch, or `null`. They are what the writer claimed: see the design's §5.
//! - A field's value is its JSON: a scalar as itself, text as a string, a list as an array, a counter as a number.
//!   The schema says which. A float that isn't finite is `null`.
//! - Its fields are as the database's schema version reads them; `schema_version` is the version the item was last
//!   written at ([`VersionId`]), `null` when it records none.
//! - `derived` is what the schema derives for it, a boolean as 1 or 0.

mod author;
mod change;
mod changes;
mod clash;
pub mod cli;
mod clock;
mod derive;
mod encoding;
mod error;
mod expression;
mod history;
mod item;
mod output;
mod page;
mod query;
mod repository;
mod schema;
mod settings;
mod store;
mod sync;
mod value;

pub use author::Author;
pub use change::Change;
pub use changes::{ChangeSource, Cursor, MalformedCursor, SyncFailure, SyncPolicy, SyncStatus};
pub use clash::{Clash, ClashId, ClashSide, MalformedClashId};
pub(crate) use derive::{DerivedData, Neighbor};
pub use derive::{Event, EventQuery, Width};
pub use error::{Error, Result};
pub use history::{History, ItemRevision, ItemRevisionId, MalformedItemRevisionId, Revision};
pub use item::{Item, ItemId, Link, LinkId, ReplicaId};
pub use page::{MalformedPosition, Page, Position};
pub use query::{
    ClashQuery, CountQuery, Direction, Edge, HistoryQuery, LogQuery, Order, Query, SearchQuery,
    SortKey,
};
pub use repository::{
    ChangesQuery, Clashes, Database, DatabaseBuilder, DatabaseInfo, DatabaseStatus, EventCount,
    Events, GitRepository, InMemoryRepository, Items, LoroSqliteDatabase, NewDatabaseBuilder,
    Repository, RepositoryOptions, Schema, SyncControl, SyncOptions, Update, ValueCount,
};
pub use schema::{
    Aggregate, EventRule, FieldType, Kind, KindSchema, Lens, MalformedVersionId, Mapping,
    SchemaChange, SchemaDescription, SchemaVersion, VersionId,
};
pub use settings::{AuthorMode, Settings, SyncMode};
pub use store::{DatabaseSummary, RevertReport, SyncSchedule};
pub use sync::{
    DatabaseRevision, Refusal, RefusedItem, RevisionRefusal, SyncReport, TransportError,
};
pub use value::{Scalar, Value};

/// The engine under a database, for the fuzzer alone (design §5, S9): cargo-fuzz builds with `--cfg fuzzing`, and no
/// other build has this module. A store, a schema given in code, and the transport a sync reads from, so a fuzz target
/// hands the import whatever bytes it makes. No API: it changes with the engine. The mobile spike
/// (`spikes/mobile/`) plugs its own transports in through it too.
#[cfg(fuzzing)]
#[doc(hidden)]
pub mod fuzzing {
    pub use crate::schema::Schema;
    pub use crate::store::Store;
    pub use crate::sync::{RemoteItem, ReplicaRecord, SyncLimits, Transport, Version};
}

#[cfg(test)]
mod database_tests {
    #[test]
    fn bundled_sqlite_has_fts5() {
        let db = rusqlite::Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE VIRTUAL TABLE t USING fts5(body);
             INSERT INTO t(body) VALUES ('an item synced over git');",
        )
        .unwrap();
        let hits: i64 = db
            .query_row("SELECT count(*) FROM t WHERE t MATCH 'synced'", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(hits, 1);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn loro_is_pinned_at_an_exact_version() {
        let manifest = include_str!("../Cargo.toml");
        assert!(
            manifest.lines().any(|line| line.starts_with("loro = \"=")),
            "loro must stay pinned at an exact version (design §4.3)"
        );
    }
}
