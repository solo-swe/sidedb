use loro::{ExportMode, LoroDoc};

use super::*;

/// A map of the document no field is in.
const META: &str = "meta";

const ITEM_ID: &str = "01a29fad-95a6-762b-9f6d-9bec3ecf1b9b";

fn revision(text: &str) -> ItemRevisionId {
    text.parse().unwrap()
}

fn sides(revisions: &[&str]) -> Vec<ClashSide> {
    revisions
        .iter()
        .map(|text| ClashSide {
            value: None,
            revision: revision(text),
            author: None,
            time: None,
        })
        .collect()
}

#[test]
fn an_id_is_one_word_and_reads_back_whatever_the_fields_name() {
    let item: ItemId = ITEM_ID.parse().unwrap();
    for (field, written) in [
        ("title", "title"),
        ("due_date-2", "due_date-2"),
        ("a.b+c %", "a%2Eb%2Bc%20%25"),
        ("größe", "gr%C3%B6%C3%9Fe"),
        ("\u{1b}[2J\n", "%1B%5B2J%0A"),
        ("", ""),
    ] {
        // In one order, whatever its sides'
        let id = ClashId::new(item, field, &sides(&["7:1", "3:40", "3:5"]));
        let text = id.to_string();
        assert_eq!(text, format!("{ITEM_ID}.{written}.3:5+3:40+7:1"));
        assert_eq!(text.parse(), Ok(id));
    }
}

#[test]
fn text_that_isnt_an_id_as_written_is_refused() {
    for text in [
        String::new(),
        ITEM_ID.to_owned(),
        format!("{ITEM_ID}.title"),
        format!("{ITEM_ID}.title."),
        // One side is no clash, and neither is one named twice
        format!("{ITEM_ID}.title.1:2"),
        format!("{ITEM_ID}.title.1:2+1:2"),
        format!("{ITEM_ID}.title.1:2+1:2+3:4"),
        // One text for each
        format!("{ITEM_ID}.title.3:4+1:2"),
        format!("{ITEM_ID}.title.01:2+3:4"),
        format!("{ITEM_ID}.title.1:2+3:4+"),
        format!("{ITEM_ID}.title.1:2+3:4\n"),
        format!("{}.title.1:2+3:4", ITEM_ID.to_uppercase()),
        format!("{ITEM_ID}.%74itle.1:2+3:4"),
        format!("{ITEM_ID}.%c3%b6.1:2+3:4"),
        format!("{ITEM_ID}.a b.1:2+3:4"),
        // Not a name
        format!("{ITEM_ID}.%.1:2+3:4"),
        format!("{ITEM_ID}.%2.1:2+3:4"),
        format!("{ITEM_ID}.%zz.1:2+3:4"),
        format!("{ITEM_ID}.%é.1:2+3:4"),
        format!("{ITEM_ID}.%FF.1:2+3:4"),
        "x.title.1:2+3:4".to_owned(),
    ] {
        assert_eq!(text.parse::<ClashId>(), Err(MalformedClashId), "{text:?}");
    }
    assert_eq!(
        MalformedClashId.to_string(),
        "not a clash: one is the id a list of clashes gave"
    );
}

/// `base` as peer `peer` goes on from it.
fn replica(base: &LoroDoc, peer: u64) -> LoroDoc {
    let doc = LoroDoc::new();
    doc.import(&base.export(ExportMode::snapshot()).unwrap())
        .unwrap();
    doc.set_peer_id(peer).unwrap();
    doc
}

fn write(doc: &LoroDoc, value: impl Into<loro::LoroValue>) {
    doc.get_map(FIELDS).insert("title", value).unwrap();
    doc.commit();
}

fn merge(into: &LoroDoc, from: &LoroDoc) {
    into.import(&from.export(ExportMode::all_updates()).unwrap())
        .unwrap();
}

/// A document with a title, written by peer 1.
fn base() -> LoroDoc {
    let doc = LoroDoc::new();
    doc.set_peer_id(1).unwrap();
    write(&doc, "T");
    doc
}

