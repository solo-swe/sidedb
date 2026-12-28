//! Updates made from a version of the item that isn't its latest (ADR-016).

use loro::ExportMode;

use super::author_tests::{ada, store_by};
use super::*;

fn kind() -> KindSchema {
    KindSchema::new()
        .field("title", FieldType::Scalar)
        .field("owner", FieldType::Scalar)
        .field("body", FieldType::Text)
        .field("notes", FieldType::List)
        .field("votes", FieldType::Counter)
        .link("blocks", Vec::<Kind>::new())
}

fn store_of(kind: KindSchema) -> Store {
    Store::on_fake_storage(Schema::new().kind("task", kind)).unwrap()
}

/// A task, and the version of it everyone read.
fn read_task(store: &mut Store) -> (ItemId, ItemVersion) {
    let id = store
        .put(
            Change::create("task")
                .set("title", "T")
                .set_text("body", "middle")
                .push("notes", "first")
                .increment("votes", 1.0),
        )
        .unwrap();
    (id, version(store, id))
}

fn version(store: &Store, id: ItemId) -> ItemVersion {
    store.get(id).unwrap().unwrap().version().clone()
}

fn listed(store: &Store) -> Vec<Clash> {
    store.clashes(&ClashQuery::new()).unwrap().entries
}

fn conflicts(refused: Result<ItemVersion>) -> Vec<Clash> {
    match refused {
        Err(Error::Conflict { clashes, .. }) => clashes,
        other => panic!("{other:?}"),
    }
}

fn values(clash: &Clash) -> BTreeSet<String> {
    let values = clash.sides.iter().map(|side| format!("{:?}", side.value));
    values.collect()
}

fn text_of(values: [Option<&str>; 2]) -> BTreeSet<String> {
    let values = values.map(|value| format!("{:?}", value.map(Scalar::from)));
    BTreeSet::from(values)
}

#[test]
fn an_update_from_the_latest_version_is_one_revision_by_the_stores_peer() {
    let mut store = store_of(kind());
    let (id, read) = read_task(&mut store);
    let written = store
        .update(id, &read, &Change::new().set("owner", "ada"))
        .unwrap();
    assert_ne!(written, read);
    assert_eq!(written, version(&store, id));
    let again = store
        .update(id, &written, &Change::new().set("owner", "bob"))
        .unwrap();
    assert_eq!(again, version(&store, id));
    let history = store.history(id, &HistoryQuery::new()).unwrap().unwrap();
    let peers: BTreeSet<u64> = history.revisions.into_iter().map(|r| r.peer).collect();
    assert_eq!(peers.len(), 1);
    assert_eq!(field(&store, id, "owner"), scalar("bob"));
}

#[test]
fn a_late_update_that_agrees_is_merged_with_what_was_written_since() {
    let cases: [(&str, Change, Change, &str, Option<Value>); 7] = [
        (
            "another field",
            Change::new().set("title", "New"),
            Change::new().set("owner", "ada"),
            "title",
            scalar("New"),
        ),
        (
            "the same value",
            Change::new().set("owner", "ada"),
            Change::new().set("owner", "ada"),
            "owner",
            scalar("ada"),
        ),
        (
            "what it read, which is no write",
            Change::new().set("title", "New"),
            Change::new().set("title", "T"),
            "title",
            scalar("New"),
        ),
        (
            "both unset it",
            Change::new().unset("title"),
            Change::new().unset("title"),
            "title",
            None,
        ),
        (
            "text elsewhere",
            Change::new().insert_text("body", 0, "start "),
            Change::new().insert_text("body", 6, " end"),
            "body",
            text("start middle end"),
        ),
        (
            "a list entry each",
            Change::new().push("notes", "second"),
            Change::new().set("owner", "ada"),
            "notes",
            Some(Value::List(vec!["first".into(), "second".into()])),
        ),
        (
            "an increment each",
            Change::new().increment("votes", 2.0),
            Change::new().increment("votes", 3.0),
            "votes",
            Some(Value::Counter(6.0)),
        ),
    ];
    for (case, meanwhile, late, name, want) in cases {
        let mut store = store_of(kind());
        let (id, read) = read_task(&mut store);
        store.update(id, &read, &meanwhile).unwrap();
        store.update(id, &read, &late).unwrap();
        assert_eq!(field(&store, id, name), want, "{case}");
        assert_eq!(listed(&store), [], "{case}");
    }
}

