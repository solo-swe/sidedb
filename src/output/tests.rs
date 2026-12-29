use std::collections::BTreeMap;
use std::time::Duration;

use super::{civil_from_days, duration, escaped, utc};
use crate::author::{CREATED, Stamp, UPDATED};
use crate::changes::{ChangeSource, Cursor, SyncFailure, SyncFailureKind};
use crate::item::{ITEM, SCHEMA, VERSION};
use crate::schema::{SchemaChain, VersionEntry};
use crate::store::document_of;
use crate::{
    Author, AuthorMode, Change, CheckSummary, Clash, ClashId, ClashSide, DatabaseRevision,
    DatabaseSummary, Edge, Event, FieldType, HealthCheck, HealthFinding, HealthReport, History,
    Item, ItemId, ItemRevision, ItemRevisionId, KindSchema, LinkId, Page, Position, Refusal,
    RefusedItem, ReplicaId, RevertReport, Scalar, SchemaChange, SchemaDescription, SchemaVersion,
    Severity, SyncMode, SyncPolicy, SyncReport, SyncSchedule, SyncStatus, Value, VersionId,
};
use crate::{DatabaseInfo, DatabaseStatus, EventCount, Update, ValueCount};

const NOON: i64 = 1_797_595_200_000; // 2026-12-18 12:00:00 UTC

fn json(value: &impl serde::Serialize) -> String {
    serde_json::to_string(value).unwrap()
}

fn summary(name: &str) -> DatabaseSummary {
    DatabaseSummary {
        name: name.to_owned(),
        items: 2,
        deleted: false,
        restorable: 0,
        kept: true,
    }
}

#[test]
fn a_database_is_its_name_and_its_items_or_what_keeps_it_from_having_them() {
    let deleted = DatabaseSummary {
        deleted: true,
        items: 0,
        restorable: 1,
        ..summary("old")
    };
    let shared = DatabaseSummary {
        kept: false,
        items: 0,
        ..summary("theirs")
    };
    let one = DatabaseSummary {
        items: 1,
        ..summary("one")
    };
    let cases = [
        (summary("tasks"), "tasks\t2 items"),
        (one, "one\t1 item"),
        (deleted, "old\tdeleted\t1 item to restore"),
        (shared, "theirs\tshared, not synced yet"),
        (summary("a\u{1b}[31m"), "a\\u{1b}[31m\t2 items"),
    ];
    for (database, want) in cases {
        assert_eq!(database.to_string(), want);
    }
    assert_eq!(
        json(&summary("tasks")),
        r#"{"name":"tasks","items":2,"deleted":false,"restorable":0,"kept":true}"#
    );
}

fn finding(severity: Severity, check: HealthCheck, items: usize) -> HealthFinding {
    HealthFinding {
        severity,
        check,
        message: "what\u{1b} is wrong".to_owned(),
        items: vec![ItemId::DATABASE; items],
    }
}

#[test]
fn a_finding_names_its_first_items_and_counts_the_rest() {
    let id = ItemId::DATABASE.to_string();
    let five = [id.as_str(); 5].join(", ");
    let cases = [
        (0, String::new()),
        (1, format!(": {id}")),
        (5, format!(": {five}")),
        (1239, format!(": {five} and 1,234 more")),
    ];
    for (items, named) in cases {
        assert_eq!(
            finding(Severity::Error, HealthCheck::Index, items).to_string(),
            format!("error    index      what\\u{{1b}} is wrong{named}")
        );
    }
}

#[test]
fn a_check_is_named_the_same_in_text_and_in_json() {
    for check in HealthCheck::ALL {
        assert_eq!(json(&check), format!("\"{}\"", check.as_str()));
    }
}

