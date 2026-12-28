use loro::ExportMode;

use super::*;

/// A document of `peer`'s, with the changes of `from`.
fn document(peer: u64, from: Option<&LoroDoc>) -> LoroDoc {
    let doc = LoroDoc::new();
    if let Some(from) = from {
        doc.import(&from.export(ExportMode::all_updates()).unwrap())
            .unwrap();
    }
    doc.set_peer_id(peer).unwrap();
    doc
}

fn write(doc: &LoroDoc, key: &str) -> ItemVersion {
    doc.get_map("m").insert(key, 1).unwrap();
    doc.commit();
    ItemVersion::of(doc)
}

fn merge(into: &LoroDoc, from: &LoroDoc) {
    into.import(&from.export(ExportMode::all_updates()).unwrap())
        .unwrap();
}

/// A document two peers wrote apart, and its version, which ends with a revision of each.
fn merged() -> (LoroDoc, ItemVersion) {
    let a = document(1, None);
    write(&a, "base");
    let b = document(2, Some(&a));
    write(&a, "a");
    write(&b, "b");
    merge(&a, &b);
    let version = ItemVersion::of(&a);
    (a, version)
}

fn keys(doc: &LoroDoc) -> Vec<String> {
    let mut keys: Vec<String> = doc.get_map("m").keys().map(|key| key.to_string()).collect();
    keys.sort();
    keys
}

fn is_unknown(refused: Result<Option<u64>>, id: ItemId, version: &ItemVersion) -> bool {
    matches!(refused, Err(Error::UnknownVersion { item, version: named }) if item == id && named == *version)
}

#[test]
fn a_version_is_one_text_and_reads_back_from_it() {
    let one = write(&document(7, None), "a");
    assert_eq!(one.to_string(), "7:0");
    assert_eq!(one.to_string().parse(), Ok(one));
    let (_, two) = merged();
    assert_eq!(two.to_string(), "1:1+2:0");
    assert_eq!(two.to_string().parse(), Ok(two.clone()));
    assert_eq!(serde_json::to_string(&two).unwrap(), r#""1:1+2:0""#);
    for (peer, counter, held) in [(1, 1, true), (2, 0, true), (1, 0, false)] {
        assert_eq!(two.ends_with(ItemRevisionId { peer, counter }), held);
    }
}

#[test]
fn text_that_isnt_a_version_is_refused() {
    let many = |count: u64| {
        let heads: Vec<String> = (0..count).map(|peer| format!("{peer}:0")).collect();
        heads.join("+")
    };
    assert!(many(2_000).parse::<ItemVersion>().is_ok());
    let long = many(20_000);
    assert!(long.len() > MAX_TEXT);
    for text in [
        "", "+", "1", "1:", ":1", "latest", "1:2+", "+1:2", "1:2 ", "01:2", "1:02", "2:0+1:0",
        "1:2+1:2", "1:-2", "a:1", &long,
    ] {
        assert_eq!(
            text.parse::<ItemVersion>(),
            Err(MalformedItemVersion),
            "{}",
            &text[..text.len().min(20)]
        );
    }
}

#[test]
fn the_latest_version_takes_a_document_nowhere_however_it_is_named() {
    let (doc, latest) = merged();
    let id = ItemId::generate();
    assert_eq!(latest.check_out(id, &doc).unwrap(), None);
    // The latest beside a revision it knew
    let redundant: ItemVersion = "1:0+1:1+2:0".parse().unwrap();
    assert_eq!(redundant.check_out(id, &doc).unwrap(), None);
    assert_eq!(ItemVersion::of(&doc), latest);
    assert_eq!(doc.peer_id(), 1);
}

#[test]
fn an_earlier_version_is_written_by_a_new_peer_and_merged_with_what_came_since() {
    let doc = document(1, None);
    let first = write(&doc, "first");
    write(&doc, "second");
    let id = ItemId::generate();

    let peer = first.check_out(id, &doc).unwrap().unwrap();
    assert_ne!(peer, 1);
    assert_eq!(keys(&doc), ["first"]);
    let late = write(&doc, "late");
    assert_eq!(keys(&doc), ["first", "late"]);
    merge_back(&doc).unwrap();
    assert_eq!(keys(&doc), ["first", "late", "second"]);

    // The merge ends with both; the late write's own version knows the first alone
    let after = ItemVersion::of(&doc);
    assert!(after.ends_with(ItemRevisionId { peer, counter: 0 }));
    assert!(after.ends_with(ItemRevisionId {
        peer: 1,
        counter: 1
    }));
    let another = late.check_out(id, &doc).unwrap().unwrap();
    assert!(![1, peer].contains(&another));
    assert_eq!(keys(&doc), ["first", "late"]);
}

#[test]
fn an_earlier_version_with_two_last_revisions_is_written_too() {
    let (doc, both) = merged();
    write(&doc, "after");
    both.check_out(ItemId::generate(), &doc).unwrap().unwrap();
    assert_eq!(keys(&doc), ["a", "b", "base"]);
    write(&doc, "late");
    merge_back(&doc).unwrap();
    assert_eq!(keys(&doc), ["a", "after", "b", "base", "late"]);
}

#[test]
fn a_version_the_document_lacks_is_refused_and_leaves_it_as_it_is() {
    let (doc, latest) = merged();
    let id = ItemId::generate();
    for text in ["3:0", "1:2", "1:1+3:0", "2:1"] {
        let version: ItemVersion = text.parse().unwrap();
        assert!(
            is_unknown(version.check_out(id, &doc), id, &version),
            "{text}"
        );
    }
    assert_eq!(ItemVersion::of(&doc), latest);
}

#[test]
fn a_trimmed_document_is_written_from_its_trim_on_and_not_before() {
    let whole = document(1, None);
    let versions: Vec<ItemVersion> = ["a", "b", "c", "d"]
        .iter()
        .map(|key| write(&whole, key))
        .collect();
    let at = loro::Frontiers::from(loro::ID::new(1, 2));
    let trimmed = || {
        let doc = LoroDoc::new();
        doc.import(&whole.export(ExportMode::shallow_snapshot(&at)).unwrap())
            .unwrap();
        doc
    };
    let id = ItemId::generate();
    for before in &versions[..2] {
        assert!(is_unknown(before.check_out(id, &trimmed()), id, before));
    }
    let doc = trimmed();
    versions[2].check_out(id, &doc).unwrap().unwrap();
    write(&doc, "late");
    merge_back(&doc).unwrap();
    assert_eq!(keys(&doc), ["a", "b", "c", "d", "late"]);
    assert_eq!(versions[3].check_out(id, &trimmed()).unwrap(), None);
}
