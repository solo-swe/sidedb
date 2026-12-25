//! What every [`Storage`] does, checked on each: SQLite's, and the fake the store's unit tests use, so that a rule
//! tested on the fake meets the same storage in SQLite.

use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU32;

use super::{EventRow, ItemState, LOG_ROWS, LogEntry, PartKey, Storage, StoredDocument};
use crate::changes::ChangeSource;
use crate::expression::PartValue;
use crate::page::SortPlace;
use crate::query::{ClashQuery, Direction, Query};
use crate::schema::{Combination, Schema};
use crate::store::document_of;
use crate::{
    Aggregate, Change, Clash, ClashId, ClashSide, DerivedData, Event, EventQuery, FieldType, Item,
    ItemId, Kind, KindSchema, Refusal, Scalar,
};

/// A check of two storages on the same data, which holds nothing yet.
type ContractCheck = fn(&dyn Storage, &dyn Storage);

/// Each part of the contract, by name.
pub(in crate::store) const CONTRACT: [(&str, ContractCheck); 13] = [
    ("a transaction writes all or nothing", all_or_nothing),
    ("a snapshot stays as it was", snapshots),
    ("a data version is of others' commits", data_versions),
    ("documents", documents),
    ("documents set aside", set_aside),
    ("meta", meta),
    ("the change log", change_log),
    ("the change log drops its oldest rows", log_limit),
    ("the sync schedule and record", sync_state),
    ("an index is built for a schema", index_schema),
    ("kinds, links and lists", kinds_and_links),
    ("clashes", clashes),
    ("derived fields, events and totals", derived),
];

fn task() -> Kind {
    Kind::new("task")
}