#[test]
fn a_health_report_says_whether_the_database_is_sound_and_what_was_checked() {
    let checks = |skipped: &[HealthCheck], examined: usize| -> Vec<CheckSummary> {
        let checks = HealthCheck::ALL.into_iter();
        checks
            .map(|check| CheckSummary {
                check,
                examined,
                skipped: skipped.contains(&check).then(|| "of a reason".to_owned()),
            })
            .collect()
    };
    let report = |database: Option<&str>, findings, checks| HealthReport {
        database: database.map(str::to_owned),
        findings,
        checks,
    };
    let error = || finding(Severity::Error, HealthCheck::Index, 0);
    let warning = |check| finding(Severity::Warning, check, 0);
    let cases = [
        (
            report(Some("notes"), vec![], checks(&[], 1204)),
            "notes: sound
  checked  file, schema, 1,204 documents, 1,204 items' index, 1,204 links, sync, clashes",
        ),
        (
            report(
                Some("a\u{1b}b"),
                vec![warning(HealthCheck::Links)],
                checks(&[], 1),
            ),
            "a\\u{1b}b: sound, 1 warning
  warning  links      what\\u{1b} is wrong
  checked  file, schema, 1 document, 1 item's index, 1 link, sync, clashes",
        ),
        (
            report(
                None,
                vec![
                    error(),
                    warning(HealthCheck::Sync),
                    warning(HealthCheck::Clashes),
                ],
                checks(&[HealthCheck::Links, HealthCheck::Clashes], 2),
            ),
            "(a database whose name can't be read): 1 error, 2 warnings
  error    index      what\\u{1b} is wrong
  warning  sync       what\\u{1b} is wrong
  warning  clashes    what\\u{1b} is wrong
  checked  file, schema, 2 documents, 2 items' index, sync
  skipped  links, clashes: of a reason",
        ),
    ];
    for (report, text) in cases {
        assert_eq!(report.to_string(), text);
    }

    let one = CheckSummary {
        check: HealthCheck::File,
        examined: 1,
        skipped: None,
    };
    assert_eq!(
        json(&report(Some("notes"), vec![error()], vec![one])),
        r#"{"database":"notes","sound":false,"findings":[{"severity":"error","check":"index","message":"what\u001b is wrong","items":[]}],"checks":[{"check":"file","examined":1,"skipped":null}]}"#
    );
}

fn status(schedule: SyncSchedule, status: SyncStatus) -> DatabaseStatus {
    DatabaseStatus {
        name: "tasks".to_owned(),
        schedule,
        status,
    }
}

#[test]
fn a_status_says_when_it_synced_what_failed_since_and_when_it_syncs_next() {
    let failed = |time| SyncFailure {
        time,
        kind: SyncFailureKind::Unreachable,
        message: "offline\u{1b}[2J\nsecond line".to_owned(),
    };
    assert_eq!(
        json(&failed(NOON)),
        format!(
            r#"{{"time":{NOON},"kind":"unreachable","message":"offline\u001b[2J\nsecond line"}}"#
        )
    );
    let cases = [
        (
            status(SyncSchedule::WhenDue, SyncStatus::default()),
            "tasks\tnever synced\tsyncs when due",
        ),
        (
            status(
                SyncSchedule::WhenDue,
                SyncStatus {
                    last_success: Some(NOON),
                    last_failure: Some(failed(NOON + 1000)),
                    failures: 2,
                    next_due: Some(NOON + 60_000),
                    pending_writes: true,
                    last_revision: None,
                },
            ),
            "tasks\tsynced 2026-12-18 12:00:00 UTC\tfailed 2026-12-18 12:00:01 UTC (2 in a row): offline\\u{1b}[2J\tnext sync 2026-12-18 12:01:00 UTC\twrites not shared yet",
        ),
        // A failure before the last success is over, and one after it stands, whatever a clock set back says of their times
        (
            status(
                SyncSchedule::WhenAsked,
                SyncStatus {
                    last_success: Some(NOON),
                    last_failure: Some(failed(NOON + 1000)),
                    ..SyncStatus::default()
                },
            ),
            "tasks\tsynced 2026-12-18 12:00:00 UTC\tsyncs when asked (sidedb sync)",
        ),
        (
            status(
                SyncSchedule::WhenAsked,
                SyncStatus {
                    last_success: Some(NOON),
                    last_failure: Some(failed(NOON)),
                    failures: 1,
                    ..SyncStatus::default()
                },
            ),
            "tasks\tsynced 2026-12-18 12:00:00 UTC\tfailed 2026-12-18 12:00:00 UTC (1 in a row): offline\\u{1b}[2J\tsyncs when asked (sidedb sync)",
        ),
        (
            status(
                SyncSchedule::Never,
                SyncStatus {
                    last_failure: Some(failed(NOON)),
                    failures: 1,
                    ..SyncStatus::default()
                },
            ),
            "tasks\tnever synced\tfailed 2026-12-18 12:00:00 UTC (1 in a row): offline\\u{1b}[2J\tcan't sync (sidedb sync says why)",
        ),
    ];
    for (status, want) in cases {
        assert_eq!(status.to_string(), want);
    }
    let pending = status(
        SyncSchedule::WhenDue,
        SyncStatus {
            pending_writes: true,
            ..SyncStatus::default()
        },
    );
    assert_eq!(
        json(&pending),
        r#"{"name":"tasks","schedule":"when_due","last_success":null,"last_failure":null,"failures":0,"next_due":null,"pending_writes":true,"last_revision":null}"#
    );
}

