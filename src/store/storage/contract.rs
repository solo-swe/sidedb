//! What every [`Storage`] does, checked on each: SQLite's, and the fake the store's unit tests use, so that a rule
//! tested on the fake meets the same storage in SQLite.

use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU32;

use super::{AggregateKey, EventRow, ItemState, LOG_ROWS, LogBounds, LogEntry, Storage};
use crate::changes::{ChangeSource, SyncFailure, SyncFailureKind};
use crate::expression::PartValue;
use crate::page::SortPlace;
use crate::query::{ClashQuery, Direction, Query};
use crate::schema::{Combination, Schema};
use crate::store::document_of;
use crate::store::index_plan::fingerprint::{IndexFingerprint, IndexPart};
use crate::store::loro_document::{LoroSnapshot, LoroUpdate, LoroVersion, StoredDocument};
use crate::{
    Aggregate, Change, Clash, ClashId, ClashSide, DerivedData, Event, EventQuery, FieldType, Item,
    ItemId, Kind, KindSchema, Refusal, Scalar,
};

/// Of two storages on the same empty data.
type ContractCheck = fn(&dyn Storage, &dyn Storage);

pub(in crate::store) const CONTRACT: [(&str, ContractCheck); 17] = [
    ("a transaction writes all or nothing", all_or_nothing),
    ("a snapshot stays as it was", snapshots),
    ("a data version is of others' commits", data_versions),
    ("documents", documents),
    ("documents set aside", set_aside),
    ("meta", meta),
    ("the change log", change_log),
    ("the change log drops its oldest rows", log_limit),
    ("the sync schedule and record", sync_state),
    ("the sync under way", sync_under_way),
    ("an index is built for a schema", index_schema),
    ("kinds, links and lists", kinds_and_links),
    ("clashes", clashes),
    ("derived fields", derived_fields),
    ("events", events),
    ("aggregates' totals", totals),
    ("the index's fingerprints", fingerprints),
];

fn task() -> Kind {
    Kind::new("task")
}

fn snapshot(name: &str) -> LoroSnapshot {
    LoroSnapshot::from_bytes(name.into())
}

fn update(name: &str) -> LoroUpdate {
    LoroUpdate::from_bytes(name.into())
}

fn version(name: &str) -> LoroVersion {
    LoroVersion::from_bytes(name.into())
}

fn schema() -> Schema {
    Schema::new()
        .kind(
            "task",
            KindSchema::new()
                .field("title", FieldType::Scalar)
                .field("rank", FieldType::Scalar)
                .index("rank")
                .search("title")
                .link("in", ["sprint"])
                .link("after", ["task"])
                .derived("size", "1"),
        )
        .kind(
            "sprint",
            KindSchema::new()
                .derived("open", "true")
                .aggregate("count", Aggregate::count("task", "in"))
                .aggregate("sum", Aggregate::sum("task", "in", "1")),
        )
}

fn written(storage: &dyn Storage, write: impl FnOnce(&dyn super::StorageTransaction)) {
    let tx = storage.begin().unwrap();
    write(&*tx);
    tx.commit().unwrap();
}

fn indexed(storage: &dyn Storage) {
    written(storage, |tx| {
        tx.reset_index(&schema()).unwrap();
        tx.finish_index(&schema()).unwrap();
    });
}

fn keep(storage: &dyn Storage, id: ItemId, change: Change) -> Vec<ItemId> {
    let doc = document_of(id, change);
    let item = Item::read(id, &doc).unwrap();
    let version = LoroVersion::of(&doc);
    let mut former_targets = Vec::new();
    written(storage, |tx| {
        tx.write_snapshot(id, item.kind(), &version, &LoroSnapshot::of(&doc).unwrap())
            .unwrap();
        former_targets = tx
            .write_index(&item, schema().get(item.kind()), &version)
            .unwrap();
    });
    former_targets
}

