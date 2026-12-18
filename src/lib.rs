//! sidedb: a local-first item store, synced with Loro CRDTs over git refs.
//!
//! Each item is a [Loro](https://loro.dev) document: an ID, a kind, fields and links, with its history, merged with any
//! other replica's changes, and indexed, with full-text search. Replicas meet through a [`Transport`]: a git ref
//! ([`GitTransport`]) or a shared folder ([`FolderTransport`]). The design is in the repository,
//! <https://github.com/solo-swe/sidedb> (`docs/design.md`).
//!
//! An application opens the store of a git repository by its own name, [`Store::open_in_repository`]; sidedb keeps it
//! in the clone's git folder, out of the working tree. Where, and in what form, is sidedb's own and changes between
//! releases: read the items through [`Store`], never its files.
//!
//! ```
//! use sidedb::{Change, FieldType, KindSchema, Schema, Store, Value};
//!
//! let schema = Schema::new().kind(
//!     "task",
//!     KindSchema::new().field("title", FieldType::Scalar).field("description", FieldType::Text),
//! );
//! let mut store = Store::in_memory(schema)?; // or Store::open_in_repository(".", "myapp", schema)
//! let id = store.put(Change::create("task").set("title", "Sign-in page").set_text("description", "Signs people in."))?;
//! let task = store.get(id)?.expect("just written");
//! assert_eq!(task.field("description"), Some(&Value::Text("Signs people in.".into())));
//! # Ok::<(), sidedb::Error>(())
//! ```
//!
//! # The model
//!
//! - **An item** has an [`ItemId`] (a UUID v7, ordered by creation), a [`Kind`] set when it's created, fields and
//!   links. Deleting it sets a tombstone ([`Change::delete`]): its document stays, so a deletion merges like any edit
//!   and can be undone ([`Change::restore`]).
//! - **A field** is one of four types ([`FieldType`]):
//!   - a scalar ([`Scalar`]), the last write winning;
//!   - text, merged character by character;
//!   - a list, appended to from every side;
//!   - a counter, whose increments add up.
//! - **A link** is a typed edge to another item, with its own [`LinkId`], so links two replicas add are both kept.
//! - **A schema** ([`Schema`]) says which kinds exist and which fields and links each has, and which are indexed and
//!   searched. A write it doesn't allow is refused. Fields a newer schema wrote are carried through untouched.
//! - **The schema lives in the database** (ADR-004): its versions are kept with the data and synced with it, each
//!   version after the first a [`Lens`] from the one before (a kind or field added, dropped, renamed, or converted from
//!   one type to another). An application opens the database at its own version, and every item reads at that
//!   version, whichever wrote it: items are translated as they're read, never rewritten, so applications at different
//!   versions share a database and all go on writing it. [`Store::set_schema`] and
//!   [`Store::set_schema_in_repository`] add a version without one; [`Schema::stored`] opens at the database's own.
//!   [The schema guide](https://github.com/solo-swe/sidedb/blob/main/docs/SideDBSchemaGuide.md) has every operation,
//!   what each reader sees, recommendations and examples.
//! - **A [`Change`]** is one commit: its fields, links and an optional message, kept in the item's [`History`].
//! - **Derived data**: fields and [`Event`]s computed from an item and its linked neighbors, after every write and
//!   merge, by CEL expressions the schema holds ([`KindSchema::derived`], [`KindSchema::event`]), which sidedb
//!   evaluates wherever the database is opened. They're stored in the index, never in the document, so every replica
//!   derives the same.
//!
//! # The merge
//!
//! [`Store::sync`] pulls what the transport has that the store lacks, merges it, and pushes what the store has that
//! the transport lacks, by version vectors.
//!
//! - Everything a transport returns is untrusted. A document is checked before its import: its size, its header, and
//!   that it is the item it's stored as. A bad one is refused and reported in [`SyncReport::refused`], and the sync
//!   goes on.
//! - Two replicas' changes always merge. Where both wrote the same scalar field since they last agreed, one value is
//!   kept (Loro's choice: the later Lamport time, then the higher peer). A rule in the schema
//!   ([`KindSchema::resolve`]) may settle it, by choosing one of the values: the replica that finds the clash writes
//!   the choice as its own change, which is pushed like any other. One no rule settles is reported as a
//!   [`ConcurrentWrite`].
//! - Each store writes as a new random Loro peer each time it opens. Two writers sharing a peer would corrupt a
//!   document.
//!
//! # What changed, and when to sync
//!
//! [`Store::changes`] says which items changed after a [`Cursor`] (or [`Since::Now`]), and syncs first when the
//! store's [`SyncPolicy`] says one is due, through the transport [`Store::sync_through`] attached. Every write, merge
//! and resolve goes in a change log in the store, so a store learns of another process's writes too.
//! A short command calls [`Store::sync_if_due`] before it exits: its own write is pushed at once.
//!
//! ```
//! use std::time::Duration;
//! use sidedb::{Change, FieldType, KindSchema, Schema, Since, Store};
//!
//! let schema = Schema::new().kind("task", KindSchema::new().field("title", FieldType::Scalar));
//! let mut store = Store::in_memory(schema)?;
//! let first = store.changes(Since::Now, Duration::ZERO)?;
//! let id = store.put(Change::create("task").set("title", "Sign-in page"))?;
//! let changes = store.changes(Since::After(first.cursor), Duration::ZERO)?;
//! assert_eq!(changes.items[0].id, id);
//! assert!(changes.sync.pending_writes); // no transport attached: nothing pushes it
//! # Ok::<(), sidedb::Error>(())
//! ```
//!
//! - The schedule is kept in the store, so every process on it shares one: due every minute, 5 s after a write
//!   (at once for a zero timeout), backing off up to 15 minutes while the remote fails.
//! - A failed sync doesn't fail the call: [`SyncStatus::last_failure`] says what the transport said.
//! - A cursor from another store, or older than the log's last 10,000 rows, gives `complete: false`: read everything
//!   again.
//! - With a timeout above zero, `changes` waits: it returns as soon as something changed (another process's write
//!   to the store is seen within 100 ms), when syncing starts or stops failing, or at the timeout, syncing whenever one is
//!   due meanwhile. sidedb starts no threads: the caller's thread waits.
//!
//! [`Store::watch`] runs that loop for an application that stays open, on its own thread, handing a closure one
//! [`Update`] at a time: a [`Update::Reset`] and every item first, then each item to show or hide as it changes, the
//! sync status when it changes, and a [`Notice`] to tell a person. [`Store::watching`] takes options: the kinds, the
//! wait, a cursor to start from, and a flag that stops it.
//!
//! ```
//! use std::sync::atomic::AtomicBool;
//! use sidedb::{Change, FieldType, KindSchema, Schema, Store, Update, Value};
//!
//! let schema = Schema::new().kind("task", KindSchema::new().field("title", FieldType::Scalar));
//! let mut store = Store::in_memory(schema)?;
//! store.put(Change::create("task").set("title", "Sign-in page"))?;
//! let stop = AtomicBool::new(false);
//! let mut titles = Vec::new();
//! store.watching().until(&stop).watch(|update| match update {
//!     Update::Show { item, .. } => {
//!         if let Some(Value::Scalar(title)) = item.field("title") {
//!             titles.push(format!("{title:?}"));
//!         }
//!         stop.store(true, std::sync::atomic::Ordering::Relaxed); // an application watches for as long as it runs
//!     }
//!     _ => {}
//! })?;
//! assert_eq!(titles, [r#"String("Sign-in page")"#]);
//! # Ok::<(), sidedb::Error>(())
//! ```
//!
//! # Trimming
//!
//! There's no archive: an item's history is trimmed instead (design §4.2).
//!
//! - The git transport records, for each replica, the last commit it merged whole.
//! - At a push, a document larger than [`SyncLimits::history_bytes`] (1 MiB), or one [`Store::trim`] asked for, is
//!   trimmed to a shallow snapshot. The snapshot is only at a version every replica recorded since
//!   [`SyncLimits::replica_ttl`] (90 days) holds. Its state and every change after the trim are kept.
//! - A replica unseen for longer is dropped from the record ([`SyncReport::dropped_replicas`]). If it comes back with
//!   edits from before a trim, they are refused as [`Refusal::TooFarBehind`] and stay on that replica, never lost
//!   silently.
//! - The folder transport keeps no history, so its items are never trimmed.
//!
//! # The encoding caveat
//!
//! Loro doesn't promise that one 1.x reads what a later 1.x wrote, so sidedb pins `loro` at an exact version.
//!
//! - Documents written by each pinned version are kept as test fixtures, and every later sidedb must read them.
//! - The store and the git ref record the Loro version that wrote them. A sidedb with an older Loro reads them,
//!   and refuses to write with [`Error::NewerLoro`] (or [`TransportError::NewerLoro`]) until it's upgraded.
//! - Replicas syncing through a folder should run the same sidedb version: the folder records no version, and a
//!   document an older Loro can't read is refused as corrupt.
//!
//! # Deleting a database
//!
//! [`Store::delete_in_repository`] deletes a database by its name, and [`Store::restore_in_repository`] undoes its
//! latest deletion; [`Store::databases_in_repository`] lists a clone's databases. They are changes like any other:
//! the next sync carries them to every replica. A deletion sets the items aside, never removing them: a replica first
//! adds what it hadn't pushed, and a restore brings everything back with every change made to it. The application
//! sees each item deleted, then changed again, through [`Store::changes`]. Nothing in sidedb purges data: it stays in
//! the replicas and in the git history sync shares.
//!
//! # Reading without Loro
//!
//! [`Store::export`] writes every item as JSON: its fields, links and a summary of its history, and
//! [`Store::export_items`] the items chosen by ID. [`Store::open_read_only_in_repository`] opens a clone's database by
//! name to read it, without its application's schema. [`GitRepository`] writes the same from a git ref, without a
//! store: [`GitRepository::last_sync_of`] and [`GitRepository::database`] find a database's shared history as the
//! clone's last sync left it, and [`GitRepository::export`] reads it, checking each document as a sync does. It writes
//! nothing. The `sidedb` command (the `sidedb-cli` crate) runs them in a clone:
//! `sidedb export --json [--db <name>] [--at <commit or tag>] [ID ...]`. The format:
//!
//! ```json
//! {"sidedb_export":1,"items":[
//! {"id":"…","kind":"task","deleted":false,"schema_version":"0750c76c61e0ee80aea174a8425203e0","created_by":{"name":"Ada Lovelace","email":"ada@example.com"},"created_at":1765843200000,"last_updated_by":{"name":"Bob","email":null},"last_updated_at":1765843260000,"fields":{"title":"…","votes":2.0},"links":[{"id":"…","rel":"depends_on","target":"…","attrs":{}}],"history":{"commits":3,"peers":2,"first":1765843200000,"last":1765843260000,"trimmed":false}}
//! ]}
//! ```
//!
//! - Items come in creation order, deleted ones included.
//! - `created_by` and `last_updated_by` are who wrote the item first and last ([`Author`], [`Store::with_author`]):
//!   `email` is `null` when the author gave none, and the whole is `null` when the item records none (one written
//!   before 0.1 recorded it). `created_at` and `last_updated_at` are their times, UTC milliseconds since the Unix
//!   epoch, or `null`. They are what the writer claimed: see the design's §5.
//! - A field's value is its JSON: a scalar as itself, text as a string, a list as an array, a counter as a number.
//!   The schema says which. A float that isn't finite is `null`.
//! - Its fields are as the store's schema version reads them; `schema_version` is the version the item was last
//!   written at ([`VersionId`]), `null` when it records none.
//! - `first` and `last` are the history's first and last commit times in milliseconds since the Unix epoch, or `null`
//!   when none was recorded. A change in a field's meaning would be a new `sidedb_export` number; a field added
//!   isn't.
//! - [`Store::export_items_derived`] (`sidedb export --json --derived`) adds to each item, after `history`, what the
//!   schema derives for it, from the documents:
//!   `"derived":{"fields":{"open_subtasks":1},"events":[{"event":"completed","time":1765843260000,"subject":"…","group":null,"actor":null}]}`.
//!
//! The command syncs too, with no application running ([`Store::sync_in_repository`],
//! [`Store::sync_if_due_in_repository`]): `sidedb sync [name]` now, and every other command first when a sync is due.
//! It merges documents and leaves the index to the application's store, which indexes and derives what came in when it
//! next opens, syncs or looks for changes.

