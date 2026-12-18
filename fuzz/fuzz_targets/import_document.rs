//! One document from a remote, imported (design §5): its bytes are the fuzzer's, listed under the ID they claim (so
//! the identity check passes and the merge runs) or a fixed one. The store holds the fixtures, so a mutated fixture
//! merges into the history it came from.
#![no_main]

use libfuzzer_sys::fuzz_target;
use sidedb::ItemId;
use sidedb::fuzzing::SyncLimits;
use sidedb_fuzz::{
    ListedDocument, MemoryTransport, claimed_id, header_version, store_with_fixtures, sync_and_read,
};

const UNCLAIMED: &str = "01a27b6c-0000-7000-8000-000000000000";

fuzz_target!(|document: &[u8]| {
    let id = claimed_id(document).unwrap_or_else(|| UNCLAIMED.parse::<ItemId>().unwrap());
    let mut transport = MemoryTransport::new(vec![ListedDocument {
        id,
        version: header_version(document),
        document: document.to_vec(),
    }]);
    let mut store = store_with_fixtures(sidedb_fuzz::FIXTURES.len());
    sync_and_read(&mut store, &mut transport, SyncLimits::default());
});