fn all_or_nothing(one: &dyn Storage, other: &dyn Storage) {
    let id = ItemId::generate();
    let tx = one.begin().unwrap();
    tx.write_snapshot(id, &task(), &version("v1"), &snapshot("s"))
        .unwrap();
    tx.set_meta("key", "value").unwrap();
    assert!(tx.holds(id).unwrap());
    assert!(!other.holds(id).unwrap());
    drop(tx);
    assert!(!one.holds(id).unwrap());
    assert_eq!(one.meta("key").unwrap(), None);

    written(one, |tx| {
        tx.write_snapshot(id, &task(), &version("v1"), &snapshot("s"))
            .unwrap();
        tx.set_meta("key", "value").unwrap();
    });
    assert!(other.holds(id).unwrap());
    assert_eq!(other.meta("key").unwrap().as_deref(), Some("value"));
}

fn snapshots(one: &dyn Storage, other: &dyn Storage) {
    written(one, |tx| tx.set_meta("key", "before").unwrap());
    let before = one.snapshot().unwrap();
    assert_eq!(before.meta("key").unwrap().as_deref(), Some("before"));
    written(other, |tx| tx.set_meta("key", "after").unwrap());
    assert_eq!(before.meta("key").unwrap().as_deref(), Some("before"));
    drop(before);
    let after = one.snapshot().unwrap();
    assert_eq!(after.meta("key").unwrap().as_deref(), Some("after"));
}

fn data_versions(one: &dyn Storage, other: &dyn Storage) {
    let version = one.data_version().unwrap();
    written(one, |tx| tx.set_meta("key", "mine").unwrap());
    assert_eq!(one.data_version().unwrap(), version, "its own commit");
    drop(other.begin().unwrap());
    assert_eq!(one.data_version().unwrap(), version, "nothing committed");
    written(other, |tx| tx.set_meta("key", "theirs").unwrap());
    assert_ne!(one.data_version().unwrap(), version);
}

fn documents(one: &dyn Storage, _: &dyn Storage) {
    indexed(one);
    let (a, b) = (ItemId::generate(), ItemId::generate());
    assert_eq!(one.document(a).unwrap(), None);
    assert_eq!(one.item_state(a).unwrap(), ItemState::default());
    assert_eq!(
        (one.item_count().unwrap(), one.holds(a).unwrap()),
        (0, false)
    );

    written(one, |tx| {
        tx.write_snapshot(b, &task(), &version("b1"), &snapshot("other"))
            .unwrap();
        tx.write_snapshot(a, &task(), &version("a1"), &snapshot("snapshot"))
            .unwrap();
        tx.append_update(a, &version("a2"), &update("first"))
            .unwrap();
        tx.append_update(a, &version("a3"), &update("second"))
            .unwrap();
    });
    let stored = |name: &str, updates: &[&str]| {
        Some(StoredDocument {
            snapshot: snapshot(name),
            updates_since: updates.iter().map(|name| update(name)).collect(),
        })
    };
    assert_eq!(
        one.document(a).unwrap(),
        stored("snapshot", &["first", "second"])
    );
    assert_eq!(one.document(b).unwrap(), stored("other", &[]));
    let in_id_order = [(a, version("a3")), (b, version("b1"))];
    assert_eq!(one.versions().unwrap(), in_id_order);
    assert_eq!(
        (one.item_count().unwrap(), one.holds(a).unwrap()),
        (2, true)
    );
    assert_eq!(one.item_ids(1).unwrap().len(), 1);
    let ids: BTreeSet<ItemId> = one.item_ids(9).unwrap().into_iter().collect();
    assert_eq!(ids, BTreeSet::from([a, b]));
    let state = one.item_state(a).unwrap();
    assert_eq!((state.snapshot_bytes, state.pending_updates), (8, 2));
    assert_eq!(state.written_at, None, "not in the index");

    written(one, |tx| {
        tx.write_snapshot(a, &task(), &version("a4"), &snapshot("folded"))
            .unwrap();
    });
    assert_eq!(one.document(a).unwrap(), stored("folded", &[]));
    written(one, |tx| {
        tx.append_update(a, &version("a5"), &update("third"))
            .unwrap();
        tx.replace_document(a, &version("a5"), &snapshot("trimmed"))
            .unwrap();
    });
    assert_eq!(one.document(a).unwrap(), stored("trimmed", &[]));
    assert_eq!(one.versions().unwrap()[0], (a, version("a5")));

    written(one, |tx| tx.remove_item(a).unwrap());
    assert_eq!(one.document(a).unwrap(), None);
    assert_eq!(one.versions().unwrap(), [(b, version("b1"))]);
}