#[test]
fn a_late_update_of_a_field_given_another_value_is_refused_with_both_and_writes_nothing() {
    let cases = [
        (Some("ada"), Some("bob")),
        (Some("ada"), None),
        (None, Some("bob")),
    ];
    for (theirs, ours) in cases {
        let (mut store, _) = store_by(Some(ada()));
        store.schema = Schema::new().kind("task", kind());
        let created = Change::create("task").set("owner", "eve");
        let id = store.put(created).unwrap();
        let read = version(&store, id);
        let owner = |value: Option<&str>| match value {
            Some(value) => Change::new().set("owner", value),
            None => Change::new().unset("owner"),
        };
        store.update(id, &read, &owner(theirs)).unwrap();
        let before = (store.snapshot(id), store.cursor().unwrap());

        // The title it sets too isn't written either
        let late = owner(ours).set("title", "New");
        let refused = conflicts(store.update(id, &read, &late));
        let [clash] = &refused[..] else {
            panic!("{refused:?}")
        };
        assert_eq!((clash.item, clash.field.as_str()), (id, "owner"));
        assert_eq!(values(clash), text_of([theirs, ours]));
        assert!(clash.sides.iter().all(|side| side.author == Some(ada())));
        assert_eq!((store.snapshot(id), store.cursor().unwrap()), before);
        assert_eq!(listed(&store), []);

        // Read again, it is written
        let now = version(&store, id);
        store.update(id, &now, &late).unwrap();
        assert_eq!(field(&store, id, "title"), scalar("New"));
    }
}

#[test]
fn every_field_that_disagrees_is_in_the_conflict_and_its_message() {
    let mut store = store_of(kind());
    let (id, read) = read_task(&mut store);
    let both = |value: &str| Change::new().set("title", value).set("owner", value);
    store.update(id, &read, &both("a")).unwrap();
    let refused = store.update(id, &read, &both("b")).unwrap_err();
    assert_eq!(
        refused.to_string(),
        format!(
            "item {id} was changed since it was read, and the update disagrees on owner, title: read it again"
        )
    );
}

#[test]
fn a_late_updates_version_knows_its_own_write_and_not_what_it_was_merged_with() {
    let mut store = store_of(kind());
    let (id, read) = read_task(&mut store);
    store
        .update(id, &read, &Change::new().set("title", "Theirs"))
        .unwrap();
    let ours = store
        .update(id, &read, &Change::new().set("owner", "ada"))
        .unwrap();
    assert_ne!(ours, version(&store, id));
    // Its own field again, and not the one it never saw changed
    let ours = store
        .update(id, &ours, &Change::new().set("owner", "bob"))
        .unwrap();
    assert_eq!(field(&store, id, "owner"), scalar("bob"));
    conflicts(store.update(id, &ours, &Change::new().set("title", "Ours")));
    // Read after the merge, it knows both
    let merged = version(&store, id);
    store
        .update(id, &merged, &Change::new().set("title", "Ours"))
        .unwrap();
    assert_eq!(field(&store, id, "title"), scalar("Ours"));
}