#[test]
fn two_writes_apart_clash_unless_their_values_agree() {
    let nan = f64::NAN;
    let cases: [(loro::LoroValue, loro::LoroValue, bool); 6] = [
        ("a".into(), "b".into(), true),
        ("a".into(), "a".into(), false),
        (1_i64.into(), "1".into(), true),
        (loro::LoroValue::Null, "a".into(), true),
        (nan.into(), nan.into(), false),
        (nan.into(), 1.5.into(), true),
    ];
    for (one, two, clash) in cases {
        let (a, b) = (replica(&base(), 2), replica(&base(), 3));
        write(&a, one.clone());
        write(&b, two.clone());
        merge(&a, &b);
        let found = field_clashes(&a).unwrap();
        assert_eq!(found.contains_key("title"), clash, "{one:?}, {two:?}");
    }
}

/// A document where peer 3 made `apart` changes that didn't know peer 2's title, its own title last.
fn written_apart(apart: usize) -> LoroDoc {
    let (a, b) = (replica(&base(), 2), replica(&base(), 3));
    write(&a, "Ours");
    for n in 1..apart {
        b.get_map(META)
            .insert("n", i64::try_from(n).unwrap())
            .unwrap();
        // Two changes with one message, one right after the other, are one
        b.set_next_commit_message(&n.to_string());
        b.commit();
    }
    write(&b, "Theirs");
    merge(&a, &b);
    a
}

#[test]
fn a_document_with_more_changes_written_apart_than_the_limit_has_no_clash_listed() {
    for (apart, found) in [(1, 1), (MAX_APART, 1), (MAX_APART + 1, 0)] {
        let doc = written_apart(apart);
        assert_eq!(field_clashes(&doc).unwrap().len(), found, "{apart}");
        assert_eq!(trim_limit(&doc).unwrap().is_some(), found == 1, "{apart}");
    }
}

#[test]
fn a_trim_may_go_as_far_as_every_side_knew_and_keeps_the_clash() {
    let base = base();
    assert_eq!(trim_limit(&base).unwrap(), None);
    let (a, b) = (replica(&base, 2), replica(&base, 3));
    // Known to a's side alone
    a.get_map(META).insert("n", 1).unwrap();
    a.commit();
    write(&a, "Ours");
    write(&b, "Theirs");
    merge(&a, &b);
    a.get_map(META).insert("n", 2).unwrap();
    a.commit();
    let limit = trim_limit(&a).unwrap().unwrap();
    assert_eq!(limit, base.oplog_vv());

    let before = field_clashes(&a).unwrap().remove("title").unwrap();
    let trimmed = LoroDoc::new();
    let at = a.vv_to_frontiers(&limit);
    trimmed
        .import(&a.export(ExportMode::shallow_snapshot(&at)).unwrap())
        .unwrap();
    assert!(trimmed.is_shallow());
    let after = field_clashes(&trimmed).unwrap().remove("title").unwrap();
    let shown = |writes: &[FieldWrite]| -> Vec<(Option<Scalar>, ID)> {
        writes.iter().map(|w| (w.value.clone(), w.op)).collect()
    };
    assert_eq!(shown(&after), shown(&before));
    // It may go no further, however often it's asked
    assert_eq!(trim_limit(&trimmed).unwrap(), Some(limit));
}

#[test]
fn what_two_versions_share_is_the_lesser_of_each_peers() {
    let version = |peers: &[(u64, i32)]| {
        let mut version = VersionVector::new();
        for (peer, counter) in peers {
            version.insert(*peer, *counter);
        }
        version
    };
    let (a, b) = (
        version(&[(1, 5), (2, 3), (4, 1)]),
        version(&[(1, 2), (2, 9), (3, 7)]),
    );
    for shared in [common(&a, &b), common(&b, &a)] {
        assert_eq!(shared, version(&[(1, 2), (2, 3)]));
    }
    assert_eq!(common(&a, &version(&[])), version(&[]));
}
