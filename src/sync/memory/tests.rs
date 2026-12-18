use loro::LoroDoc;

use super::*;

fn record() -> ReplicaRecord {
    ReplicaRecord {
        replica: ReplicaId::generate(),
        time: 0,
        merged_all: true,
        forget_before: 0,
    }
}

/// A document with one change by `peer`, and its version.
fn document(peer: u64) -> (Vec<u8>, Version) {
    let doc = LoroDoc::new();
    doc.set_peer_id(peer).unwrap();
    doc.get_map("m").insert("k", 1).unwrap();
    doc.commit();
    (
        doc.export(loro::ExportMode::snapshot()).unwrap(),
        Version(doc.oplog_vv()),
    )
}

#[test]
fn a_push_lands_whole_at_the_finish_and_only_in_its_database() {
    let remote = RemoteHandle::default();
    let mut ours = MemoryTransport::new(remote.clone(), "tasks");
    let mut other = MemoryTransport::new(remote.clone(), "notes");
    let id = ItemId::generate();
    let (bytes, version) = document(1);

    assert!(ours.list().unwrap().is_empty());
    ours.store(id, &bytes, &version, None).unwrap();
    // Nothing lands before the finish
    assert!(
        MemoryTransport::new(remote.clone(), "tasks")
            .list()
            .unwrap()
            .is_empty()
    );
    assert_eq!(ours.finish(&record()).unwrap(), Vec::<ReplicaId>::new());

    let listed = MemoryTransport::new(remote.clone(), "tasks")
        .list()
        .unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!((listed[0].id, &listed[0].version), (id, &version));
    assert_eq!(ours.fetch(id).unwrap(), bytes);
    assert!(other.list().unwrap().is_empty());
    assert!(other.fetch(id).is_err(), "another database's item");
    // Only a database something was pushed to is shared
    let names: Vec<String> = remote.lock().unwrap().names().map(str::to_owned).collect();
    assert_eq!(names, ["tasks"]);
}

#[test]
fn a_store_or_a_finish_after_another_replicas_push_is_a_conflict() {
    let remote = RemoteHandle::default();
    let id = ItemId::generate();
    let (first, first_version) = document(1);
    let (second, second_version) = document(2);

    // Another replica pushed between this one's list and its store
    let mut late = MemoryTransport::new(remote.clone(), "tasks");
    late.list().unwrap();
    let mut early = MemoryTransport::new(remote.clone(), "tasks");
    early.list().unwrap();
    early.store(id, &first, &first_version, None).unwrap();
    early.finish(&record()).unwrap();
    assert!(matches!(
        late.store(id, &second, &second_version, None),
        Err(TransportError::Conflict)
    ));

    // ...or between its store and its finish: nothing of it lands
    let mut slow = MemoryTransport::new(remote.clone(), "tasks");
    slow.list().unwrap();
    slow.store(id, &second, &second_version, Some(&first_version))
        .unwrap();
    let mut fast = MemoryTransport::new(remote.clone(), "tasks");
    fast.list().unwrap();
    fast.store(id, &second, &second_version, Some(&first_version))
        .unwrap();
    fast.finish(&record()).unwrap();
    assert!(matches!(
        slow.finish(&record()),
        Err(TransportError::Conflict)
    ));
    assert_eq!(
        MemoryTransport::new(remote, "tasks").list().unwrap()[0].version,
        second_version
    );
}

#[test]
fn a_list_drops_what_an_unfinished_sync_staged() {
    let remote = RemoteHandle::default();
    let mut transport = MemoryTransport::new(remote.clone(), "tasks");
    let (bytes, version) = document(1);
    transport.list().unwrap();
    transport
        .store(ItemId::generate(), &bytes, &version, None)
        .unwrap();
    transport.list().unwrap();
    transport.finish(&record()).unwrap();
    assert!(transport.list().unwrap().is_empty());
}

/// A sync of the item `id` through `transport`, a lent one: each call goes through the lending impl.
fn sync_through(mut transport: impl Transport, id: ItemId, bytes: &[u8], version: &Version) {
    transport.list().unwrap();
    transport.store(id, bytes, version, None).unwrap();
    transport.finish(&record()).unwrap();
    assert_eq!(transport.fetch(id).unwrap(), bytes);
    assert_eq!(transport.last_revision(), None);
    // It keeps no history: nothing is trimmed
    assert_eq!(transport.trim_floor(id, 0).unwrap(), None);
}

#[test]
fn a_lent_transport_is_the_transport_it_lends() {
    let remote = RemoteHandle::default();
    let mut owned = MemoryTransport::new(remote.clone(), "tasks");
    let id = ItemId::generate();
    let (bytes, version) = document(1);
    sync_through(&mut owned, id, &bytes, &version);
    assert_eq!(owned.list().unwrap().len(), 1);
}
