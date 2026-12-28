use std::path::Path;
use std::sync::Arc;

use super::*;
use crate::changes::{SyncFailure, SyncFailureKind};
use crate::store::loro_document::{LoroSnapshot, LoroUpdate};
use crate::store::storage::{LogEntry, StorageTransaction};
use crate::store::{FakeDriver, Store, document_of};
use crate::{Aggregate, Change, EventRule, FieldType, KindSchema, Refusal, SchemaChange};

fn first_schema() -> SchemaChange {
    let task = KindSchema::new()
        .field("title", FieldType::Scalar)
        .field("status", FieldType::Scalar)
        .index("status")
        .search("title")
        .link("in", ["sprint"])
        .derived("open", "item.fields.status != 'done'")
        .event("made", EventRule::new("true", "1000"));
    let sprint = KindSchema::new().aggregate("tasks", Aggregate::count("task", "in"));
    SchemaChange::first()
        .kind("task", task)
        .kind("sprint", sprint)
}

fn task(title: &str) -> Change {
    Change::create("task")
        .set("title", title)
        .set("status", "todo")
}

struct CheckedDatabase {
    driver: Arc<FakeDriver>,
    place: StoragePlace,
    store: Store,
}

impl CheckedDatabase {
    fn new() -> Self {
        let mut database = Self::without_a_schema();
        database.store.set_schema(&first_schema()).unwrap();
        database
    }

    fn without_a_schema() -> Self {
        let driver = Arc::new(FakeDriver::default());
        let place = StoragePlace::new(driver.clone(), "tasks");
        let store = Store::open_at(&place, "tasks", Schema::stored()).unwrap();
        Self {
            driver,
            place,
            store,
        }
    }

    fn put(&mut self, change: Change) -> ItemId {
        self.store.put(change).unwrap()
    }

    fn write(&self, write: impl FnOnce(&dyn StorageTransaction) -> Result<()>) {
        let storage = self.place.storage().unwrap();
        let tx = storage.begin().unwrap();
        write(&*tx).unwrap();
        tx.commit().unwrap();
    }

    fn write_garbage(&self, id: ItemId) {
        let garbage = LoroSnapshot::from_bytes(b"not loro".to_vec());
        self.write_document(id, &garbage);
    }

    fn write_document(&self, id: ItemId, snapshot: &LoroSnapshot) {
        let version = LoroVersion::from_bytes(vec![0]);
        self.write(|tx| tx.write_snapshot(id, &Kind::new("task"), &version, snapshot));
    }

    fn check(&self) -> HealthReport {
        check(Some("tasks".to_owned()), &self.place)
    }
}

type FoundProblem<'a> = (Severity, HealthCheck, &'a str, Vec<ItemId>);

