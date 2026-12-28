use std::io::{Error, ErrorKind};

use super::{Refusal, TransportError};
use crate::SyncFailureKind;

#[test]
fn an_errors_failure_kind_is_gits_or_the_connections_and_other_for_the_rest() {
    let io = |kind| TransportError::Io(Error::from(kind));
    let git = |stderr: &str| TransportError::Git {
        command: "push".to_owned(),
        stderr: stderr.to_owned(),
    };
    let cases = [
        (git("[remote rejected]"), SyncFailureKind::Refused),
        (git("Connection refused"), SyncFailureKind::Unreachable),
        (
            io(ErrorKind::ConnectionRefused),
            SyncFailureKind::Unreachable,
        ),
        (io(ErrorKind::TimedOut), SyncFailureKind::Unreachable),
        // git isn't installed, or a file of the clone's can't be written: nothing of the remote's
        (io(ErrorKind::NotFound), SyncFailureKind::Other),
        (io(ErrorKind::PermissionDenied), SyncFailureKind::Other),
        (TransportError::MalformedVersion, SyncFailureKind::Other),
        (
            TransportError::NewerDocumentFormat {
                found: "2".to_owned(),
                supported: "1".to_owned(),
            },
            SyncFailureKind::Other,
        ),
    ];
    for (error, kind) in cases {
        assert_eq!(error.failure_kind(), kind, "{error}");
    }
}

#[test]
fn a_refusal_reads_back_its_text_and_other_text_reads_as_none() {
    let refusals = [
        Refusal::TooLarge {
            bytes: 9_000_000,
            limit: 8_388_608,
        },
        Refusal::Corrupt,
        Refusal::WrongItem,
        Refusal::TooFarBehind,
    ];
    for refusal in refusals {
        assert_eq!(
            Refusal::decode(&refusal.encode()),
            Some(refusal.clone()),
            "{refusal:?}"
        );
    }
    for wrong in [
        "",
        "unknown",
        "corrupt:1",
        "too_large",
        "too_large:1",
        "too_large:x:1",
        "too_large:1:-1",
        // A code migration's refusal, which a store before format 6 logged: no longer one
        "migration",
        "migration:1",
        "migration:3:no field",
    ] {
        assert_eq!(Refusal::decode(wrong), None, "{wrong:?}");
    }
}

#[test]
fn a_refusal_says_why_in_words() {
    for (refusal, says) in [
        (
            Refusal::TooLarge {
                bytes: 10,
                limit: 8,
            },
            "its document is 10 bytes, over the limit of 8",
        ),
        (Refusal::Corrupt, "its document is corrupt"),
        (Refusal::WrongItem, "its document holds another item"),
        (
            Refusal::TooFarBehind,
            "one side's history was trimmed past the other's changes",
        ),
    ] {
        assert_eq!(refusal.to_string(), says);
    }
}
