use std::path::PathBuf;
use std::sync::Arc;

use rusqlite::Connection;

use super::*;
use crate::store::{SqliteDriver, Store, database_in};
use crate::{Aggregate, Change, EventRule, FieldType, KindSchema, SchemaChange};

fn schema() -> SchemaChange {
    let task = KindSchema::new()
        .field("title", FieldType::Scalar)
        .field("body", FieldType::Text)
        .field("rank", FieldType::Scalar)
        .field("labels", FieldType::List)
        .field("votes", FieldType::Counter)
        .index("rank")
        .index("labels")
        .index("votes")
        .index_by(["rank"])
        .search("title")
        .search("body")
        .link("in", ["sprint"])
        .link("after", ["task"])
        .derived("linked", "size(neighbors)")
        .event("made", EventRule::new("true", "1000"));
    let sprint = KindSchema::new()
        .field("name", FieldType::Scalar)
        .aggregate("tasks", Aggregate::count("task", "in"))
        .aggregate("ranks", Aggregate::sum("task", "in", "item.fields.rank"));
    SchemaChange::first()
        .kind("task", task)
        .kind("sprint", sprint)
}

struct DatabaseFile {
    folder: PathBuf,
}

impl DatabaseFile {
    fn new() -> Self {
        let name = format!("sidedb-health-{}", ItemId::generate());
        let folder = std::env::temp_dir().join(name);
        std::fs::create_dir_all(&folder).unwrap();
        Self { folder }
    }

    fn place(&self) -> StoragePlace {
        StoragePlace::new(Arc::new(SqliteDriver), database_in(&self.folder))
    }

    fn open(&self) -> Store {
        Store::open_at(&self.place(), "tasks", Schema::stored()).unwrap()
    }

    fn with_items() -> Self {
        let file = Self::new();
        let mut store = file.open();
        store.set_schema(&schema()).unwrap();
        fill(&mut store);
        file
    }

    fn run(&self, sql: &str) {
        let connection = Connection::open(database_in(&self.folder)).unwrap();
        connection
            .pragma_update(None, "foreign_keys", false)
            .unwrap();
        connection.execute_batch(sql).unwrap();
    }

    fn check(&self) -> HealthReport {
        check(Some("tasks".to_owned()), &self.place())
    }
}

impl Drop for DatabaseFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.folder);
    }
}

fn fill(store: &mut Store) -> ItemId {
    let sprint = store
        .put(Change::create("sprint").set("name", "one"))
        .unwrap();
    let other = store
        .put(Change::create("sprint").set("name", "two"))
        .unwrap();
    let task = |title: &str, rank: f64| {
        Change::create("task")
            .set("title", title)
            .set("rank", rank)
            .set_text("body", format!("{title}, and what it says"))
            .push("labels", "ui")
            .push("labels", title)
            .increment("votes", 2.0)
            .link("in", sprint)
    };
    let first = store.put(task("Sign-in page", 0.1)).unwrap();
    let second = store
        .put(task("Sign-out page", 0.2).link("after", first))
        .unwrap();
    let third = store.put(task("Gone", 0.7).link("after", second)).unwrap();
    store.put(Change::update(third).delete()).unwrap();
    let moved = Change::update(first).set("rank", 5).link("in", other);
    store.put(moved.set("title", "Sign-in, again")).unwrap();
    store.put(Change::create("task")).unwrap();
    first
}

/// That the index the store's writes and merges left is the one its documents give, built at once.
pub(in crate::store) fn assert_index_is_as_rebuilt(store: &Store) {
    let scratch = StoragePlace::new(Arc::new(SqliteDriver), "")
        .scratch_storage()
        .unwrap();
    let view = store.storage.snapshot().unwrap();
    let survey = DocumentSurvey::of(&*view).unwrap();
    let mut found = Examination::default();
    check_index(&*view, &*scratch, &store.schema, &survey, &mut found).unwrap();
    assert!(found.findings.is_empty(), "{:?}", found.findings);
}

fn errors(report: &HealthReport) -> Vec<(HealthCheck, &str)> {
    let findings = report.findings.iter();
    findings
        .filter(|finding| finding.severity == Severity::Error)
        .map(|finding| (finding.check, finding.message.as_str()))
        .collect()
}

#[test]
fn a_database_written_deleted_restored_and_opened_again_is_sound() {
    let file = DatabaseFile::with_items();
    let sound = |step: &str| {
        let report = file.check();
        assert!(report.findings.is_empty(), "{step}: {report}");
        assert!(report.checks.iter().all(|c| c.skipped.is_none()), "{step}");
    };
    sound("written");
    let mut store = file.open();
    sound("open");
    store.delete_database("tasks").unwrap();
    sound("deleted");
    store.restore_database("tasks").unwrap();
    sound("restored");
    let uncommitted = store.storage.begin().unwrap();
    uncommitted.set_meta("key", "value").unwrap();
    sound("while another handle writes");
}

