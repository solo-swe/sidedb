//! The schema versions a remote's database record brings (ADR-004, design §5). A replica at the fuzz schema adds the
//! fuzzer's schema changes as any replica can (`Store::set_schema`), then pushes its record; the fuzzer adds forged
//! versions to it (any name, any JSON, a real version's JSON with bytes changed, a real version's JSON under another
//! name, or a lens with any expressions under its true name, which every store compiles and evaluates: ADR-005). A store
//! on a file pulls it; then the file is opened again, at the database's own schema and at the application's. Each open
//! must succeed and every item must read; a write may be refused, never fail otherwise.
#![no_main]

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use libfuzzer_sys::arbitrary::{self, Arbitrary};
use libfuzzer_sys::fuzz_target;
use loro::{ExportMode, LoroDoc, LoroValue};
use sidedb::fuzzing::{Store, SyncLimits};
use sidedb::{Change, Error, ItemId, Query, SchemaChange};
use sidedb_fuzz::{ListedDocument, MemoryTransport, header_version, schema, sync_and_read};

/// The database's record: under the nil ID
const DATABASE: &str = "00000000-0000-0000-0000-000000000000";

#[derive(Arbitrary, Debug)]
struct Record {
    /// Schema changes a replica makes: as JSON, after one of the versions or any parent
    changes: Vec<ReplicaChange>,
    /// Versions forged into the record, past what a replica can make
    forged: Vec<ForgedVersion>,
}

#[derive(Arbitrary, Debug)]
enum ReplicaChange {
    Any(String),
    Lens { parent: Option<u8>, ops: String },
}

#[derive(Arbitrary, Debug)]
struct ForgedVersion {
    /// Under a real version's name, or any
    real_name: Option<u8>,
    name: String,
    json: ForgedJson,
}

#[derive(Arbitrary, Debug)]
enum ForgedJson {
    Any(String),
    /// A real version's, with bytes changed
    Real { n: u8, edits: Vec<(u16, u8)> },
    /// A lens after a real version deriving a field and an event by any expressions (ADR-005), under its true name:
    /// what `setschema` refuses, written past it, which every store reads and evaluates
    Expressions {
        parent: u8,
        field: String,
        when: String,
        time: String,
    },
}

/// A version's name, as sidedb makes it: two FNV-1a hashes of its JSON, with different seeds.
fn version_name(json: &str) -> String {
    let hash = |seed: &[u8]| {
        seed.iter()
            .chain(json.as_bytes())
            .fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
                (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3)
            })
    };
    format!("{:016x}{:016x}", hash(b""), hash(b"sidedb schema\0"))
}

fn quoted(text: &str) -> String {
    serde_json::to_string(text).expect("a string is JSON")
}

/// The versions a record holds: by name, the JSON
fn versions(record: &LoroDoc) -> Vec<(String, String)> {
    let LoroValue::Map(fields) = record.get_map("fields").get_deep_value() else {
        return Vec::new();
    };
    fields
        .iter()
        .filter_map(|(key, value)| match value {
            LoroValue::String(json) => {
                Some((key.strip_prefix("schema:")?.to_owned(), json.to_string()))
            }
            _ => None,
        })
        .collect()
}

fn pick<T>(items: &[T], n: u8) -> &T {
    &items[usize::from(n) % items.len()]
}

/// A folder of its own for each run
fn folder() -> PathBuf {
    static RUN: AtomicUsize = AtomicUsize::new(0);
    std::env::temp_dir().join(format!(
        "sidedb-fuzz-schema-{}-{}",
        std::process::id(),
        RUN.fetch_add(1, Ordering::Relaxed)
    ))
}

fn read_everything(store: &Store) {
    for id in store
        .list(&Query::all().with_deleted())
        .expect("the index is queried")
        .entries
    {
        store.get(id).expect("an item reads");
    }
}