fn set_aside(one: &dyn Storage, _: &dyn Storage) {
    let id = ItemId::generate();
    assert_eq!(one.set_aside(id).unwrap(), None);
    assert_eq!(one.set_aside_version(id).unwrap(), None);
    written(one, |tx| {
        for (id, at, name) in [
            (id, "v1", "one"),
            (ItemId::DATABASE, "r1", "record"),
            (id, "v2", "two"),
        ] {
            tx.write_set_aside(id, &version(at), &snapshot(name))
                .unwrap();
        }
    });
    assert_eq!(one.set_aside(id).unwrap(), Some(snapshot("two")));
    assert_eq!(one.set_aside_version(id).unwrap(), Some(version("v2")));
    assert_eq!(
        one.set_aside_versions().unwrap(),
        [(ItemId::DATABASE, version("r1")), (id, version("v2"))]
    );
    assert_eq!(one.set_aside_ids().unwrap(), [ItemId::DATABASE, id]);
    assert!(!one.holds(id).unwrap(), "it isn't an item");
    written(one, |tx| tx.remove_set_aside(id).unwrap());
    assert_eq!(one.set_aside_ids().unwrap(), [ItemId::DATABASE]);
}

fn meta(one: &dyn Storage, _: &dyn Storage) {
    assert_eq!(one.meta("key").unwrap(), None);
    written(one, |tx| tx.set_meta("key", "one").unwrap());
    written(one, |tx| tx.set_meta("key", "two").unwrap());
    assert_eq!(one.meta("key").unwrap().as_deref(), Some("two"));
    written(one, |tx| {
        tx.delete_meta("key").unwrap();
        tx.delete_meta("never set").unwrap();
    });
    assert_eq!(one.meta("key").unwrap(), None);
}

fn entry(item: ItemId, source: ChangeSource, time: i64) -> LogEntry<'static> {
    LogEntry {
        item,
        kind: "task",
        deleted: false,
        source: Ok(source),
        time,
        clashes_changed: false,
    }
}

fn change_log(one: &dyn Storage, _: &dyn Storage) {
    let bounds = |oldest, newest| LogBounds { oldest, newest };
    assert_eq!(one.log_bounds().unwrap(), bounds(None, 0));
    assert_eq!(one.log_after(0).unwrap(), []);
    let (a, b) = (ItemId::generate(), ItemId::generate());
    let refusal = Refusal::TooLarge { bytes: 9, limit: 5 };
    written(one, |tx| {
        tx.log(&entry(a, ChangeSource::Pull, 10)).unwrap();
        tx.log(&LogEntry {
            deleted: true,
            clashes_changed: true,
            ..entry(b, ChangeSource::Write, 20)
        })
        .unwrap();
        tx.log(&LogEntry {
            kind: "",
            source: Err(&refusal),
            ..entry(b, ChangeSource::Pull, 30)
        })
        .unwrap();
    });
    assert_eq!(one.log_bounds().unwrap(), bounds(Some(1), 3));
    let rows = one.log_after(0).unwrap();
    let read: Vec<_> = rows
        .iter()
        .map(|row| (row.seq, row.item, row.kind.as_str(), row.deleted))
        .collect();
    assert_eq!(
        read,
        [
            (1, a, "task", false),
            (2, b, "task", true),
            (3, b, "", false)
        ]
    );
    assert_eq!(rows[0].source, Ok(ChangeSource::Pull));
    assert_eq!(rows[2].source, Err(refusal));
    assert_eq!(
        rows.iter().map(|r| r.clashes_changed).collect::<Vec<_>>(),
        [false, true, false]
    );
    assert_eq!(one.log_after(2).unwrap(), rows[2..]);
    assert_eq!(one.first_write_between(0, 3).unwrap(), Some(2));
    assert_eq!(one.first_write_between(1, 2).unwrap(), Some(2));
    assert_eq!(one.first_write_between(2, 3).unwrap(), None);
    assert_eq!(one.first_write_between(0, 1).unwrap(), None);
}