mod author;
mod change;
mod changes;
pub mod cli;
mod clock;
mod derive;
mod encoding;
mod error;
mod export;
mod expression;
mod history;
mod item;
mod output;
mod query;
mod repository;
mod schema;
mod settings;
mod store;
mod sync;
mod value;

/// The repositories, databases and their handles (ADR-006): the API the `sidedb` command mirrors.
pub mod api {
    pub use crate::repository::{
        ChangesQuery, Database, DatabaseInfo, DatabaseStatus, EventCount, Events, GitRepository,
        InMemoryRepository, Items, LoroSqliteDatabase, Repository, RepositoryOptions, Schema,
        SyncOptions, Update,
    };
}

pub use author::Author;
pub use change::Change;
pub use changes::{
    ChangeSource, Changes, Cursor, ItemChange, MalformedCursor, Since, SyncFailure, SyncPolicy,
    SyncStatus,
};
pub(crate) use derive::{DerivedData, Neighbor};
pub use derive::{Event, EventQuery, Width};
pub use error::{Error, Result};
pub use history::{Commit, CommitId, History, MalformedCommitId, Revision};
pub use item::{Item, ItemId, Link, LinkId, ReplicaId};
pub use query::{Direction, Edge, Order, Query};
pub use schema::{
    EventRule, FieldType, Kind, KindSchema, Lens, MalformedVersionId, Mapping, Schema,
    SchemaChange, SchemaDescription, SchemaVersion, VersionId,
};
pub use settings::{AuthorMode, Settings, SyncMode};
pub use store::{
    DatabaseSummary, DatabaseSyncStatus, Notice, RevertReport, Store, SyncSchedule, Update, Watch,
};
pub use sync::{
    ConcurrentWrite, DataCommit, FolderTransport, GitDatabase, GitRepository, GitTransport,
    PastState, RefSource, Refusal, RefusedItem, RemoteItem, ReplicaRecord, RevisionRefusal,
    SyncLimits, SyncReport, Transport, TransportError, Version,
};
pub use value::{Scalar, Value};

#[cfg(test)]
mod tests {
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

    #[test]
    fn loro_is_pinned_at_an_exact_version() {
        let manifest = include_str!("../Cargo.toml");
        assert!(
            manifest.lines().any(|line| line.starts_with("loro = \"=")),
            "loro must stay pinned at an exact version (design §4.3)"
        );
    }
}