fuzz_target!(|record: Record| {
    let database: ItemId = DATABASE.parse().expect("the nil ID");
    // The replica: its task and its versions, then the fuzzer's changes, each taken or refused
    let mut replica = Store::in_memory(schema()).expect("an in-memory store");
    let task = replica
        .put(Change::create("task").set("name", "T").set("status", "open"))
        .expect("a task is written");
    let mut transport = MemoryTransport::new(Vec::new());
    replica.sync(&mut transport).expect("a sync to memory");
    let real = {
        let doc = LoroDoc::new();
        doc.import(transport.document(database).expect("the record is pushed"))
            .expect("the record imports");
        versions(&doc)
    };
    assert_eq!(real.len(), 2, "the record holds the fuzz schema's two versions");
    for proposed in record.changes.into_iter().take(8) {
        let json = match proposed {
            ReplicaChange::Any(json) => json,
            ReplicaChange::Lens { parent, ops } => match parent {
                Some(n) => format!(r#"{{"parent":{:?},"lens":{ops}}}"#, pick(&real, n).0),
                None => format!(r#"{{"lens":{ops}}}"#),
            },
        };
        if let Ok(change) = SchemaChange::from_json(&json) {
            let _ = replica.set_schema(&change);
        }
    }
    replica.sync(&mut transport).expect("a sync to memory");

    // The forged versions, added to the record it pushed
    let doc = LoroDoc::new();
    doc.import(transport.document(database).expect("the record is pushed"))
        .expect("the record imports");
    doc.set_peer_id(7).expect("a peer");
    let fields = doc.get_map("fields");
    for forged in record.forged.into_iter().take(8) {
        let (json, true_name) = match forged.json {
            ForgedJson::Any(json) => (json, None),
            ForgedJson::Real { n, edits } => {
                let mut bytes = pick(&real, n).1.clone().into_bytes();
                for (at, value) in edits {
                    let at = usize::from(at) % bytes.len();
                    bytes[at] = value;
                }
                (String::from_utf8_lossy(&bytes).into_owned(), None)
            }
            ForgedJson::Expressions {
                parent,
                field,
                when,
                time,
            } => {
                // As sidedb writes a version: its keys in order, its strings escaped as serde_json does
                let json = format!(
                    r#"{{"parent":"{}","lens":[{{"op":"derive","kind":"task","field":"x","expression":{}}},{{"op":"add_event","kind":"task","event":"e","when":{},"time":{}}}]}}"#,
                    pick(&real, parent).0,
                    quoted(&field),
                    quoted(&when),
                    quoted(&time),
                );
                let name = version_name(&json);
                (json, Some(name))
            }
        };
        let name = true_name.unwrap_or_else(|| {
            forged
                .real_name
                .map_or(forged.name, |n| pick(&real, n).0.clone())
        });
        let _ = fields.insert(&format!("schema:{name}"), json);
    }
    doc.commit();
    let bytes = doc.export(ExportMode::Snapshot).expect("the record exports");
    let task_document = transport.document(task).expect("the task is pushed").to_vec();

    let dir = folder();
    let path = dir.join("store");
    let mut remote = MemoryTransport::new(vec![
        ListedDocument {
            id: database,
            version: header_version(&bytes),
            document: bytes,
        },
        ListedDocument {
            id: task,
            version: header_version(&task_document),
            document: task_document,
        },
    ]);
    {
        let mut store = Store::open(&path, schema()).expect("a store opens on a new file");
        sync_and_read(&mut store, &mut remote, SyncLimits::default());
    }
    {
        let store = Store::open_read_only(&path).expect("the database's own schema opens");
        read_everything(&store);
    }
    {
        let mut store = Store::open(&path, schema()).expect("the application's schema opens");
        read_everything(&store);
        match store.put(Change::update(task).set("priority", 1)) {
            Ok(_) | Err(Error::UnreadableSchema(_)) => {}
            Err(e) => panic!("a write failed: {e}"),
        }
    }
    let _ = std::fs::remove_dir_all(dir);
});