fn log_limit(one: &dyn Storage, _: &dyn Storage) {
    let id = ItemId::generate();
    written(one, |tx| {
        for time in 0..LOG_ROWS + 2 {
            tx.log(&entry(id, ChangeSource::Write, time)).unwrap();
        }
    });
    let bounds = one.log_bounds().unwrap();
    assert_eq!((bounds.oldest, bounds.newest), (Some(3), LOG_ROWS + 2));
}

fn sync_state(one: &dyn Storage, _: &dyn Storage) {
    let schedule = one.schedule().unwrap();
    assert_eq!((schedule.last_attempt, schedule.attempts), (None, 0));
    assert_eq!((schedule.failures, schedule.pending_since), (0, None));
    assert_eq!(one.sync_record().unwrap(), super::SyncRecord::default());

    let failure = |time, kind, message: &str| SyncFailure {
        time,
        kind,
        message: message.to_owned(),
    };
    let last_failure = failure(70, SyncFailureKind::Refused, "a hook declined");
    let id = ItemId::generate();
    written(one, |tx| {
        for (source, time) in [
            (ChangeSource::Pull, 1),
            (ChangeSource::Write, 2),
            (ChangeSource::Resolve, 3),
        ] {
            tx.log(&entry(id, source, time)).unwrap();
        }
        tx.record_attempt(50).unwrap();
        tx.record_failure(&failure(60, SyncFailureKind::Unreachable, "offline"))
            .unwrap();
        tx.record_failure(&last_failure).unwrap();
    });
    let schedule = one.schedule().unwrap();
    assert_eq!((schedule.last_attempt, schedule.attempts), (Some(50), 1));
    assert_eq!((schedule.failures, schedule.pending_since), (2, Some(2)));
    let record = one.sync_record().unwrap();
    let last_failure = Some(last_failure);
    assert_eq!(record.last_failure, last_failure);
    assert_eq!((record.last_success, record.failures_in_a_row), (None, 2));

    written(one, |tx| {
        tx.record_success(80, Some(2), Some("c1")).unwrap();
    });
    let schedule = one.schedule().unwrap();
    assert_eq!((schedule.failures, schedule.pending_since), (0, Some(3)));
    let record = one.sync_record().unwrap();
    assert_eq!(
        (record.last_success, record.failures_in_a_row),
        (Some(80), 0)
    );
    assert_eq!(record.last_commit.as_deref(), Some("c1"));
    assert_eq!(record.last_failure, last_failure);
    written(one, |tx| tx.record_success(90, Some(1), None).unwrap());
    let pending_since = one.schedule().unwrap().pending_since;
    assert_eq!(pending_since, Some(3), "what is pushed never goes back");
    assert_eq!(
        one.sync_record().unwrap().last_commit.as_deref(),
        Some("c1")
    );
    written(one, |tx| tx.record_success(95, None, None).unwrap());
    assert_eq!(one.schedule().unwrap().pending_since, Some(3));
}

fn sync_under_way(one: &dyn Storage, _: &dyn Storage) {
    let id = ItemId::generate();
    let under_way = || {
        let sync = one.schedule().unwrap().under_way;
        sync.map(|sync| (sync.renewed, sync.written_since))
    };
    let log = |source, time| {
        written(one, |tx| tx.log(&entry(id, source, time)).unwrap());
    };
    assert_eq!(under_way(), None);
    log(ChangeSource::Write, 1);
    written(one, |tx| assert_eq!(tx.record_attempt(10).unwrap(), 1));
    assert_eq!(under_way(), Some((10, None)), "written before it");
    log(ChangeSource::Pull, 11);
    log(ChangeSource::Resolve, 12);
    assert_eq!(under_way(), Some((10, None)), "the sync's own changes");
    log(ChangeSource::Write, 13);
    log(ChangeSource::Write, 14);
    assert_eq!(under_way(), Some((10, Some(13))), "the first write since");
    written(one, |tx| tx.renew_sync(1, 15).unwrap());
    assert_eq!(under_way(), Some((15, Some(13))));

    written(one, |tx| assert_eq!(tx.record_attempt(20).unwrap(), 2));
    assert_eq!(under_way(), Some((20, None)), "another sync's");
    written(one, |tx| {
        tx.renew_sync(1, 25).unwrap();
        tx.end_sync(1).unwrap();
    });
    assert_eq!(under_way(), Some((20, None)), "the first one's no more");
    written(one, |tx| tx.end_sync(2).unwrap());
    assert_eq!(under_way(), None);
    written(one, |tx| tx.renew_sync(2, 30).unwrap());
    assert_eq!(under_way(), None, "ended for good");
}

