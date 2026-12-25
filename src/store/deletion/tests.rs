use std::collections::BTreeSet;

use loro::LoroDoc;

use super::{DeletionRecord, RECORD_KIND};
use crate::ItemId;
use crate::item::{FIELDS, ITEM};

/// A record written by hand, as another replica could: `fields` set in its fields map.
fn record_of(fields: &[(&str, loro::LoroValue)]) -> DeletionRecord {
    let doc = LoroDoc::new();
    let meta = doc.get_map(ITEM);
    meta.insert("id", ItemId::DATABASE.to_string()).unwrap();
    meta.insert("kind", RECORD_KIND).unwrap();
    let map = doc.get_map(FIELDS);
    for (name, value) in fields {
        map.insert(name, value.clone()).unwrap();
    }
    doc.commit();
    DeletionRecord::of(&doc)
}

#[test]
fn a_record_reads_what_it_can_and_leaves_the_rest_out() {
    let item = ItemId::generate();
    let good = record_of(&[
        ("deletion:d1", 5.into()),
        (&format!("deleted:d1:{item}"), true.into()),
    ]);
    assert!(good.deleted());
    assert_eq!(good.set_aside(), BTreeSet::from([item]));

    let cases: Vec<Vec<(String, loro::LoroValue)>> = vec![
        // A deletion's time that isn't a number: no deletion
        vec![("deletion:d1".into(), "soon".into())],
        // Restored, however the restore's time reads
        vec![
            ("deletion:d1".into(), 5.into()),
            ("restore:d1".into(), 6.into()),
        ],
        // An item that isn't one, or isn't set aside
        vec![
            ("deletion:d1".into(), 5.into()),
            ("deleted:d1:not-an-id".into(), true.into()),
            (format!("deleted:d1:{item}"), false.into()),
            ("deleted:no-colon".into(), true.into()),
            ("other".into(), 1.into()),
        ],
    ];
    let expected = [(false, 0), (false, 0), (true, 0)];
    for (fields, (deleted, set_aside)) in cases.iter().zip(expected) {
        let fields: Vec<(&str, loro::LoroValue)> = fields
            .iter()
            .map(|(k, v)| (k.as_str(), v.clone()))
            .collect();
        let record = record_of(&fields);
        assert_eq!(record.deleted(), deleted, "{fields:?}");
        assert_eq!(record.set_aside().len(), set_aside, "{fields:?}");
    }
    // A restore's time that isn't a number restores nothing
    let unread = record_of(&[("deletion:d1", 5.into()), ("restore:d1", "now".into())]);
    assert!(unread.deleted());
    // A deletion that is text, not a time: no deletion
    let doc = LoroDoc::new();
    let meta = doc.get_map(ITEM);
    meta.insert("id", ItemId::DATABASE.to_string()).unwrap();
    meta.insert("kind", RECORD_KIND).unwrap();
    doc.get_map(FIELDS)
        .insert_container("deletion:d1", loro::LoroText::new())
        .unwrap()
        .insert(0, "5")
        .unwrap();
    doc.commit();
    assert_eq!(DeletionRecord::of(&doc), DeletionRecord::default());
    // Fields that read as text or a list, not a scalar, are left out
    let doc = LoroDoc::new();
    let meta = doc.get_map(ITEM);
    meta.insert("id", ItemId::DATABASE.to_string()).unwrap();
    meta.insert("kind", RECORD_KIND).unwrap();
    doc.get_text("text:deletion:d1").insert(0, "5").unwrap();
    doc.get_list("list:deletion:d2").push(5).unwrap();
    doc.commit();
    assert_eq!(DeletionRecord::of(&doc), DeletionRecord::default());
    // A document that isn't the record reads as none
    let doc = LoroDoc::new();
    doc.get_map(ITEM).insert("id", "wrong").unwrap();
    doc.commit();
    assert_eq!(DeletionRecord::of(&doc), DeletionRecord::default());
}

#[test]
fn the_latest_deletion_is_the_last_made_and_by_name_when_made_together() {
    let record = record_of(&[
        ("deletion:a", 5.into()),
        ("deletion:b", 5.into()),
        ("deletion:c", 4.into()),
    ]);
    assert_eq!(record.latest(), Some("b"));
    assert_eq!(record_of(&[]).restorable(), 0);
}