fn assert_finds(report: &HealthReport, wanted: &[FoundProblem<'_>]) {
    let found: Vec<FoundProblem<'_>> = report
        .findings
        .iter()
        .map(|f| (f.severity, f.check, f.message.as_str(), f.items.clone()))
        .collect();
    assert_eq!(found.len(), wanted.len(), "{report}");
    for (found, wanted) in found.iter().zip(wanted) {
        assert_eq!(
            (found.0, found.1, &found.3),
            (wanted.0, wanted.1, &wanted.3)
        );
        assert!(found.2.contains(wanted.2), "{}: {}", found.2, wanted.2);
    }
}

fn skipped(report: &HealthReport) -> Vec<HealthCheck> {
    let checks = report.checks.iter();
    checks
        .filter(|summary| summary.skipped.is_some())
        .map(|summary| summary.check)
        .collect()
}

fn examined(report: &HealthReport) -> Vec<(HealthCheck, usize)> {
    let checks = report.checks.iter();
    checks
        .map(|summary| (summary.check, summary.examined))
        .collect()
}

#[test]
fn a_sound_database_has_no_finding_and_every_check_says_what_it_looked_at() {
    let empty = CheckedDatabase::without_a_schema().check();
    assert_finds(&empty, &[]);
    assert_eq!(skipped(&empty), []);

    let mut database = CheckedDatabase::new();
    let sprint = database.put(Change::create("sprint"));
    let first = database.put(task("Sign-in page").link("in", sprint));
    database.put(task("Sign-out").link("in", sprint));
    database.put(Change::update(first).set("status", "done"));
    let gone = database.put(task("Gone").link("in", sprint));
    database.put(Change::update(gone).delete());
    let report = database.check();
    assert_finds(&report, &[]);
    assert!(report.is_sound());
    assert_eq!(report.database.as_deref(), Some("tasks"));
    assert_eq!(
        examined(&report),
        [
            (HealthCheck::File, 1),
            (HealthCheck::Schema, 1),
            (HealthCheck::Documents, 5),
            (HealthCheck::Index, 4),
            (HealthCheck::Links, 2),
            (HealthCheck::Sync, 1),
            (HealthCheck::Clashes, 4),
        ]
    );
    assert_eq!(skipped(&report), []);
}

#[test]
fn a_check_changes_nothing() {
    let mut database = CheckedDatabase::new();
    let id = database.put(task("Sign-in page"));
    database.write_garbage(id);
    let storage = database.place.storage().unwrap();
    let before = storage.data_version().unwrap();
    database.check();
    assert_eq!(storage.data_version().unwrap(), before);
}

#[test]
fn a_damaged_file_is_an_error_and_the_other_checks_go_as_far_as_they_can() {
    for (damage, message) in [
        (vec!["page 3 is lost"], "(page 3 is lost)"),
        (
            vec!["page 3 is lost\nand so on", "page 4", "page 5"],
            "(page 3 is lost, and 2 more)",
        ),
    ] {
        let mut database = CheckedDatabase::new();
        database.put(task("Sign-in page"));
        database.driver.damage(Path::new("tasks"), &damage);
        let report = database.check();
        assert_finds(
            &report,
            &[(Severity::Error, HealthCheck::File, message, vec![])],
        );
        assert!(!report.is_sound());
        assert_eq!(skipped(&report), []);

        // What can't be read of a damaged file isn't a problem of its own
        database.write(|tx| {
            let garbage = LoroSnapshot::from_bytes(b"not loro".to_vec());
            tx.write_set_aside(
                ItemId::DATABASE,
                &LoroVersion::from_bytes(vec![0]),
                &garbage,
            )
        });
        let report = database.check();
        assert_finds(
            &report,
            &[
                (Severity::Error, HealthCheck::File, message, vec![]),
                (
                    Severity::Error,
                    HealthCheck::Documents,
                    "1 document, can't be read",
                    vec![ItemId::DATABASE],
                ),
            ],
        );
        let not_told = [
            HealthCheck::Schema,
            HealthCheck::Index,
            HealthCheck::Clashes,
        ];
        assert_eq!(skipped(&report), not_told);
    }
}

#[test]
fn a_database_that_doesnt_open_says_why_and_that_nothing_else_was_checked() {
    let supported = 10;
    let older = Error::OlderStoreFormat {
        found: 9,
        current: supported,
    };
    let newer = Error::NewerStoreFormat {
        found: 11,
        supported,
    };
    let lost = Error::Io(std::io::Error::other("not a database"));
    for (error, severity, check, message) in [
        (
            older,
            Severity::Warning,
            HealthCheck::File,
            "open the database once to upgrade it",
        ),
        (
            newer,
            Severity::Error,
            HealthCheck::Schema,
            "Upgrade sidedb",
        ),
        (
            lost,
            Severity::Error,
            HealthCheck::File,
            "it can't be read (not a database)",
        ),
    ] {
        let Examination { findings, checks } = unopened(&error);
        let report = HealthReport {
            database: None,
            findings,
            checks,
        };
        assert_finds(&report, &[(severity, check, message, vec![])]);
        let others: Vec<_> = HealthCheck::ALL
            .into_iter()
            .filter(|c| *c != check)
            .collect();
        assert_eq!(skipped(&report), others);
    }

    let nowhere = StoragePlace::new(Arc::new(FakeDriver::default()), "nowhere");
    let report = check(None, &nowhere);
    assert_eq!(report.database, None);
    assert!(!report.is_sound());
}

#[test]
fn what_a_later_sidedb_wrote_is_an_error_of_the_schema() {
    let database = CheckedDatabase::new();
    database.write(|tx| tx.set_meta("loro", "99.0.0"));
    let newer_loro = "written with Loro 99.0.0";
    let newer_loro = (Severity::Error, HealthCheck::Schema, newer_loro, vec![]);
    assert_finds(&database.check(), std::slice::from_ref(&newer_loro));

    database.write(|tx| {
        let record = documents::load_set_aside(tx, ItemId::DATABASE)?.unwrap();
        let fields = record.get_map(crate::item::FIELDS);
        fields.insert(&format!("schema:{}", "f".repeat(32)), "{}")?;
        record.commit();
        documents::write_set_aside(tx, ItemId::DATABASE, &record)
    });
    let unreadable = "1 version(s) this sidedb can't read";
    assert_finds(
        &database.check(),
        &[
            newer_loro,
            (Severity::Error, HealthCheck::Schema, unreadable, vec![]),
        ],
    );
}

#[test]
fn a_record_that_doesnt_read_keeps_the_schema_from_being_checked() {
    let database = CheckedDatabase::new();
    database.write(|tx| {
        let garbage = LoroSnapshot::from_bytes(b"not loro".to_vec());
        tx.write_set_aside(
            ItemId::DATABASE,
            &LoroVersion::from_bytes(vec![0]),
            &garbage,
        )
    });
    let report = database.check();
    assert_finds(
        &report,
        &[
            (
                Severity::Error,
                HealthCheck::Schema,
                "can't be checked: Loro refused",
                vec![],
            ),
            (
                Severity::Error,
                HealthCheck::Documents,
                "1 document, can't be read",
                vec![ItemId::DATABASE],
            ),
        ],
    );
    assert_eq!(
        skipped(&report),
        [
            HealthCheck::Schema,
            HealthCheck::Index,
            HealthCheck::Clashes
        ]
    );
}

#[test]
fn a_document_that_doesnt_read_or_is_another_items_is_an_error() {
    let mut database = CheckedDatabase::new();
    let ids = [(); 4].map(|()| database.put(task("Sign-in page")));
    database.write_garbage(ids[0]);
    database.write_garbage(ids[1]);
    let of_another = document_of(ItemId::generate(), Change::create("task"));
    database.write_document(ids[2], &LoroSnapshot::of(&of_another).unwrap());
    let mut problems = vec![
        (
            Severity::Error,
            HealthCheck::Documents,
            "2 documents, can't be read",
            vec![ids[0], ids[1]],
        ),
        (
            Severity::Error,
            HealthCheck::Documents,
            "1 document, not of the item",
            vec![ids[2]],
        ),
    ];
    let report = database.check();
    assert_finds(&report, &problems);
    assert_eq!(skipped(&report), [HealthCheck::Index]);

    let set_aside = ItemId::generate();
    database.write(|tx| {
        let garbage = LoroSnapshot::from_bytes(b"not loro".to_vec());
        tx.write_set_aside(set_aside, &LoroVersion::from_bytes(vec![0]), &garbage)
    });
    problems[0].2 = "3 documents, can't be read";
    problems[0].3.push(set_aside);
    assert_finds(&database.check(), &problems);
}

#[test]
fn documents_under_no_items_id_are_counted() {
    let survey = DocumentSurvey {
        without_an_id: 2,
        ..DocumentSurvey::default()
    };
    assert!(!survey.is_whole());
    let mut found = Examination::default();
    survey.report(&mut found);
    assert!(
        found.findings[0]
            .message
            .starts_with("2 documents, stored under an ID that isn't one")
    );
}

#[test]
fn an_index_unlike_its_documents_is_an_error_naming_the_items_and_the_parts() {
    let mut database = CheckedDatabase::new();
    let ids = [(); 2].map(|()| database.put(task("Sign-in page")));
    let index = |id: ItemId, change: Change| {
        let schema = first_schema_kinds();
        let item = Item::read(id, &document_of(id, change)).unwrap();
        database.write(|tx| {
            let versions = tx.versions()?;
            let (_, version) = versions.iter().find(|(of, _)| *of == id).unwrap();
            tx.write_index(&item, schema.get(item.kind()), version)?;
            Ok(())
        });
    };
    index(ids[0], task("Sign-out page"));
    let report = database.check();
    let [finding] = &report.findings[..] else {
        panic!("{report}");
    };
    assert_eq!(finding.severity, Severity::Error);
    assert_eq!(finding.items, [ids[0]]);
    let one = "1 item differs from its document (kind, version or times, search, derived fields)";
    assert!(finding.message.starts_with(one), "{}", finding.message);

    index(ids[1], task("Sign-in page").set("status", "done"));
    let report = database.check();
    let [finding] = &report.findings[..] else {
        panic!("{report}");
    };
    assert_eq!(finding.items, ids);
    let both =
        "2 items differ from their documents (kind, version or times, fields, search, derived";
    assert!(finding.message.starts_with(both), "{}", finding.message);
}

fn first_schema_kinds() -> Schema {
    let mut store = Store::on_fake_storage(Schema::stored()).unwrap();
    store.set_schema(&first_schema()).unwrap();
    versions::settle(&*store.storage, Schema::stored())
        .unwrap()
        .schema
}

#[test]
fn an_index_of_a_large_items_pending_updates_is_compared_too() {
    let mut database = CheckedDatabase::new();
    let noise: String = (0..1500).map(|_| ItemId::generate().to_string()).collect();
    let id = database.put(task(&noise));
    database.put(Change::update(id).set("status", "done"));
    let stored = database.store.storage.document(id).unwrap().unwrap();
    assert_eq!(stored.updates_since.len(), 1);
    assert_finds(&database.check(), &[]);

    let version = database.store.storage.versions().unwrap()[0].1.clone();
    let update = LoroUpdate::from_bytes(b"not loro".to_vec());
    database.write(|tx| tx.append_update(id, &version, &update));
    let unread = "1 document, can't be read";
    assert_finds(
        &database.check(),
        &[(Severity::Error, HealthCheck::Documents, unread, vec![id])],
    );
}

#[test]
fn an_index_to_be_rebuilt_is_a_warning_and_isnt_compared() {
    let mut database = CheckedDatabase::new();
    database.put(task("Sign-in page"));
    database.write(|tx| tx.reset_index(&Schema::new()));
    let report = database.check();
    let rebuilt = "rebuilt when the database is next opened";
    assert_finds(
        &report,
        &[(Severity::Warning, HealthCheck::Index, rebuilt, vec![])],
    );
    assert!(report.is_sound());
    assert_eq!(skipped(&report), [HealthCheck::Index, HealthCheck::Clashes]);
}

#[test]
fn links_to_items_that_arent_here_are_a_warning_of_the_items_that_hold_them() {
    let mut database = CheckedDatabase::new();
    let missing = ItemId::generate();
    let one = database.put(task("Sign-in page").link("in", missing));
    let link = "1 link to items that aren't here, which a sync may bring, held by 1 item";
    assert_finds(
        &database.check(),
        &[(Severity::Warning, HealthCheck::Links, link, vec![one])],
    );
    let two = task("Sign-out page").link("in", missing);
    let two = database.put(two.link("in", ItemId::generate()));
    let gone = database.put(task("Gone").link("in", missing));
    database.put(Change::update(gone).delete());
    let links = "3 links to items that aren't here, which a sync may bring, held by 2 items";
    assert_finds(
        &database.check(),
        &[(Severity::Warning, HealthCheck::Links, links, vec![one, two])],
    );
}

#[test]
fn a_sync_that_fails_is_a_warning_until_one_succeeds() {
    let database = CheckedDatabase::new();
    let failure = SyncFailure {
        time: 1_797_595_200_000,
        kind: SyncFailureKind::Unreachable,
        message: "git ls-remote: offline\nmore".to_owned(),
    };
    database.write(|tx| tx.record_failure(&failure));
    let once = "failed 1 time in a row, last at 2026-12-18 12:00:00 UTC (unreachable): git ls-remote: offline";
    let warned = |message| [(Severity::Warning, HealthCheck::Sync, message, vec![])];
    let report = database.check();
    assert_finds(&report, &warned(once));
    assert!(!report.findings[0].message.contains("more"));
    database.write(|tx| tx.record_failure(&failure));
    assert_finds(&database.check(), &warned("failed 2 times in a row"));
    database.write(|tx| tx.record_success(1, None, None));
    assert_finds(&database.check(), &[]);
}

#[test]
fn a_refused_document_is_a_warning_until_a_sync_takes_it_in() {
    let database = CheckedDatabase::new();
    let ids = [(); 3].map(|()| ItemId::generate());
    let log = |item, source: std::result::Result<ChangeSource, &Refusal>| {
        let entry = LogEntry {
            item,
            kind: "",
            deleted: false,
            source,
            time: 1,
            clashes_changed: false,
        };
        database.write(|tx| tx.log(&entry));
    };
    log(ids[0], Err(&Refusal::Corrupt));
    log(ids[1], Err(&Refusal::WrongItem));
    log(ids[2], Err(&Refusal::Corrupt));
    log(ids[0], Ok(ChangeSource::Write));
    let warned = |message, items| (Severity::Warning, HealthCheck::Sync, message, items);
    let another = "1 document of the remote's refused: its document holds another item";
    assert_finds(
        &database.check(),
        &[
            warned(another, vec![ids[1]]),
            warned(
                "2 documents of the remote's refused: its document is corrupt",
                vec![ids[0], ids[2]],
            ),
        ],
    );
    log(ids[0], Ok(ChangeSource::Pull));
    log(ids[2], Ok(ChangeSource::Pull));
    assert_finds(&database.check(), &[warned(another, vec![ids[1]])]);
}

#[test]
fn an_item_with_clashes_to_settle_is_a_warning() {
    let mut here = CheckedDatabase::new();
    let id = here.put(task("Sign-in page"));
    let mut there = CheckedDatabase::new();
    there
        .store
        .merge(id, &here.store.snapshot(id))
        .unwrap()
        .unwrap();
    for (database, title) in [(&mut here, "Here"), (&mut there, "There")] {
        let change = Change::update(id).set("title", title).set("status", title);
        database.put(change);
    }
    here.store
        .merge(id, &there.store.snapshot(id))
        .unwrap()
        .unwrap();
    let clashing = "1 item with clashes to settle (sidedb clash list)";
    assert_finds(
        &here.check(),
        &[(Severity::Warning, HealthCheck::Clashes, clashing, vec![id])],
    );
    let clashes = here.store.clashes(&ClashQuery::new()).unwrap().entries;
    assert_eq!(clashes.len(), 2);
    for clash in clashes {
        here.store.settle(&clash.id, Some("both".into())).unwrap();
    }
    assert_finds(&here.check(), &[]);
}