fn index_schema(one: &dyn Storage, _: &dyn Storage) {
    let other = Schema::new().kind("note", KindSchema::new());
    assert!(!one.has_index_for(&schema()).unwrap());
    written(one, |tx| tx.reset_index(&schema()).unwrap());
    assert!(!one.has_index_for(&schema()).unwrap(), "not finished");
    indexed(one);
    assert!(one.has_index_for(&schema()).unwrap());
    assert!(!one.has_index_for(&other).unwrap());
    let id = ItemId::generate();
    keep(one, id, Change::create("task"));
    assert_eq!(one.kind_of(id).unwrap(), Some(task()));
    indexed(one);
    assert_eq!(one.kind_of(id).unwrap(), None);
    assert!(one.holds(id).unwrap());
}

fn kinds_and_links(one: &dyn Storage, _: &dyn Storage) {
    indexed(one);
    let ids: Vec<ItemId> = (0..4).map(|_| ItemId::generate()).collect();
    let [sprint, first, second, unknown] = ids[..] else {
        unreachable!()
    };
    assert_eq!(keep(one, sprint, Change::create("sprint")), []);
    assert_eq!(keep(one, unknown, Change::create("unknown")), []);
    assert_eq!(
        keep(one, first, Change::create("task").link("in", sprint)),
        []
    );
    let linked_to_itself_too = Change::create("task")
        .link("in", sprint)
        .link("after", first)
        .link("after", second);
    assert_eq!(keep(one, second, linked_to_itself_too), []);

    assert_eq!(one.kind_of(second).unwrap(), Some(task()));
    assert_eq!(one.kind_of(unknown).unwrap(), Some(Kind::new("unknown")));
    assert_eq!(one.kind_of(ItemId::generate()).unwrap(), None);
    let ends = |id, rel, direction| -> Vec<(ItemId, ItemId, String)> {
        let edges = one.links_of(id, rel, direction).unwrap();
        edges.into_iter().map(|e| (e.from, e.to, e.rel)).collect()
    };
    let to = |from, to, rel: &str| (from, to, rel.to_owned());
    assert_eq!(
        ends(sprint, None, Direction::Incoming),
        [to(first, sprint, "in"), to(second, sprint, "in")]
    );
    assert_eq!(ends(sprint, None, Direction::Outgoing), []);
    assert_eq!(
        ends(second, Some("after"), Direction::Outgoing),
        [to(second, first, "after"), to(second, second, "after")]
    );
    assert_eq!(
        ends(second, None, Direction::Both),
        [
            to(second, sprint, "in"),
            to(second, first, "after"),
            to(second, second, "after")
        ]
    );

    let all = |query: &Query| -> Vec<ItemId> {
        let listed = one.snapshot().unwrap().list(query, None).unwrap();
        assert!(listed.iter().all(|(_, at)| *at == SortPlace::Time(None)));
        listed.into_iter().map(|(id, _)| id).collect()
    };
    assert_eq!(all(&Query::all()), ids);
    let former_targets = keep(
        one,
        second,
        Change::create("task").link("in", sprint).delete(),
    );
    assert_eq!(
        former_targets.into_iter().collect::<BTreeSet<_>>(),
        BTreeSet::from([first, second])
    );
    assert_eq!(all(&Query::kind("task")), [first]);
    assert_eq!(all(&Query::kind("task").with_deleted()), [first, second]);
    let now = one.snapshot().unwrap();
    assert_eq!(now.list(&Query::all(), Some(2)).unwrap().len(), 2);
    assert_eq!(now.count(&Query::all()).unwrap(), 3);
    assert_eq!(now.count(&Query::all().limit(2)).unwrap(), 2);
    drop(now);

    written(one, |tx| tx.remove_item(second).unwrap());
    assert_eq!(one.kind_of(second).unwrap(), None);
    assert_eq!(
        ends(sprint, None, Direction::Incoming),
        [to(first, sprint, "in")]
    );
}