#[test]
fn a_row_of_the_index_that_differs_is_found_and_its_part_named() {
    for (change, part) in [
        (
            "UPDATE item_index SET updated_at = 1",
            "kind, version or times",
        ),
        (
            "UPDATE item_index SET deleted = 1",
            "kind, version or times",
        ),
        ("UPDATE fields_1 SET c2 = 9", "fields"),
        ("UPDATE fields_1 SET deleted = 1", "fields, derived fields"),
        ("DELETE FROM fields_1", "fields, derived fields"),
        ("DELETE FROM element_index WHERE value = 'ui'", "fields"),
        ("DELETE FROM link_index", "links"),
        ("UPDATE search_rows SET field = 'other'", "search"),
        (
            "DELETE FROM search WHERE rowid = (SELECT max(row) FROM search_rows)",
            "search",
        ),
        ("UPDATE fields_1 SET c1 = 9", "derived fields"),
        ("UPDATE fields_0 SET c1 = 9", "aggregates"),
        ("UPDATE aggregate_parts SET value = 9", "aggregates"),
        ("UPDATE events SET subject = 'other'", "events"),
        (
            "DELETE FROM events WHERE seq = (SELECT max(seq) FROM events)",
            "events",
        ),
        (
            "INSERT INTO clash_index SELECT id, 'title', NULL FROM item_index WHERE kind = 'task'",
            "clashes",
        ),
    ] {
        let file = DatabaseFile::with_items();
        file.run(change);
        let report = file.check();
        let found = errors(&report);
        assert_eq!(found.len(), 1, "{change}: {report}");
        assert_eq!(found[0].0, HealthCheck::Index, "{change}: {report}");
        let named = format!("({part})");
        assert!(found[0].1.contains(&named), "{change}: {report}");
        let finding = &report.findings[0];
        assert!(!finding.items.is_empty(), "{change}: {report}");
    }
}

#[test]
fn a_file_that_isnt_whole_is_found_damaged() {
    let file = DatabaseFile::with_items();
    let database = database_in(&file.folder);
    file.run("PRAGMA wal_checkpoint(TRUNCATE)");
    let whole = std::fs::read(&database).unwrap();

    std::fs::write(&database, b"not a database, but some other file's text").unwrap();
    let report = file.check();
    let found = errors(&report);
    assert_eq!(found.len(), 1, "{report}");
    assert_eq!(found[0].0, HealthCheck::File);
    assert!(found[0].1.starts_with("it can't be read"), "{report}");
    assert_eq!(file.place().meta("name"), None);

    let mut damaged = whole.clone();
    let half = damaged.len() / 2;
    damaged[half..].fill(0x5a);
    std::fs::write(&database, &damaged).unwrap();
    let report = file.check();
    assert_eq!(errors(&report)[0].0, HealthCheck::File, "{report}");
    assert!(!report.is_sound());

    std::fs::write(&database, &whole).unwrap();
    assert_eq!(file.check().findings, [] as [HealthFinding; 0]);
}

#[test]
fn rows_of_an_item_that_isnt_there_and_an_id_that_isnt_one_are_found() {
    let file = DatabaseFile::with_items();
    file.run("DELETE FROM items WHERE kind = 'sprint'");
    let report = file.check();
    let file_errors = errors(&report);
    assert_eq!(file_errors[0].0, HealthCheck::File, "{report}");
    assert!(
        file_errors[0]
            .1
            .contains("has rows of an item that isn't there"),
        "{report}"
    );

    let file = DatabaseFile::with_items();
    file.run("INSERT INTO items SELECT 'none', kind, version, snapshot FROM items LIMIT 1");
    let report = file.check();
    let found = errors(&report);
    assert_eq!(found.len(), 1, "{report}");
    let under_no_id = "1 document, stored under an ID that isn't one";
    assert!(found[0].1.starts_with(under_no_id), "{report}");

    let file = DatabaseFile::with_items();
    file.run("INSERT INTO link_index VALUES ('none', 'a', 'b', 'c')");
    assert!(!file.check().is_sound());
}

#[test]
fn a_check_whose_table_is_lost_says_it_couldnt_check() {
    for (table, check) in [
        ("items", HealthCheck::Documents),
        ("items", HealthCheck::Links),
        ("meta", HealthCheck::Schema),
        ("updates", HealthCheck::Index),
        ("events", HealthCheck::Index),
        ("search_rows", HealthCheck::Index),
        ("sync_state", HealthCheck::Sync),
        ("clash_sides", HealthCheck::Index),
    ] {
        let file = DatabaseFile::with_items();
        file.run(&format!("DROP TABLE {table}"));
        let report = file.check();
        assert!(!report.is_sound(), "{table}: {report}");
        let summary = report.checks.iter().find(|c| c.check == check).unwrap();
        assert!(summary.skipped.is_some(), "{table}: {report}");
    }
}

#[test]
fn a_file_of_another_format_is_named_and_not_read() {
    for (format, severity, check) in [
        (9, Severity::Warning, HealthCheck::File),
        (11, Severity::Error, HealthCheck::Schema),
    ] {
        let file = DatabaseFile::with_items();
        file.run(&format!("PRAGMA user_version = {format}"));
        assert_eq!(file.place().meta("name").as_deref(), Some("tasks"));
        let report = file.check();
        let [finding] = &report.findings[..] else {
            panic!("{report}");
        };
        assert_eq!((finding.severity, finding.check), (severity, check));
        let connection = Connection::open(database_in(&file.folder)).unwrap();
        let after: i64 = connection
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .unwrap();
        assert_eq!(after, format, "it isn't upgraded");
    }
}