fn info(sync: SyncMode, author_mode: AuthorMode) -> DatabaseInfo {
    DatabaseInfo {
        summary: summary("tasks"),
        replica: "01a28713-b2d2-73c1-a74b-5921b95c5d67".parse().unwrap(),
        schema_version: Some(VersionId::of(b"schema")),
        unreadable_schema_versions: 0,
        sync,
        policy: SyncPolicy::default(),
        author_mode,
        status: status(SyncSchedule::WhenDue, SyncStatus::default()),
    }
}

#[test]
fn a_database_shown_in_full_is_a_line_for_each_of_what_it_is_and_how_it_syncs() {
    let version = VersionId::of(b"schema");
    let scheduled = info(SyncMode::Scheduled, AuthorMode::Full);
    assert_eq!(scheduled.to_string(), "tasks\t2 items");
    assert_eq!(
        format!("{scheduled:#}"),
        format!(
            "name: tasks\nitems: 2\nreplica: 01a28713-b2d2-73c1-a74b-5921b95c5d67\nschema version: {version}\nsync: scheduled, every 1m, 5s after a write, backing off up to 15m\nauthor mode: writes record the author's name and email\nstatus: never synced\tsyncs when due"
        )
    );
    let manual = DatabaseInfo {
        summary: DatabaseSummary {
            deleted: true,
            items: 0,
            restorable: 3,
            ..summary("tasks")
        },
        schema_version: None,
        ..info(SyncMode::Manual, AuthorMode::NameOnly)
    };
    assert_eq!(
        format!("{manual:#}"),
        "name: tasks\ndeleted: 3 items to restore\nreplica: 01a28713-b2d2-73c1-a74b-5921b95c5d67\nschema version: none yet\nsync: manual, only when asked (sidedb sync)\nauthor mode: writes record the author's name only\nstatus: never synced\tsyncs when due"
    );
    // Versions this sidedb can't read: none it can, or one it can and others it can't; either way writes are refused
    let refused = "writes: refused, 2 schema version(s) this sidedb can't read (a later sidedb's, or from before a format change)";
    let unreadable = DatabaseInfo {
        schema_version: None,
        unreadable_schema_versions: 2,
        ..info(SyncMode::Scheduled, AuthorMode::Full)
    };
    let shown = format!("{unreadable:#}");
    assert!(
        shown.contains(&format!(
            "\nschema version: none this sidedb can read\n{refused}\n"
        )),
        "{shown}"
    );
    let partly = DatabaseInfo {
        unreadable_schema_versions: 2,
        ..info(SyncMode::Scheduled, AuthorMode::Full)
    };
    let shown = format!("{partly:#}");
    assert!(
        shown.contains(&format!("\nschema version: {version}\n{refused}\n")),
        "{shown}"
    );
    let json = json(&manual);
    assert!(json.starts_with(r#"{"name":"tasks","items":0,"deleted":true,"restorable":3,"kept":true,"replica":"01a28713-b2d2-73c1-a74b-5921b95c5d67","schema_version":null,"unreadable_schema_versions":0,"sync":"manual","policy":{"every_ms":60000,"after_write_ms":5000,"backoff_cap_ms":900000},"author_mode":"name_only","status":{"name":"tasks","schedule":"when_due","#), "{json}");
}

/// A clash of the item's `field`: set to "a" by Ada at noon, unset by a write that says neither who nor when.
fn clash(item: ItemId, field: &str) -> Clash {
    let sides = vec![
        ClashSide {
            value: Some(Scalar::from("a")),
            revision: "1:2".parse().unwrap(),
            author: Some(Author::new("Ada\u{1b}[2J").email("ada@example.com")),
            time: Some(NOON),
        },
        ClashSide {
            value: None,
            revision: "3:4".parse().unwrap(),
            author: None,
            time: None,
        },
    ];
    Clash {
        id: ClashId::new(item, field, &sides),
        item,
        field: field.to_owned(),
        kept: Some(Scalar::from("a")),
        sides,
    }
}

#[test]
fn a_clash_is_its_id_its_field_what_is_kept_and_each_sides_value_writer_and_time() {
    let id = ItemId::generate();
    let shown = clash(id, "a\u{1b}[31m");
    assert_eq!(
        shown.to_string(),
        format!(
            "{id}.a%1B%5B31m.1:2+3:4\t{id}\ta\\u{{1b}}[31m\tkept \"a\"\t\"a\" by Ada\\u{{1b}}[2J <ada@example.com> at 2026-12-18 12:00:00 UTC\tunset by - at -"
        )
    );
    assert_eq!(
        json(&clash(id, "title")),
        format!(
            r#"{{"id":"{id}.title.1:2+3:4","item":"{id}","field":"title","kept":"a","sides":[{{"value":"a","revision":"1:2","author":{{"name":"Ada\u001b[2J","email":"ada@example.com"}},"time":{NOON}}},{{"value":null,"revision":"3:4","author":null,"time":null}}]}}"#
        )
    );
}

#[test]
fn a_sync_report_counts_what_it_took_in_pushed_out_found_left_and_refused() {
    let id = ItemId::generate();
    let clash = clash(id, "title");
    let quiet = SyncReport::default();
    assert_eq!(quiet.to_string(), "0 items in, 0 items out");
    let busy = SyncReport {
        pulled: vec![id],
        pushed: vec![id, id],
        clashes: vec![clash.clone()],
        refused: vec![RefusedItem {
            item: id,
            reason: Refusal::Corrupt,
        }],
        deferred: vec![id],
        ..SyncReport::default()
    };
    assert_eq!(
        busy.to_string(),
        "1 item in, 2 items out; 1 new clash to settle (sidedb clash list); 1 item left for its next sync; 1 item refused"
    );
    let two = SyncReport {
        clashes: vec![clash.clone(), clash],
        ..SyncReport::default()
    };
    assert!(two.to_string().contains("; 2 new clashes to settle"));
    assert!(json(&busy).contains(r#""refused":[{"item":"#));
    assert!(json(&busy).contains(r#""reason":"its document is corrupt"}"#));
}

#[test]
fn a_revert_report_counts_each_outcome_it_had() {
    let id = ItemId::generate();
    assert_eq!(RevertReport::default().to_string(), "nothing to set back");
    let report = RevertReport {
        changed: vec![id, id],
        deleted: vec![id],
        unchanged: vec![id],
        imported: vec![id],
        unknown_kind: vec![id],
        unknown_kept: vec![id],
        refused: vec![RefusedItem {
            item: id,
            reason: Refusal::WrongItem,
        }],
    };
    assert_eq!(
        report.to_string(),
        "2 items set back; 1 item deleted, created since; 1 item brought back; 1 item already as they were; 1 item of a kind the schema doesn't have, left alone; 1 item refused"
    );
    assert!(json(&report).starts_with(r#"{"changed":[""#));
}

/// An item of every shape: a scalar, a text, a list, a counter and a link with attributes, and a derived field.
fn rich_item() -> (Item, ItemId, LinkId) {
    let (id, other) = (ItemId::generate(), ItemId::generate());
    let attrs = BTreeMap::from([("weight".to_owned(), Scalar::Int(2))]);
    let doc = document_of(
        id,
        Change::create("task")
            .set("title", "Tab\there")
            .set("status", 3)
            .set_text("note\u{7}", "line\nbreak")
            .push("tags", "a")
            .increment("votes", 1.5)
            .link_with("blocks", other, attrs),
    );
    doc.get_map(SCHEMA)
        .insert(VERSION, VersionId::of(b"schema").as_str())
        .unwrap();
    let derived = BTreeMap::from([("open".to_owned(), Scalar::Int(1))]);
    let item = Item::read(id, &doc).unwrap().with_derived(derived);
    let link = item.links().next().unwrap().0;
    (item, other, link)
}

#[test]
fn an_item_is_a_line_of_its_scalars_or_in_full_every_field_link_and_derived_field() {
    let (item, other, link) = rich_item();
    let id = item.id();
    assert_eq!(
        item.to_string(),
        format!("{id}\ttask\tstatus=3 title=\"Tab\\there\"")
    );
    assert_eq!(
        format!("{item:#}"),
        format!(
            "id: {id}\nkind: task\nversion: {}\nschema version: {}\ncreated: -\nlast updated: -\nfields:\n  note\\u{{7}}: \"line\\nbreak\"\n  status: 3\n  tags: [\"a\"]\n  title: \"Tab\\there\"\n  votes: 1.5\nlinks:\n  {link}\tblocks\t{other}\t{{\"weight\":2}}\nderived:\n  open: 1",
            item.version(),
            item.schema_version().unwrap()
        )
    );
    assert_eq!(
        json(&item),
        format!(
            r#"{{"id":"{id}","kind":"task","deleted":false,"version":"{}","schema_version":"{}","created_by":null,"created_at":null,"last_updated_by":null,"last_updated_at":null,"fields":{{"note\u0007":"line\nbreak","status":3,"tags":["a"],"title":"Tab\there","votes":1.5}},"links":[{{"id":"{link}","rel":"blocks","target":"{other}","attrs":{{"weight":2}}}}],"derived":{{"open":1}}}}"#,
            item.version(),
            item.schema_version().unwrap()
        )
    );
}

#[test]
fn a_bare_item_shows_who_wrote_it_and_that_it_is_deleted() {
    let id = ItemId::generate();
    let doc = document_of(id, Change::create("task").delete());
    let by_ada = |at| Stamp {
        author: Some(Author::new("Ada").email("ada@example.com")),
        at,
    };
    let meta = doc.get_map(ITEM);
    meta.insert(CREATED, by_ada(NOON).value()).unwrap();
    meta.insert(UPDATED, by_ada(NOON + 1000).value()).unwrap();
    let item = Item::read(id, &doc).unwrap();
    assert_eq!(item.to_string(), format!("{id}\ttask (deleted)\t"));
    // No schema version recorded; no fields, links or derived fields to show
    assert_eq!(
        format!("{item:#}"),
        format!(
            "id: {id}\nkind: task\ndeleted: yes\nversion: {}\nschema version: none recorded\ncreated: 2026-12-18 12:00:00 UTC by Ada <ada@example.com>\nlast updated: 2026-12-18 12:00:01 UTC by Ada <ada@example.com>",
            item.version()
        )
    );
}

#[test]
fn scalars_and_values_are_their_json() {
    let cases = [
        (Scalar::Null, "null"),
        (Scalar::Bool(false), "false"),
        (Scalar::Int(-3), "-3"),
        (Scalar::Float(3.0), "3.0"),
        (Scalar::Float(f64::NAN), "null"),
        (Scalar::String("a\"b".into()), r#""a\"b""#),
        (Scalar::List(vec![Scalar::Int(1), Scalar::Null]), "[1,null]"),
        (
            Scalar::Map(BTreeMap::from([("k".to_owned(), Scalar::Bool(true))])),
            r#"{"k":true}"#,
        ),
    ];
    for (scalar, want) in cases {
        assert_eq!(json(&scalar), want, "{scalar:?}");
    }
    let values = [
        (Value::Scalar(Scalar::Int(1)), "1"),
        (Value::Text("t".into()), r#""t""#),
        (Value::List(vec![Scalar::from("a")]), r#"["a"]"#),
        (Value::Counter(2.5), "2.5"),
        (Value::Counter(f64::INFINITY), "null"),
    ];
    for (value, want) in values {
        assert_eq!(json(&value), want, "{value:?}");
    }
}

#[test]
fn an_edge_is_its_link_relation_and_both_ends() {
    let (link, from, to) = (LinkId::generate(), ItemId::generate(), ItemId::generate());
    let edge = Edge {
        link,
        rel: "blocks\n".to_owned(),
        from,
        to,
    };
    assert_eq!(edge.to_string(), format!("{link}\tblocks\\n\t{from}\t{to}"));
    assert_eq!(
        json(&edge),
        format!(r#"{{"link":"{link}","rel":"blocks\n","from":"{from}","to":"{to}"}}"#)
    );
}

fn revision(
    changed: Option<Vec<String>>,
    message: Option<&str>,
    author: Option<Author>,
) -> ItemRevision {
    ItemRevision {
        id: ItemRevisionId {
            peer: 7,
            counter: 3,
        },
        peer: 7,
        lamport: 1,
        time: author.as_ref().map(|_| NOON),
        author,
        message: message.map(str::to_owned),
        operations: 1,
        changed,
    }
}

#[test]
fn a_history_is_its_count_or_in_full_a_line_per_revision() {
    let ada = Some(Author::new("Ada"));
    let cases = [
        (
            revision(
                Some(vec!["title".into(), "status".into()]),
                Some("finish\nit"),
                ada.clone(),
            ),
            "7:3\t2026-12-18 12:00:00 UTC\tAda\ttitle, status\tfinish",
        ),
        (revision(Some(vec![]), None, None), "7:3\t-\t-\t-\t"),
        (
            revision(None, Some("\u{1b}x"), None),
            "7:3\t-\t-\t?\t\\u{1b}x",
        ),
    ];
    for (revision, want) in &cases {
        assert_eq!(revision.to_string(), *want);
    }
    let history = |entries, next, trimmed| History {
        revisions: Page { entries, next },
        trimmed,
    };
    let one = history(vec![cases[0].0.clone()], None, false);
    assert_eq!(one.to_string(), "1 revision");
    assert_eq!(format!("{one:#}"), cases[0].1);
    let all: Vec<ItemRevision> = cases.iter().map(|(revision, _)| revision.clone()).collect();
    let trimmed = history(all.clone(), None, true);
    assert_eq!(trimmed.to_string(), "3 revisions, trimmed");
    assert_eq!(
        format!("{trimmed:#}"),
        format!(
            "(trimmed: its earliest changes are merged into its state)\n{}\n{}\n{}",
            cases[0].1, cases[1].1, cases[2].1
        )
    );
    assert_eq!(format!("{:#}", history(vec![], None, false)), "");
    assert!(json(&one).starts_with(r#"{"revisions":{"entries":[{"id":"7:3","peer":7,"#));
    // A page says there's more, and in full is its own revisions alone: where the rest starts is the page's to give
    let next = Position::of_sync("c1");
    let page = history(all, Some(next), true);
    assert_eq!(page.to_string(), "3 revisions and more, trimmed");
    assert_eq!(format!("{page:#}"), format!("{trimmed:#}"));
}

#[test]
fn a_schema_version_says_where_it_comes_from_and_a_description_is_a_schema_file() {
    let (first, second) = (VersionId::of(b"1"), VersionId::of(b"2"));
    let root = SchemaVersion {
        id: first.clone(),
        parent: None,
        lens: None,
        head: false,
    };
    let head = SchemaVersion {
        id: second.clone(),
        parent: Some(first.clone()),
        lens: None,
        head: true,
    };
    assert_eq!(root.to_string(), format!("{first}\tfirst"));
    assert_eq!(head.to_string(), format!("{second}\tfrom {first}\thead"));

    let none = SchemaDescription::of(&SchemaChain::default(), None).unwrap();
    assert_eq!(none.to_string(), "none\t");
    let schema = SchemaChange::first()
        .kind("task", KindSchema::new().field("title", FieldType::Scalar))
        .kind("note", KindSchema::new());
    let entry = VersionEntry {
        parent: None,
        kinds: schema.kinds,
        lens: None,
    };
    let version = entry.id();
    let chain = SchemaChain::of_entries(BTreeMap::from([(version.clone(), entry)]));
    let description = SchemaDescription::of(&chain, Some(&version)).unwrap();
    assert_eq!(description.to_string(), format!("{version}\tnote, task"));
    let file = format!("{description:#}");
    assert_eq!(
        SchemaChange::from_json(&file).unwrap(),
        description.first_schema()
    );
    assert!(file.contains("\n  \"kinds\": {"), "{file}");
}

#[test]
fn events_and_their_counts_are_a_line_each() {
    let event = Event::new(NOON, "finished")
        .actor("ada")
        .group("S1")
        .subject("Sign-in\tpage");
    assert_eq!(
        event.to_string(),
        "2026-12-18 12:00:00 UTC\tfinished\tada\tS1\tSign-in\\tpage"
    );
    assert_eq!(
        Event::new(NOON, "started").to_string(),
        "2026-12-18 12:00:00 UTC\tstarted\t-\t-\t"
    );
    assert_eq!(
        json(&event),
        r#"{"time":1797595200000,"kind":"finished","actor":"ada","subject":"Sign-in\tpage","group":"S1"}"#
    );
    let count = |group: &str| EventCount {
        bucket: NOON,
        group: group.to_owned(),
        count: 4,
    };
    assert_eq!(count("").to_string(), "2026-12-18 12:00:00 UTC\t4");
    assert_eq!(count("S1").to_string(), "2026-12-18 12:00:00 UTC\tS1\t4");
    assert_eq!(
        json(&count("S1")),
        r#"{"bucket":1797595200000,"group":"S1","count":4}"#
    );
}

#[test]
fn a_values_count_is_the_value_as_json_and_the_count() {
    for (value, line, as_json) in [
        (
            Some(Scalar::from("a\tb")),
            "\"a\\tb\"\t4",
            r#"{"value":"a\tb","count":4}"#,
        ),
        (Some(Scalar::Int(2)), "2\t4", r#"{"value":2,"count":4}"#),
        (None, "none\t4", r#"{"value":null,"count":4}"#),
    ] {
        let count = ValueCount { value, count: 4 };
        assert_eq!(count.to_string(), line);
        assert_eq!(json(&count), as_json);
    }
}

#[test]
fn a_sync_in_the_log_is_its_id_time_author_items_and_message() {
    let id = ItemId::generate();
    let synced = DatabaseRevision {
        id: "abc123".to_owned(),
        time: NOON,
        author: Some(Author::new("Ada").email("ada@example.com")),
        message: "sync\nmore".to_owned(),
        items: vec![id],
    };
    assert_eq!(
        synced.to_string(),
        "abc123\t2026-12-18 12:00:00 UTC\tAda <ada@example.com>\t1 item\tsync"
    );
    let anonymous = DatabaseRevision {
        author: None,
        message: "\u{1b}]0;title".to_owned(),
        items: vec![],
        ..synced.clone()
    };
    assert_eq!(
        anonymous.to_string(),
        "abc123\t2026-12-18 12:00:00 UTC\tunknown\t0 items\t\\u{1b}]0;title"
    );
    assert!(json(&synced).contains(r#""author":{"name":"Ada","email":"ada@example.com"}"#));
}

#[test]
fn each_update_is_its_cursor_what_it_is_and_what_it_says() {
    let cursor = Cursor {
        replica: ReplicaId::generate(),
        seq: 4,
    };
    let (item, ..) = rich_item();
    let id = item.id();
    let clashes = |clashes| Update::Clashes {
        cursor,
        item: id,
        clashes,
    };
    let cases = [
        (Update::Reset { cursor }, "reset".to_owned()),
        (
            Update::Item {
                cursor,
                item: item.clone(),
                sources: vec![],
            },
            format!("item\t{item}"),
        ),
        (
            Update::Item {
                cursor,
                item: item.clone(),
                sources: vec![ChangeSource::Pull, ChangeSource::Write],
            },
            format!("pull,write\t{item}"),
        ),
        (Update::Removed { cursor, id }, format!("removed\t{id}")),
        (
            clashes(vec![clash(id, "b\n"), clash(id, "title")]),
            format!("clashes\t{id}\t2 to settle\tb\\n\ttitle"),
        ),
        (clashes(vec![]), format!("clashes\t{id}\t0 to settle")),
        (
            Update::Refused {
                cursor,
                refused: RefusedItem {
                    item: id,
                    reason: Refusal::TooFarBehind,
                },
            },
            format!("refused\t{id}\tone side's history was trimmed past the other's changes"),
        ),
        (
            Update::SyncFailed {
                cursor,
                failure: SyncFailure {
                    time: NOON,
                    kind: SyncFailureKind::Unreachable,
                    message: "offline\nmore".to_owned(),
                },
            },
            "sync failed\t2026-12-18 12:00:00 UTC\toffline".to_owned(),
        ),
        (
            Update::SyncRecovered { cursor, time: NOON },
            "sync recovered\t2026-12-18 12:00:00 UTC".to_owned(),
        ),
    ];
    for (update, want) in cases {
        assert_eq!(update.to_string(), format!("{cursor}\t{want}"));
    }
    assert_eq!(
        json(&Update::Removed { cursor, id }),
        format!(r#"{{"update":"removed","cursor":"{cursor}","id":"{id}"}}"#)
    );
    assert_eq!(
        json(&Update::SyncRecovered { cursor, time: NOON }),
        format!(r#"{{"update":"sync_recovered","cursor":"{cursor}","time":{NOON}}}"#)
    );
    assert_eq!(
        json(&clashes(vec![])),
        format!(r#"{{"update":"clashes","cursor":"{cursor}","item":"{id}","clashes":[]}}"#)
    );
}

#[test]
fn times_are_utc_to_the_second_and_durations_in_their_largest_whole_unit() {
    let times = [
        (0, "1970-01-01 00:00:00 UTC"),
        (-1, "1969-12-31 23:59:59 UTC"),
        (951_782_400_000, "2000-02-29 00:00:00 UTC"),
        (NOON + 999, "2026-12-18 12:00:00 UTC"),
    ];
    for (millis, want) in times {
        assert_eq!(utc(millis), want);
    }
    assert_eq!(civil_from_days(-719_468), (0, 3, 1));
    let durations = [
        (Duration::ZERO, "0ms"),
        (Duration::from_millis(1500), "1500ms"),
        (Duration::from_secs(5), "5s"),
        (Duration::from_secs(90), "90s"),
        (Duration::from_mins(15), "15m"),
        (Duration::from_hours(2), "2h"),
        (Duration::from_hours(48), "2d"),
    ];
    for (given, want) in durations {
        assert_eq!(duration(given), want);
    }
    assert_eq!(escaped("plain ✓"), "plain ✓");
    assert_eq!(escaped("a\tb\u{9b}c\u{7f}"), "a\\tb\\u{9b}c\\u{7f}");
}