fn clash(item: ItemId, field: &str) -> Clash {
    let side = |revision: &str, value: Option<Scalar>| ClashSide {
        value,
        revision: revision.parse().unwrap(),
        author: Some(crate::Author::new("Ada")),
        time: Some(5),
    };
    let sides = vec![side("1:2", Some("a".into())), side("3:4", None)];
    Clash {
        id: ClashId::new(item, field, &sides),
        item,
        field: field.to_owned(),
        kept: Some("a".into()),
        sides,
    }
}

fn clashes(one: &dyn Storage, _: &dyn Storage) {
    indexed(one);
    let ids: Vec<ItemId> = (0..3).map(|_| ItemId::generate()).collect();
    let [a, b, sprint] = ids[..] else {
        unreachable!()
    };
    keep(one, a, Change::create("task"));
    keep(one, b, Change::create("task"));
    keep(one, sprint, Change::create("sprint"));
    assert!(!one.has_clashes(a).unwrap());
    written(one, |tx| {
        tx.write_clashes(sprint, &[clash(sprint, "name")]).unwrap();
        tx.write_clashes(b, &[clash(b, "title")]).unwrap();
        tx.write_clashes(a, &[clash(a, "title"), clash(a, "due")])
            .unwrap();
    });
    assert!(one.has_clashes(a).unwrap());
    let read = |query: &ClashQuery, after, limit| one.clashes(query, after, limit).unwrap();
    let every = ClashQuery::new();
    let all = [
        clash(a, "due"),
        clash(a, "title"),
        clash(b, "title"),
        clash(sprint, "name"),
    ];
    assert_eq!(read(&every, None, None), all);
    assert_eq!(read(&every, None, Some(2)), all[..2]);
    assert_eq!(read(&every, Some((a, "due")), None), all[1..]);
    assert_eq!(read(&every, Some((a, "title")), Some(1)), all[2..3]);
    assert_eq!(read(&ClashQuery::new().kind("task"), None, None), all[..3]);
    assert_eq!(read(&ClashQuery::new().item(b), None, None), all[2..3]);

    keep(one, a, Change::create("task").delete());
    assert_eq!(read(&every, None, None), all[2..]);
    assert!(one.has_clashes(a).unwrap(), "kept, though not listed");
    written(one, |tx| tx.write_clashes(b, &[]).unwrap());
    assert!(!one.has_clashes(b).unwrap());
    assert_eq!(read(&every, None, None), all[3..]);
}

