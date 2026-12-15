//! sidedb: a local-first item store, synced with Loro CRDTs over git refs.
//!
//! Each item is a Loro document: an ID, a kind, fields and links, with its history, merged with any other replica's
//! changes. The design and the plan are in the repository, <https://github.com/solo-swe/sidedb> (`docs/design.md`).
//!
//! ```
//! use sidedb::{Change, FieldType, KindSchema, Schema, Store, Value};
//!
//! let schema = Schema::new().kind(
//!     "task",
//!     KindSchema::new().field("title", FieldType::Scalar).field("description", FieldType::Text),
//! );
//! let mut store = Store::in_memory(schema)?; // or Store::open(path, schema)
//! let id = store.put(Change::create("task").set("title", "Sign-in page").set_text("description", "Signs people in."))?;
//! let task = store.get(id)?.expect("just written");
//! assert_eq!(task.field("description"), Some(&Value::Text("Signs people in.".into())));
//! # Ok::<(), sidedb::Error>(())
//! ```

mod change;
mod derive;
mod encoding;
mod error;
mod item;
mod query;
mod schema;
mod store;
mod sync;
mod value;

pub use change::Change;
pub use derive::{DerivedData, Event, EventQuery, Hook, Neighbor};
pub use error::{Error, Result};
pub use item::{Item, ItemId, Link, LinkId, ReplicaId};
pub use query::{Direction, Edge, Query};
pub use schema::{FieldType, Kind, KindSchema, Schema};
pub use store::Store;
pub use sync::{
    ConcurrentWrite, FolderTransport, GitTransport, Refusal, RefusedItem, RemoteItem,
    ReplicaRecord, SyncLimits, SyncReport, Transport, TransportError, Version,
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