#[test]
fn a_clash_there_already_stays_and_refuses_only_a_late_write_of_its_field() {
    let mut store = store_of(kind());
    let (id, read) = read_task(&mut store);
    let mut other = replica_of(&store, id, Schema::new().kind("task", kind()));
    store
        .update(id, &read, &Change::new().set("owner", "ada"))
        .unwrap();
    other
        .update(id, &read, &Change::new().set("owner", "bob"))
        .unwrap();
    let before = version(&store, id);
    store.merge(id, &other.snapshot(id)).unwrap().unwrap();
    let clash = listed(&store);
    assert_eq!(clash.len(), 1);
    let both = version(&store, id);

    // Late, of another field: the clash is as it was
    store
        .update(id, &before, &Change::new().set("title", "New"))
        .unwrap();
    assert_eq!(listed(&store), clash);
    // Late, of its field, by someone who saw one side
    let refused = conflicts(store.update(id, &before, &Change::new().set("owner", "cy")));
    assert_eq!(
        values(&refused[0]),
        text_of([Some("bob"), Some("cy")]),
        "the side it saw is settled by it"
    );
    // Late, by someone who saw both: it settles it
    store
        .update(id, &both, &Change::new().set("owner", "cy"))
        .unwrap();
    assert_eq!(listed(&store), []);
    assert_eq!(field(&store, id, "owner"), scalar("cy"));
}

#[test]
fn a_rule_settles_what_a_late_update_disagrees_on() {
    let mut store = store_of(kind().resolve("owner", "values[0]"));
    let (id, read) = read_task(&mut store);
    store
        .update(id, &read, &Change::new().set("owner", "bob"))
        .unwrap();
    let start = store.cursor().unwrap();
    store
        .update(id, &read, &Change::new().set("owner", "ada"))
        .unwrap();
    assert_eq!(field(&store, id, "owner"), scalar("ada"));
    assert_eq!(listed(&store), []);
    let changes = store.changes(Since::After(start), Duration::ZERO).unwrap();
    assert_eq!(
        changes.items[0].sources,
        [ChangeSource::Resolve, ChangeSource::Write]
    );
}

#[test]
fn a_late_update_of_a_converted_field_is_merged_or_refused_by_the_name_it_has_now() {
    let old = Schema::new().kind("task", KindSchema::new().field("owner", FieldType::Scalar));
    let ranked = old.clone().lens(Lens::new().convert_field(
        "task",
        "owner",
        FieldType::Scalar,
        Mapping::Table(vec![("ada".into(), "A".into()), ("bob".into(), "B".into())]),
        Mapping::Table(vec![("A".into(), "ada".into()), ("B".into(), "bob".into())]),
    ));
    let mut store = memory(old);
    let id = store
        .put(Change::create("task").set("owner", "eve"))
        .unwrap();
    let read = version(&store, id);
    let mut store = replica_of(&store, id, ranked);
    store
        .update(id, &read, &Change::new().set("owner", "A"))
        .unwrap();
    let refused = conflicts(store.update(id, &read, &Change::new().set("owner", "B")));
    assert_eq!(refused.len(), 1);
    assert_eq!(refused[0].field, "owner");
    assert_eq!(field(&store, id, "owner"), scalar("A"));
    store
        .update(id, &read, &Change::new().set("owner", "A"))
        .unwrap();
    assert_eq!(listed(&store), []);
}

#[test]
fn a_late_update_leaves_a_deletion_and_a_restore_made_meanwhile() {
    let mut store = store_of(kind());
    let (id, read) = read_task(&mut store);
    store.put(Change::update(id).delete()).unwrap();
    store
        .update(id, &read, &Change::new().set("owner", "ada"))
        .unwrap();
    assert!(store.get(id).unwrap().unwrap().is_deleted());
    assert_eq!(field(&store, id, "owner"), scalar("ada"));
    // A deleted item lists no clash, and its late update is refused all the same
    conflicts(store.update(id, &read, &Change::new().set("owner", "bob")));

    let deleted = version(&store, id);
    store.put(Change::update(id).restore()).unwrap();
    store
        .update(id, &deleted, &Change::new().set("owner", "bob"))
        .unwrap();
    assert!(!store.get(id).unwrap().unwrap().is_deleted());
}

