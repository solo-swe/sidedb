use std::collections::BTreeMap;
use std::path::Path;

use super::{SqliteDriver, SqliteStorage};
use crate::expression::PartValue;
use crate::query::{ClashQuery, CountQuery, Direction, Query, SearchQuery};
use crate::schema::{Combination, Schema};
use crate::store::Store;
use crate::store::loro_document::{LoroSnapshot, LoroUpdate, LoroVersion};
use crate::store::storage::contract::CONTRACT;
use crate::store::storage::{AggregateKey, EventRow, LogEntry, StorageDriver, StorageTransaction};
use crate::{
    Aggregate, Change, ChangeSource, Clash, ClashId, ClashSide, Error, EventQuery, EventRule,
    FieldType, Item, ItemId, Kind, KindSchema, Order, Result,
};

#[test]
fn it_keeps_the_storage_contract() {
    for (name, keeps) in CONTRACT {
        println!("{name}");
        let dir = std::env::temp_dir().join(format!("sidedb-storage-{}", ItemId::generate()));
        std::fs::create_dir_all(&dir).unwrap();
        let open = || SqliteStorage::open(&dir.join("0")).unwrap();
        let (one, other) = (open(), open());
        keeps(&one, &other);
        // Windows doesn't delete an open file
        drop((one, other));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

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
fn the_driver_opens_a_file_to_read_only_when_there_is_one() {
    let missing = std::env::temp_dir().join(format!("sidedb-missing-{}", ItemId::generate()));
    let opened = SqliteDriver.open_read_only(&missing);
    assert!(matches!(opened, Err(Error::Storage(_))));
    let file = std::env::temp_dir().join(format!("sidedb-driver-{}", ItemId::generate()));
    drop(SqliteDriver.open(&file).unwrap());
    let reader = SqliteDriver.open_read_only(&file).unwrap();
    assert_eq!(reader.item_count().unwrap(), 0);
    drop(reader);
    remove_database(&file);
}

fn remove_database(file: &Path) {
    for suffix in ["", "-wal", "-shm"] {
        let mut name = file.as_os_str().to_owned();
        name.push(suffix);
        let _ = std::fs::remove_file(name);
    }
}

struct Sample {
    store: Store,
    schema: Schema,
    task: Item,
    version: LoroVersion,
    snapshot: LoroSnapshot,
    clash: Clash,
    event: EventRow,
    total: AggregateKey,
}

impl Sample {
    fn new() -> Self {
        let task = KindSchema::new()
            .field("title", FieldType::Scalar)
            .field("rank", FieldType::Scalar)
            .field("labels", FieldType::List)
            .index("rank")
            .index("labels")
            .index_by(["rank"])
            .search("title")
            .derived("loud", "'!'")
            .event("made", EventRule::new("true", "1000"))
            .link("in", ["sprint"]);
        let sprint = KindSchema::new().aggregate("tasks", Aggregate::count("task", "in"));
        let schema = Schema::new().kind("task", task).kind("sprint", sprint);
        let mut store = Store::in_memory(schema.clone()).unwrap();
        let target = store.put(Change::create("sprint")).unwrap();
        let change = Change::create("task")
            .set("title", "A")
            .set("rank", 1)
            .push("labels", "ui")
            .link("in", target);
        let id = store.put(change).unwrap();
        let sides = ["1", "2"].map(|side| ClashSide {
            value: Some(side.into()),
            revision: format!("{side}:0").parse().unwrap(),
            author: None,
            time: None,
        });
        let clash = Clash {
            id: ClashId::new(id, "title", &sides),
            item: id,
            field: "title".to_owned(),
            kept: None,
            sides: sides.to_vec(),
        };
        let tx = store.storage.begin().unwrap();
        tx.write_clashes(id, std::slice::from_ref(&clash)).unwrap();
        tx.commit().unwrap();
        let versions = store.storage.versions().unwrap();
        let version = versions.into_iter().find(|(of, _)| *of == id).unwrap().1;
        Self {
            task: store.get(id).unwrap().unwrap(),
            snapshot: store.storage.document(id).unwrap().unwrap().snapshot,
            event: store.storage.events(&EventQuery::new(), None).unwrap()[0].clone(),
            version,
            clash,
            total: AggregateKey {
                target,
                kind: Kind::new("sprint"),
                name: "tasks".to_owned(),
            },
            schema,
            store,
        }
    }

    fn damaged_by(sql: &str) -> Self {
        let sample = Self::new();
        let connection = sample.store.storage.connection();
        connection
            .pragma_update(None, "foreign_keys", false)
            .unwrap();
        connection.execute_batch(sql).unwrap();
        connection.flush_prepared_statement_cache();
        sample
    }

    fn kind(&self) -> (&Kind, &KindSchema) {
        let kind = self.task.kind();
        (kind, self.schema.get(kind).unwrap())
    }
}

type Operation = fn(&Sample, &dyn StorageTransaction) -> Result<()>;

const OPERATIONS: [(&str, Operation); 28] = [
    ("record_attempt", |_, tx| tx.record_attempt(1).map(drop)),
    ("renew_sync", |_, tx| tx.renew_sync(1, 1)),
    ("end_sync", |_, tx| tx.end_sync(1)),
    ("count_by a scalar", |_, tx| {
        let by_rank = CountQuery::new(Query::kind("task"), "rank");
        tx.count_by(&by_rank, None).map(drop)
    }),
    ("document", |s, tx| tx.document(s.task.id()).map(drop)),
    ("item_state", |s, tx| tx.item_state(s.task.id()).map(drop)),
    ("log_after", |_, tx| tx.log_after(0).map(drop)),
    ("first_write_between", |_, tx| {
        tx.first_write_between(0, 9).map(drop)
    }),
    ("schedule", |_, tx| tx.schedule().map(drop)),
    ("sync_record", |_, tx| tx.sync_record().map(drop)),
    ("links_of", |s, tx| {
        tx.links_of(s.task.id(), None, Direction::Both).map(drop)
    }),
    ("clashes", |_, tx| {
        tx.clashes(&ClashQuery::new(), None, None).map(drop)
    }),
    ("derived_fields", |s, tx| {
        let (kind, schema) = s.kind();
        tx.derived_fields(s.task.id(), kind, schema).map(drop)
    }),
    ("list", |_, tx| {
        let ranked = Query::kind("task").order(Order::by(["rank"]));
        tx.list(&ranked, None).map(drop)
    }),
    ("list by a list's element", |_, tx| {
        tx.list(&Query::kind("task").eq("labels", "ui"), None)
            .map(drop)
    }),
    ("count_by", |_, tx| {
        let by_label = CountQuery::new(Query::kind("task"), "labels");
        tx.count_by(&by_label, None).map(drop)
    }),
    ("search", |_, tx| {
        tx.search(&SearchQuery::new("a"), 0, None).map(drop)
    }),
    ("events after one", |s, tx| {
        let place = crate::page::EventPlace {
            time: s.event.event.time,
            item: s.event.item,
            nth: std::num::NonZeroU32::MIN,
        };
        let after = crate::Position::of_event(false, place);
        tx.events(&EventQuery::new().after(after), None).map(drop)
    }),
    ("event_place", |s, tx| tx.event_place(&s.event).map(drop)),
    ("write_snapshot", |s, tx| {
        tx.write_snapshot(s.task.id(), s.kind().0, &s.version, &s.snapshot)
    }),
    ("append_update", |s, tx| {
        let update = LoroUpdate::from_bytes(Vec::new());
        tx.append_update(s.task.id(), &s.version, &update)
    }),
    ("replace_document", |s, tx| {
        tx.replace_document(s.task.id(), &s.version, &s.snapshot)
    }),
    ("log", |s, tx| {
        tx.log(&LogEntry {
            item: s.task.id(),
            kind: "task",
            deleted: false,
            source: Ok(ChangeSource::Write),
            time: 0,
            clashes_changed: false,
        })
    }),
    ("write_index", |s, tx| {
        tx.write_index(&s.task, Some(s.kind().1), &s.version)
            .map(drop)
    }),
    ("write_clashes", |s, tx| {
        tx.write_clashes(s.task.id(), std::slice::from_ref(&s.clash))
    }),
    ("replace_parts", |s, tx| {
        let parts = BTreeMap::from([(s.total.clone(), PartValue::Int(1))]);
        tx.replace_parts(s.task.id(), &parts).map(drop)
    }),
    ("write_total", |s, tx| {
        tx.write_total(&s.total, Combination::Count)
    }),
    ("remove_item", |s, tx| tx.remove_item(s.task.id())),
];

fn failing_operations(damage: &str) -> Vec<&'static str> {
    let sample = Sample::damaged_by(damage);
    let mut failing = Vec::new();
    for (name, operation) in OPERATIONS {
        let tx = sample.store.storage.begin().unwrap();
        match operation(&sample, &*tx) {
            Ok(()) => {}
            Err(Error::Storage(_)) => failing.push(name),
            Err(other) => panic!("{damage}: {name}: {other:?}"),
        }
    }
    failing
}

#[test]
fn every_operation_works_on_a_whole_store_and_fails_as_storage_on_a_damaged_one() {
    assert_eq!(failing_operations(""), Vec::<&str>::new());
    let refuses = |table: &str, write: &str| {
        format!(
            "CREATE TRIGGER refuses BEFORE {write} ON {table} BEGIN SELECT RAISE(ABORT, 'full'); END;"
        )
    };
    let lost = |table: &str| format!("DROP TABLE {table};");
    for (damage, operation) in [
        (lost("updates"), "item_state"),
        (lost("updates"), "append_update"),
        (lost("change_log"), "first_write_between"),
        (lost("change_log"), "log_after"),
        (lost("sync_state"), "schedule"),
        (lost("sync_state"), "sync_record"),
        (lost("sync_state"), "record_attempt"),
        (lost("sync_state"), "renew_sync"),
        (lost("sync_state"), "end_sync"),
        (lost("link_index"), "links_of"),
        (lost("link_index"), "write_index"),
        (lost("search_rows"), "write_index"),
        (lost("search"), "search"),
        (lost("item_index"), "write_index"),
        (lost("clash_sides"), "clashes"),
        (lost("events"), "events after one"),
        (lost("events"), "event_place"),
        (lost("field_columns"), "derived_fields"),
        (lost("field_columns"), "write_total"),
        (lost("declared_indexes"), "list"),
        (lost("element_index"), "list by a list's element"),
        (lost("element_index"), "count_by"),
        (lost("element_index"), "count_by a scalar"),
        (
            "DELETE FROM search_rows; DROP TABLE search_data;".to_owned(),
            "write_index",
        ),
        (lost("aggregate_parts"), "replace_parts"),
        (refuses("items", "UPDATE"), "replace_document"),
        (refuses("change_log", "INSERT"), "log"),
        (refuses("link_index", "INSERT"), "write_index"),
        (refuses("search_rows", "INSERT"), "write_index"),
        (refuses("element_index", "INSERT"), "write_index"),
        (refuses("clash_sides", "INSERT"), "write_clashes"),
        (refuses("aggregate_parts", "INSERT"), "replace_parts"),
    ] {
        let failing = failing_operations(&damage);
        assert!(failing.contains(&operation), "{damage}: {failing:?}");
    }
}

#[test]
fn a_clash_or_a_side_whose_id_doesnt_read_is_left_out() {
    let listed = |damage: &str| {
        let sample = Sample::damaged_by(damage);
        let clashes = sample
            .store
            .storage
            .clashes(&ClashQuery::new(), None, None)
            .unwrap();
        clashes
            .iter()
            .map(|clash| clash.sides.len())
            .collect::<Vec<_>>()
    };
    assert_eq!(listed(""), [2]);
    let side = "UPDATE clash_sides SET revision = 'none' WHERE nth = 0;";
    assert_eq!(listed(side), [1]);
    let item = "UPDATE clash_index SET item = 'none';
                UPDATE item_index SET id = 'none' WHERE kind = 'task';";
    assert_eq!(listed(item), Vec::<usize>::new());
}