/// Tasks with a title, links and a field derived by an expression; and sprints that count and sum them.
fn schema() -> Schema {
    Schema::new()
        .kind(
            "task",
            KindSchema::new()
                .field("title", FieldType::Scalar)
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

/// Runs `write` in a transaction of its own.
fn written(storage: &dyn Storage, write: impl FnOnce(&dyn super::StorageTransaction)) {
    let tx = storage.begin().unwrap();
    write(&*tx);
    tx.commit().unwrap();
}

/// Builds an empty index for [`schema`].
fn indexed(storage: &dyn Storage) {
    written(storage, |tx| {
        tx.reset_index(&schema()).unwrap();
        tx.finish_index(&schema()).unwrap();
    });
}

/// Writes the item `change` creates, its document and its index; the items it no longer links to.
fn keep(storage: &dyn Storage, id: ItemId, change: Change) -> Vec<ItemId> {
    let doc = document_of(id, change);
    let item = Item::read(id, &doc).unwrap();
    let mut lost = Vec::new();
    written(storage, |tx| {
        tx.write_snapshot(id, item.kind(), b"v", b"s").unwrap();
        lost = tx
            .write_index(&item, schema().get(item.kind()), b"v")
            .unwrap();
    });
    lost
}

fn all_or_nothing(one: &dyn Storage, other: &dyn Storage) {
    let id = ItemId::generate();
    let tx = one.begin().unwrap();
    tx.write_snapshot(id, &task(), b"v1", b"snapshot").unwrap();
    tx.set_meta("key", "value").unwrap();
    // A transaction reads what it wrote; another store doesn't
    assert!(tx.holds(id).unwrap());
    assert!(!other.holds(id).unwrap());
    drop(tx);
    assert!(!one.holds(id).unwrap());
    assert_eq!(one.meta("key").unwrap(), None);

    written(one, |tx| {
        tx.write_snapshot(id, &task(), b"v1", b"snapshot").unwrap();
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
        tx.write_snapshot(b, &task(), b"b1", b"other").unwrap();
        tx.write_snapshot(a, &task(), b"a1", b"snapshot").unwrap();
        tx.append_update(a, b"a2", b"first").unwrap();
        tx.append_update(a, b"a3", b"second").unwrap();
    });
    let stored = |snapshot: &[u8], updates: &[&[u8]]| {
        Some(StoredDocument {
            snapshot: snapshot.to_vec(),
            updates: updates.iter().map(|update| update.to_vec()).collect(),
        })
    };
    assert_eq!(
        one.document(a).unwrap(),
        stored(b"snapshot", &[b"first", b"second"])
    );
    assert_eq!(one.document(b).unwrap(), stored(b"other", &[]));
    // In ID order, whichever was written first
    assert_eq!(
        one.versions().unwrap(),
        [(a, b"a3".to_vec()), (b, b"b1".to_vec())]
    );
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

    // A new snapshot, and a trimmed document, each take the updates in
    written(one, |tx| {
        tx.write_snapshot(a, &task(), b"a4", b"folded").unwrap();
    });
    assert_eq!(one.document(a).unwrap(), stored(b"folded", &[]));
    written(one, |tx| {
        tx.append_update(a, b"a5", b"third").unwrap();
        tx.replace_document(a, b"a5", b"trimmed").unwrap();
    });
    assert_eq!(one.document(a).unwrap(), stored(b"trimmed", &[]));
    assert_eq!(one.versions().unwrap()[0], (a, b"a5".to_vec()));

    written(one, |tx| tx.remove_item(a).unwrap());
    assert_eq!(one.document(a).unwrap(), None);
    assert_eq!(one.versions().unwrap(), [(b, b"b1".to_vec())]);
}

fn set_aside(one: &dyn Storage, _: &dyn Storage) {
    let id = ItemId::generate();
    assert_eq!(one.set_aside(id).unwrap(), None);
    assert_eq!(one.set_aside_version(id).unwrap(), None);
    written(one, |tx| {
        tx.write_set_aside(id, b"v1", b"one").unwrap();
        tx.write_set_aside(ItemId::DATABASE, b"r1", b"record")
            .unwrap();
        tx.write_set_aside(id, b"v2", b"two").unwrap();
    });
    assert_eq!(one.set_aside(id).unwrap(), Some(b"two".to_vec()));
    assert_eq!(one.set_aside_version(id).unwrap(), Some(b"v2".to_vec()));
    assert_eq!(
        one.set_aside_versions().unwrap(),
        [(ItemId::DATABASE, b"r1".to_vec()), (id, b"v2".to_vec())]
    );
    assert_eq!(one.set_aside_ids().unwrap(), [ItemId::DATABASE, id]);
    // Apart from the items
    assert!(!one.holds(id).unwrap());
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
    assert_eq!(one.log_bounds().unwrap(), (0, None));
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
    assert_eq!(one.log_bounds().unwrap(), (3, Some(1)));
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
    // The writes after `start`, up to and with `end`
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
    assert_eq!(one.log_bounds().unwrap(), (LOG_ROWS + 2, Some(3)));
}

fn sync_state(one: &dyn Storage, _: &dyn Storage) {
    let schedule = one.schedule().unwrap();
    assert_eq!((schedule.last_attempt, schedule.attempts), (None, 0));
    assert_eq!((schedule.failures, schedule.pending_since), (0, None));
    assert_eq!(one.sync_record().unwrap(), super::SyncRecord::default());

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
        tx.record_failure(60, "offline").unwrap();
        tx.record_failure(70, "still offline").unwrap();
    });
    let schedule = one.schedule().unwrap();
    assert_eq!((schedule.last_attempt, schedule.attempts), (Some(50), 1));
    // The first of the store's own, a merge left out
    assert_eq!((schedule.failures, schedule.pending_since), (2, Some(2)));
    let record = one.sync_record().unwrap();
    assert_eq!(record.failure, Some((70, "still offline".to_owned())));
    assert_eq!((record.last_success, record.failures), (None, 2));

    // Pushed through the write: what a rule settled after it is pending
    written(one, |tx| {
        tx.record_success(80, Some(2), Some("c1")).unwrap();
    });
    let schedule = one.schedule().unwrap();
    assert_eq!((schedule.failures, schedule.pending_since), (0, Some(3)));
    let record = one.sync_record().unwrap();
    assert_eq!((record.last_success, record.failures), (Some(80), 0));
    assert_eq!(record.last_commit.as_deref(), Some("c1"));
    // The last failure stays known; what a success doesn't say stays as it was, and what is pushed never goes back
    assert!(record.failure.is_some());
    written(one, |tx| tx.record_success(90, Some(1), None).unwrap());
    assert_eq!(one.schedule().unwrap().pending_since, Some(3));
    assert_eq!(
        one.sync_record().unwrap().last_commit.as_deref(),
        Some("c1")
    );
    written(one, |tx| tx.record_success(95, None, None).unwrap());
    assert_eq!(one.schedule().unwrap().pending_since, Some(3));
}