#[test]
fn a_late_change_is_checked_against_the_version_it_was_made_from() {
    let mut store = store_of(kind());
    let (id, read) = read_task(&mut store);
    let link = ItemId::generate();
    store
        .update(
            id,
            &read,
            &Change::new().set_text("body", "").link("blocks", link),
        )
        .unwrap();
    // Within the text it read, though the text is empty now
    store
        .update(id, &read, &Change::new().insert_text("body", 6, "!"))
        .unwrap();
    assert_eq!(field(&store, id, "body"), text("!"));
    assert!(matches!(
        store.update(id, &read, &Change::new().insert_text("body", 7, "!")),
        Err(Error::TextOutOfRange { len: 6, .. })
    ));
    // A link added since isn't in what it read
    let added = store.get(id).unwrap().unwrap().links().next().unwrap().0;
    assert!(matches!(
        store.update(id, &read, &Change::new().unlink(added)),
        Err(Error::UnknownLink { .. })
    ));
}

#[test]
fn a_version_the_store_lacks_is_refused_and_one_at_the_trim_is_not() {
    let mut store = store_of(kind());
    let (id, first) = read_task(&mut store);
    let at = store
        .update(id, &first, &Change::new().set("title", "At the trim"))
        .unwrap();
    store
        .update(id, &at, &Change::new().set("title", "After"))
        .unwrap();
    let whole = documents::load(&*store.storage, id).unwrap().unwrap();
    let head: crate::ItemRevisionId = at.to_string().parse().unwrap();
    let frontiers = loro::Frontiers::from(head.id());
    let trimmed = whole
        .export(ExportMode::shallow_snapshot(&frontiers))
        .unwrap();
    let mut store = store_of(kind());
    store.merge(id, &trimmed).unwrap().unwrap();

    let owner = Change::new().set("owner", "ada");
    let elsewhere: ItemVersion = "1:2".parse().unwrap();
    for unknown in [&first, &elsewhere] {
        assert!(matches!(
            store.update(id, unknown, &owner),
            Err(Error::UnknownVersion { item, version }) if item == id && version == *unknown
        ));
    }
    store.update(id, &at, &owner).unwrap();
    assert_eq!(field(&store, id, "owner"), scalar("ada"));
    conflicts(store.update(id, &at, &Change::new().set("title", "Late")));
}

#[test]
fn changes_written_together_are_all_refused_for_one_conflict() {
    let mut store = store_of(kind());
    let (id, read) = read_task(&mut store);
    let (other, other_read) = read_task(&mut store);
    store
        .update(id, &read, &Change::new().set("owner", "ada"))
        .unwrap();
    let from = |id: ItemId, read: &ItemVersion, change: Change| {
        change.targeting(ChangeTarget::Update {
            id,
            read_at: Some(read.clone()),
        })
    };
    let refused = store.put_all([
        from(other, &other_read, Change::new().set("owner", "bob")),
        Change::create("task"),
        from(id, &read, Change::new().set("owner", "bob")),
    ]);
    assert!(matches!(refused, Err(Error::Conflict { item, .. }) if item == id));
    assert_eq!(field(&store, other, "owner"), None);
    assert_eq!(store.query(&Query::all()).unwrap().len(), 2);
    // Two of one item from one version are made apart: kept when they agree
    store
        .put_all([
            from(other, &other_read, Change::new().set("owner", "bob")),
            from(other, &other_read, Change::new().set("title", "Two")),
        ])
        .unwrap();
    assert_eq!(field(&store, other, "owner"), scalar("bob"));
    assert_eq!(field(&store, other, "title"), scalar("Two"));
}

#[test]
fn a_late_update_of_a_large_item_is_kept_as_a_pending_update() {
    let mut store = store_of(kind());
    let body: String = (0..2_000).map(|_| ItemId::generate().to_string()).collect();
    let id = store
        .put(Change::create("task").set_text("body", body))
        .unwrap();
    let read = version(&store, id);
    store
        .update(id, &read, &Change::new().set("title", "New"))
        .unwrap();
    store
        .update(id, &read, &Change::new().set("owner", "ada"))
        .unwrap();
    assert_eq!(pending_updates(&store, id), 2);
    assert_eq!(field(&store, id, "title"), scalar("New"));
    assert_eq!(field(&store, id, "owner"), scalar("ada"));
}
