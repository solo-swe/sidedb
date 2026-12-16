//! Two stores, each in its own SQLite file, syncing through a folder (S5's done-when): the spike's *concurrent writes
//! found* and *a corrupt blob refused*, and a blob of another item under an item's name refused.

use std::path::{Path, PathBuf};

use sidedb::{
    Change, FieldType, FolderTransport, ItemId, KindSchema, Refusal, RefusedItem, Scalar, Schema,
    Store, Value,
};

fn schema() -> Schema {
    Schema::new().kind(
        "task",
        KindSchema::new()
            .field("title", FieldType::Scalar)
            .field("status", FieldType::Scalar)
            .field("priority", FieldType::Scalar)
            .field("description", FieldType::Text),
    )
}

struct Setup {
    dir: PathBuf,
    a: Store,
    b: Store,
    transport: FolderTransport,
    id: ItemId,
}

/// Store a creates an item and syncs; store b syncs and has it
fn setup(name: &str) -> Setup {
    let dir = std::env::temp_dir().join(format!("sidedb-sync-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut a = Store::open(dir.join("a.sqlite"), schema()).unwrap();
    let mut b = Store::open(dir.join("b.sqlite"), schema()).unwrap();
    let mut transport = FolderTransport::new(dir.join("shared"));
    let id = a
        .put(
            Change::create("task")
                .set("title", "Sign-in page")
                .set("status", "todo")
                .set_text("description", "Some text to carry."),
        )
        .unwrap();
    a.sync(&mut transport).unwrap();
    assert_eq!(b.sync(&mut transport).unwrap().pulled, [id]);
    Setup {
        dir,
        a,
        b,
        transport,
        id,
    }
}

fn document_path(shared: &Path, id: ItemId) -> PathBuf {
    let name = id.to_string();
    shared
        .join("items")
        .join(&name[name.len() - 2..])
        .join(format!("{name}.loro"))
}

fn status(store: &Store, id: ItemId) -> Option<Value> {
    store.get(id).unwrap().unwrap().field("status").cloned()
}

#[test]
fn concurrent_writes_found() {
    let Setup {
        dir,
        mut a,
        mut b,
        mut transport,
        id,
    } = setup("concurrent");
    a.put(
        Change::update(id)
            .set("status", "in_progress")
            .set("title", "The sign-in page"),
    )
    .unwrap();
    b.put(
        Change::update(id)
            .set("status", "done")
            .set("priority", "P1"),
    )
    .unwrap();
    assert_eq!(b.sync(&mut transport).unwrap().concurrent_writes.len(), 0);
    let report = a.sync(&mut transport).unwrap();
    assert_eq!(report.concurrent_writes.len(), 1);
    let write = &report.concurrent_writes[0];
    assert_eq!(write.field, "status");
    assert_eq!(
        (write.ours.clone(), write.theirs.clone()),
        (
            Some(Scalar::from("in_progress")),
            Some(Scalar::from("done"))
        )
    );
    b.sync(&mut transport).unwrap();
    assert_eq!(a.get(id).unwrap(), b.get(id).unwrap());
    // Closed first: Windows doesn't delete a file that is open
    drop((a, b));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_corrupt_blob_refused() {
    let Setup {
        dir,
        a: _,
        mut b,
        mut transport,
        id,
    } = setup("corrupt");
    let path = document_path(&dir.join("shared"), id);
    let mut bytes = std::fs::read(&path).unwrap();
    let middle = bytes.len() / 2;
    bytes[middle] ^= 0xff;
    std::fs::write(&path, &bytes).unwrap();
    // A version that claims changes b lacks, so b fetches the broken document
    let mut writer = Store::open(dir.join("c.sqlite"), schema()).unwrap();
    let mut other_transport = FolderTransport::new(dir.join("other"));
    let other = writer.put(Change::create("task")).unwrap();
    writer.sync(&mut other_transport).unwrap();
    let version_of = |root: &Path, id: ItemId| document_path(root, id).with_extension("version");
    std::fs::copy(
        version_of(&dir.join("other"), other),
        version_of(&dir.join("shared"), id),
    )
    .unwrap();

    let before = b.get(id).unwrap();
    let report = b.sync(&mut transport).unwrap();
    assert_eq!(
        report.refused,
        [RefusedItem {
            item: id,
            reason: Refusal::Corrupt
        }]
    );
    assert_eq!(b.get(id).unwrap(), before);
    assert_eq!(status(&b, id), Some(Value::Scalar("todo".into())));
    drop((b, writer));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_blob_of_another_item_under_an_items_name_is_refused() {
    let Setup {
        dir,
        mut a,
        mut b,
        mut transport,
        id,
    } = setup("wrong-item");
    let other = a
        .put(Change::create("task").set("status", "other"))
        .unwrap();
    // More changes than the item has, so the planted version claims changes b lacks and b fetches it
    for n in 0..100_i64 {
        a.put(Change::update(other).set("priority", n)).unwrap();
    }
    a.sync(&mut transport).unwrap();
    let shared = dir.join("shared");
    std::fs::copy(document_path(&shared, other), document_path(&shared, id)).unwrap();
    std::fs::copy(
        document_path(&shared, other).with_extension("version"),
        document_path(&shared, id).with_extension("version"),
    )
    .unwrap();

    let before = b.get(id).unwrap();
    let report = b.sync(&mut transport).unwrap();
    assert!(
        report.refused.contains(&RefusedItem {
            item: id,
            reason: Refusal::WrongItem
        }),
        "{report:?}"
    );
    assert_eq!(b.get(id).unwrap(), before);
    drop((a, b));
    std::fs::remove_dir_all(dir).unwrap();
}