fn index_schema(one: &dyn Storage, _: &dyn Storage) {
    let other = Schema::new().kind("note", KindSchema::new());
    assert!(!one.has_index_for(&schema()).unwrap());
    written(one, |tx| tx.reset_index(&schema()).unwrap());
    // Not until it's finished
    assert!(!one.has_index_for(&schema()).unwrap());
    indexed(one);
    assert!(one.has_index_for(&schema()).unwrap());
    assert!(!one.has_index_for(&other).unwrap());
    let id = ItemId::generate();
    keep(one, id, Change::create("task"));
    assert_eq!(one.kind_of(id).unwrap(), Some(task()));
    // Built again, it holds nothing until the items are written to it; the items stay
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
    // To itself, too
    let links = Change::create("task")
        .link("in", sprint)
        .link("after", first)
        .link("after", second);
    assert_eq!(keep(one, second, links), []);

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
    // Its link to itself once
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
    // Written again without its links, and deleted: what it linked to and links to no more
    let lost = keep(
        one,
        second,
        Change::create("task").link("in", sprint).delete(),
    );
    assert_eq!(
        lost.into_iter().collect::<BTreeSet<_>>(),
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

    // A deleted item's are kept and never listed
    keep(one, a, Change::create("task").delete());
    assert_eq!(read(&every, None, None), all[2..]);
    assert!(one.has_clashes(a).unwrap());
    // Replaced, and none left
    written(one, |tx| tx.write_clashes(b, &[]).unwrap());
    assert!(!one.has_clashes(b).unwrap());
    assert_eq!(read(&every, None, None), all[3..]);
}

fn derived(one: &dyn Storage, _: &dyn Storage) {
    indexed(one);
    let schema = schema();
    let of = |id: ItemId, kind: &str| {
        let kind = Kind::new(kind);
        one.derived_fields(id, &kind, schema.get(&kind).unwrap())
            .unwrap()
    };
    let (sprint, a, b) = (ItemId::generate(), ItemId::generate(), ItemId::generate());
    keep(one, sprint, Change::create("sprint"));
    keep(one, a, Change::create("task"));
    keep(one, b, Change::create("task"));
    assert_eq!(of(a, "task"), BTreeMap::new());
    assert_eq!(of(ItemId::generate(), "task"), BTreeMap::new());

    let events = |times: &[i64]| -> Vec<Event> {
        times
            .iter()
            .map(|time| Event::new(*time, "done").subject("T"))
            .collect()
    };
    let write = |id: ItemId, kind: &str, fields: &[(&str, Scalar)], times: &[i64]| {
        let kind = Kind::new(kind);
        let data = DerivedData {
            fields: fields
                .iter()
                .map(|(name, value)| ((*name).to_owned(), value.clone()))
                .collect(),
            events: events(times),
        };
        written(one, |tx| {
            tx.write_derived(id, Some((&kind, schema.get(&kind).unwrap())), &data)
                .unwrap();
        });
    };
    write(b, "task", &[("size", Scalar::Int(3))], &[20, 10]);
    // A boolean as 1 or 0; a field the kind doesn't derive isn't kept
    write(
        a,
        "task",
        &[("size", Scalar::Bool(true)), ("other", Scalar::Int(1))],
        &[20, 20, 5],
    );
    let size = |value| BTreeMap::from([("size".to_owned(), value)]);
    assert_eq!(of(a, "task"), size(Scalar::Int(1)));
    assert_eq!(of(b, "task"), size(Scalar::Int(3)));

    // By time, then item, then the order they were given in, each with its place
    let now = one.snapshot().unwrap();
    let rows: Vec<EventRow> = now.events(&EventQuery::new(), None).unwrap();
    let read: Vec<(ItemId, i64)> = rows.iter().map(|r| (r.item, r.event.time)).collect();
    assert_eq!(read, [(a, 5), (b, 10), (a, 20), (a, 20), (b, 20)]);
    let place = now.event_place(&rows[3]).unwrap();
    assert_eq!((place.time, place.item), (20, a));
    assert_eq!(place.nth, NonZeroU32::new(2).unwrap());
    assert_eq!(now.events(&EventQuery::new(), Some(2)).unwrap().len(), 2);
    drop(now);

    // The parts of an aggregate, and its totals beside what expressions derive
    let part =
        |target: ItemId, name: &str| -> PartKey { (target, Kind::new("sprint"), name.to_owned()) };
    let give = |id: ItemId, parts: &[(&str, PartValue)]| -> BTreeSet<PartKey> {
        let parts = parts.iter().map(|(n, v)| (part(sprint, n), *v)).collect();
        let mut changed = BTreeSet::new();
        written(one, |tx| changed = tx.replace_parts(id, &parts).unwrap());
        changed
    };
    let total = |name: &str, combination: Combination| {
        written(one, |tx| {
            tx.write_total(sprint, &Kind::new("sprint"), name, combination)
                .unwrap();
        });
        of(sprint, "sprint").get(name).cloned()
    };
    write(sprint, "sprint", &[("open", Scalar::Int(1))], &[]);
    assert_eq!(total("sum", Combination::Sum), Some(Scalar::Int(0)));
    let both = BTreeSet::from([part(sprint, "count"), part(sprint, "sum")]);
    let ones = [("count", PartValue::Int(1)), ("sum", PartValue::Int(4))];
    assert_eq!(give(a, &ones), both);
    assert_eq!(
        give(b, &[("sum", PartValue::Int(5))]),
        [part(sprint, "sum")].into()
    );
    assert_eq!(total("count", Combination::Count), Some(Scalar::Int(1)));
    assert_eq!(total("sum", Combination::Sum), Some(Scalar::Int(9)));
    // An expression's field written again leaves the totals
    write(sprint, "sprint", &[("open", Scalar::Int(0))], &[]);
    assert_eq!(of(sprint, "sprint").len(), 3);
    // One that isn't an integer, or a sum past them, makes a double
    give(b, &[("sum", PartValue::Float(0.5))]);
    assert_eq!(total("sum", Combination::Sum), Some(Scalar::Float(4.5)));
    give(b, &[("sum", PartValue::Int(i64::MAX))]);
    #[allow(
        clippy::cast_precision_loss,
        reason = "a sum past an integer is a double"
    )]
    let double = i64::MAX as f64 + 4.0;
    assert_eq!(total("sum", Combination::Sum), Some(Scalar::Float(double)));
    // Those it gave before are among the changed ones, and gone
    assert_eq!(give(a, &[]), both);
    assert_eq!(total("count", Combination::Count), Some(Scalar::Int(0)));

    // Written to the index again, an item has nothing derived until it's derived again
    keep(one, a, Change::create("task"));
    assert_eq!(of(a, "task"), BTreeMap::new());
    // An item whose expressions derive nothing now loses what they did
    write(b, "task", &[], &[]);
    assert_eq!(of(b, "task"), BTreeMap::new());
    let left = one.snapshot().unwrap().events(&EventQuery::new(), None);
    assert!(left.unwrap().iter().all(|row| row.item == a));
}