fn fingerprints(one: &dyn Storage, other: &dyn Storage) {
    use IndexPart::{Aggregates, Clashes, DerivedFields, Events, Fields, Links, Record, Search};
    indexed(one);
    let schema = schema();
    let of = |id: ItemId| {
        let found = other.snapshot().unwrap().fingerprints(&schema).unwrap();
        found.get(&id).cloned().unwrap_or_default()
    };
    let [id, sprint, kept] = [(); 3].map(|()| ItemId::generate());
    keep(one, sprint, Change::create("sprint"));
    keep(one, kept, Change::create("task"));
    let doc = document_of(id, Change::create("task").set("title", "a b"));
    let item = Item::read(id, &doc).unwrap();
    let task = task();
    let kind = schema.get(&task);
    let v1 = version("v1");
    let derived = |size: i64, times: &[i64]| DerivedData {
        fields: BTreeMap::from([("size".to_owned(), size.into())]),
        events: times.iter().map(|time| Event::new(*time, "done")).collect(),
    };
    let count = AggregateKey {
        target: sprint,
        kind: Kind::new("sprint"),
        name: "count".to_owned(),
    };
    let write_all = || {
        written(one, |tx| {
            tx.write_snapshot(id, &task, &v1, &snapshot("s")).unwrap();
            tx.write_index(&item, kind, &v1).unwrap();
            tx.write_derived(id, kind.map(|kind| (&task, kind)), &derived(1, &[5, 6]))
                .unwrap();
            tx.write_clashes(id, &[clash(id, "title")]).unwrap();
            let parts = BTreeMap::from([(count.clone(), PartValue::Int(1))]);
            tx.replace_parts(id, &parts).unwrap();
        });
    };
    assert_eq!(of(id), IndexFingerprint::default());
    write_all();
    let (first, untouched) = (of(id), of(kept));
    write_all();
    assert_eq!(of(id), first, "the same rows, written again");

    let reindexed = |change: Change, at: &LoroVersion| {
        let item = Item::read(id, &document_of(id, change)).unwrap();
        written(one, |tx| {
            tx.write_index(&item, kind, at).unwrap();
            tx.write_derived(id, kind.map(|kind| (&task, kind)), &derived(1, &[5, 6]))
                .unwrap();
        });
    };
    let same = || Change::create("task").set("title", "a b");
    let check = |unlike: &[IndexPart], what: &str| {
        let unlike: BTreeSet<IndexPart> = unlike.iter().copied().collect();
        assert_eq!(first.parts_unlike(&of(id)), unlike, "{what}");
        assert_eq!(of(kept), untouched, "{what}");
        write_all();
    };
    reindexed(same(), &version("v2"));
    check(&[Record], "another version");
    reindexed(Change::create("task").set("title", "b a"), &v1);
    check(&[Search], "another text");
    reindexed(same().set("rank", 2), &v1);
    check(&[Fields], "another value");
    reindexed(same().link("in", sprint), &v1);
    check(&[Links], "another link");
    written(one, |tx| {
        let other = derived(2, &[6, 5]);
        tx.write_derived(id, kind.map(|kind| (&task, kind)), &other)
            .unwrap();
    });
    check(&[DerivedFields, Events], "other derived data");
    written(one, |tx| {
        tx.write_clashes(id, &[]).unwrap();
        tx.replace_parts(id, &BTreeMap::new()).unwrap();
    });
    check(&[Clashes, Aggregates], "no clash and no part");

    let before = of(sprint);
    written(one, |tx| {
        tx.write_total(&count, Combination::Count).unwrap();
    });
    let parts = before.parts_unlike(&of(sprint));
    assert_eq!(parts, BTreeSet::from([Aggregates]), "a total");
    written(one, |tx| {
        tx.replace_document(id, &version("v3"), &snapshot("trimmed"))
            .unwrap();
    });
    check(&[Record], "a trimmed document");
    assert_eq!(one.damage().unwrap(), Vec::<String>::new());
}

fn write_derived(
    storage: &dyn Storage,
    id: ItemId,
    kind: &Kind,
    fields: &[(&str, Scalar)],
    event_times: &[i64],
) {
    let fields = fields.iter().cloned();
    let events = event_times.iter().map(|time| Event::new(*time, "done"));
    let derived = DerivedData {
        fields: fields.map(|(name, v)| (name.to_owned(), v)).collect(),
        events: events.collect(),
    };
    let schema = schema();
    written(storage, |tx| {
        tx.write_derived(id, Some((kind, schema.get(kind).unwrap())), &derived)
            .unwrap();
    });
}

fn read_derived(storage: &dyn Storage, id: ItemId, kind: &Kind) -> BTreeMap<String, Scalar> {
    storage
        .derived_fields(id, kind, schema().get(kind).unwrap())
        .unwrap()
}

fn derived_fields(one: &dyn Storage, _: &dyn Storage) {
    indexed(one);
    let id = ItemId::generate();
    keep(one, id, Change::create("task"));
    assert_eq!(read_derived(one, id, &task()), BTreeMap::new());

    let size = |value| BTreeMap::from([("size".to_owned(), value)]);
    for (given, kept) in [
        (Scalar::Int(3), size(Scalar::Int(3))),
        (Scalar::Bool(true), size(Scalar::Int(1))),
        (Scalar::Null, BTreeMap::new()),
    ] {
        let not_declared = ("other", Scalar::Int(1));
        write_derived(one, id, &task(), &[("size", given), not_declared], &[]);
        assert_eq!(read_derived(one, id, &task()), kept);
    }

    write_derived(one, id, &task(), &[("size", Scalar::Int(3))], &[]);
    keep(one, id, Change::create("task"));
    assert_eq!(read_derived(one, id, &task()), BTreeMap::new());
}

