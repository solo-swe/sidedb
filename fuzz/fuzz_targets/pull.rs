//! A pull's blobs (design §5): several documents a transport lists, each under an ID and a version the fuzzer chose,
//! duplicates and lies included, into a store holding some of the fixtures, with the default limits or small ones.
#![no_main]

use libfuzzer_sys::arbitrary::{self, Arbitrary};
use libfuzzer_sys::fuzz_target;
use sidedb::ItemId;
use sidedb::fuzzing::{SyncLimits, Version};
use sidedb_fuzz::{
    FIXTURES, ListedDocument, MemoryTransport, claimed_id, header_version, store_with_fixtures,
    sync_and_read,
};

#[derive(Arbitrary, Debug)]
struct Pull {
    /// How many fixtures the store holds first
    fixtures: u8,
    small_limits: bool,
    blobs: Vec<Blob>,
}

#[derive(Arbitrary, Debug)]
struct Blob {
    listed_as: ListedId,
    /// The version it's listed at, when these bytes decode as one; else its header's
    version: Vec<u8>,
    document: DocumentBytes,
}

#[derive(Arbitrary, Debug)]
enum DocumentBytes {
    Any(Vec<u8>),
    /// A fixture with bytes changed and its end cut: near enough to a real document to get past the header
    Fixture {
        n: u8,
        edits: Vec<(u16, u8)>,
        keep: u16,
    },
}

impl DocumentBytes {
    fn bytes(self) -> Vec<u8> {
        match self {
            Self::Any(bytes) => bytes,
            Self::Fixture { n, edits, keep } => {
                let mut bytes = FIXTURES[usize::from(n) % FIXTURES.len()].to_vec();
                if !bytes.is_empty() {
                    for (at, value) in edits {
                        let at = usize::from(at) % bytes.len();
                        bytes[at] = value;
                    }
                }
                let len = bytes.len();
                bytes.truncate(len - usize::from(keep) % (len / 8 + 1));
                bytes
            }
        }
    }
}

#[derive(Arbitrary, Debug)]
enum ListedId {
    /// The ID the document claims, when it claims one
    Claimed,
    /// A fixture's, whatever the document claims
    Fixture(u8),
    /// Any ID
    Any(u128),
}

fuzz_target!(|pull: Pull| {
    let documents = pull
        .blobs
        .into_iter()
        .take(16)
        .map(|blob| {
            let document = blob.document.bytes();
            let fixture = |n: u8| claimed_id(FIXTURES[usize::from(n) % FIXTURES.len()]);
            let id = match blob.listed_as {
                ListedId::Claimed => claimed_id(&document).or_else(|| fixture(0)),
                ListedId::Fixture(n) => fixture(n),
                ListedId::Any(n) => format!("{:032x}", n).parse::<ItemId>().ok(),
            }
            .expect("a fixture claims its ID");
            let version =
                Version::from_bytes(&blob.version).unwrap_or_else(|_| header_version(&document));
            ListedDocument {
                id,
                version,
                document,
            }
        })
        .collect();
    let limits = if pull.small_limits {
        SyncLimits {
            document_bytes: 2048,
            pull_bytes: 4096,
            history_bytes: 512,
            ..SyncLimits::default()
        }
    } else {
        SyncLimits::default()
    };
    let mut store = store_with_fixtures(usize::from(pull.fixtures) % (FIXTURES.len() + 1));
    sync_and_read(&mut store, &mut MemoryTransport::new(documents), limits);
});