fn events(one: &dyn Storage, _: &dyn Storage) {
    indexed(one);
    let (a, b) = (ItemId::generate(), ItemId::generate());
    keep(one, a, Change::create("task"));
    keep(one, b, Change::create("task"));
    write_derived(one, b, &task(), &[], &[20, 10]);
    write_derived(one, a, &task(), &[], &[20, 20, 5]);

    let read = |limit| -> Vec<EventRow> {
        let now = one.snapshot().unwrap();
        now.events(&EventQuery::new(), limit).unwrap()
    };
    let times = |rows: &[EventRow]| -> Vec<(ItemId, i64)> {
        rows.iter().map(|row| (row.item, row.event.time)).collect()
    };
    let rows = read(None);
    let by_time_then_item = [(a, 5), (b, 10), (a, 20), (a, 20), (b, 20)];
    assert_eq!(times(&rows), by_time_then_item);
    assert_eq!(times(&read(Some(2))), by_time_then_item[..2]);
    let place = one.event_place(&rows[3]).unwrap();
    assert_eq!((place.time, place.item), (20, a));
    assert_eq!(place.nth, NonZeroU32::new(2).unwrap());

    write_derived(one, b, &task(), &[], &[]);
    assert_eq!(times(&read(None)), [(a, 5), (a, 20), (a, 20)]);
}

fn totals(one: &dyn Storage, _: &dyn Storage) {
    indexed(one);
    let sprint = Kind::new("sprint");
    let (target, a, b) = (ItemId::generate(), ItemId::generate(), ItemId::generate());
    keep(one, target, Change::create("sprint"));
    keep(one, a, Change::create("task"));
    keep(one, b, Change::create("task"));
    let aggregate = |name: &str| AggregateKey {
        target,
        kind: sprint.clone(),
        name: name.to_owned(),
    };
    let give = |id: ItemId, parts: &[(&str, PartValue)]| -> BTreeSet<AggregateKey> {
        let parts = parts.iter().map(|(name, v)| (aggregate(name), *v));
        let parts = parts.collect();
        let mut changed = BTreeSet::new();
        written(one, |tx| changed = tx.replace_parts(id, &parts).unwrap());
        changed
    };
    let total = |name: &str, combination: Combination| {
        written(one, |tx| {
            tx.write_total(&aggregate(name), combination).unwrap();
        });
        read_derived(one, target, &sprint).get(name).cloned()
    };
    let count = || total("count", Combination::Count);
    let sum = || total("sum", Combination::Sum);

    assert_eq!((count(), sum()), (Some(0.into()), Some(0.into())));
    let both = BTreeSet::from([aggregate("count"), aggregate("sum")]);
    let one_of_each = [("count", PartValue::Int(1)), ("sum", PartValue::Int(4))];
    assert_eq!(give(a, &one_of_each), both);
    assert_eq!(
        give(b, &[("sum", PartValue::Int(5))]),
        [aggregate("sum")].into()
    );
    assert_eq!((count(), sum()), (Some(1.into()), Some(9.into())));

    write_derived(one, target, &sprint, &[("open", Scalar::Int(0))], &[]);
    let kept_beside_the_totals = read_derived(one, target, &sprint);
    assert_eq!(kept_beside_the_totals.len(), 3);

    give(b, &[("sum", PartValue::Float(0.5))]);
    assert_eq!(sum(), Some(Scalar::Float(4.5)));
    give(b, &[("sum", PartValue::Int(i64::MAX))]);
    #[allow(
        clippy::cast_precision_loss,
        reason = "a sum past an integer is a double"
    )]
    let overflowed = i64::MAX as f64 + 4.0;
    assert_eq!(sum(), Some(Scalar::Float(overflowed)));

    assert_eq!(give(a, &[]), both);
    assert_eq!(count(), Some(0.into()));
}
