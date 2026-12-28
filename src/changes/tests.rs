use std::time::Duration;

use super::*;

const S: i64 = 1_000;

fn replica() -> ReplicaId {
    "01a27ddc-804f-755b-a4f4-fb8e8a3ca53d".parse().unwrap()
}

fn schedule(last_attempt: Option<i64>, failures: u32, pending_since: Option<i64>) -> Schedule {
    Schedule {
        last_attempt,
        attempts: 3,
        failures,
        pending_since,
        under_way: None,
    }
}

/// The jitter's lengthening of an interval, for the schedule above
fn lengthened(interval: i64) -> i64 {
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_precision_loss,
        reason = "a tenth of an interval"
    )]
    let extra = (interval as f64 * jitter(replica(), 3)) as i64;
    interval + extra
}

#[test]
fn a_cursor_reads_back_what_it_writes_and_other_text_is_refused() {
    let cursor = Cursor {
        replica: replica(),
        seq: 42,
    };
    assert_eq!(
        cursor.to_string(),
        "01a27ddc-804f-755b-a4f4-fb8e8a3ca53d.42"
    );
    assert_eq!(cursor.to_string().parse(), Ok(cursor));
    for wrong in [
        "",
        "42",
        "01a27ddc-804f-755b-a4f4-fb8e8a3ca53d",
        "01a27ddc-804f-755b-a4f4-fb8e8a3ca53d.",
        "01a27ddc-804f-755b-a4f4-fb8e8a3ca53d.-1",
        "01a27ddc-804f-755b-a4f4-fb8e8a3ca53d.+1",
        "01a27ddc-804f-755b-a4f4-fb8e8a3ca53d.1x",
        "01a27ddc-804f-755b-a4f4-fb8e8a3ca53d.99999999999999999999",
        "not-a-replica.1",
    ] {
        assert_eq!(wrong.parse::<Cursor>(), Err(MalformedCursor), "{wrong:?}");
    }
}

#[test]
fn a_change_source_reads_back_its_name() {
    for source in [
        ChangeSource::Write,
        ChangeSource::Pull,
        ChangeSource::Resolve,
    ] {
        assert_eq!(ChangeSource::parse(source.as_str()), Some(source));
    }
    // A code migration's row, which a store before format 6 logged, was its own write
    assert_eq!(ChangeSource::parse("migration"), Some(ChangeSource::Write));
    assert_eq!(ChangeSource::parse("refused"), None);
}

#[test]
fn a_failure_kind_reads_back_its_name_and_one_unknown_reads_as_other() {
    for kind in [
        SyncFailureKind::Unreachable,
        SyncFailureKind::Refused,
        SyncFailureKind::Other,
    ] {
        assert_eq!(SyncFailureKind::parse(kind.as_str()), kind);
        assert_eq!(
            serde_json::to_string(&kind).unwrap(),
            format!("{:?}", kind.as_str())
        );
    }
    assert_eq!(
        SyncFailureKind::parse("a later one"),
        SyncFailureKind::Other
    );
}

#[test]
fn a_policy_out_of_its_bounds_is_invalid_and_one_at_them_is_not() {
    let secs = Duration::from_secs;
    assert_eq!(SyncPolicy::default().invalid(), None);
    let at_bounds = SyncPolicy::default()
        .every(SyncPolicy::MIN_INTERVAL)
        .after_write(SyncPolicy::MIN_INTERVAL)
        .backoff_cap(SyncPolicy::MIN_INTERVAL);
    assert_eq!(at_bounds.invalid(), None);
    for (policy, says) in [
        (SyncPolicy::default().every(secs(4)), "under the 5s allowed"),
        (
            SyncPolicy::default().after_write(secs(61)),
            "over the interval",
        ),
        (
            SyncPolicy::default().backoff_cap(secs(59)),
            "under the interval",
        ),
    ] {
        let reason = policy.invalid().unwrap();
        assert!(reason.contains(says), "{reason}");
    }
}

#[test]
fn the_jitter_is_the_same_for_a_replica_and_attempt_and_under_a_tenth() {
    assert_eq!(jitter(replica(), 7), jitter(replica(), 7));
    let fractions: Vec<f64> = (0..200).map(|attempt| jitter(replica(), attempt)).collect();
    assert!(fractions.iter().all(|f| (0.0..0.1).contains(f)));
    // Spread, not one value: replicas that started together drift apart
    assert!(fractions.iter().any(|f| *f < 0.03) && fractions.iter().any(|f| *f > 0.07));
    let other: ReplicaId = "01a27ddc-804f-755b-a4f4-fb8e8a3ca53e".parse().unwrap();
    assert_ne!(jitter(replica(), 7), jitter(other, 7));
}

#[test]
fn a_sync_is_due_by_each_rule() {
    let policy = SyncPolicy::default();
    let due = |schedule: Schedule, immediate| next_due(&policy, &schedule, replica(), immediate);
    // Never synced: due at once
    assert_eq!(due(schedule(None, 0, None), false), i64::MIN);
    assert_eq!(due(schedule(None, 3, Some(5)), true), i64::MIN);
    // The interval since the last attempt, lengthened by the jitter
    assert_eq!(due(schedule(Some(0), 0, None), false), lengthened(60 * S));
    assert!(lengthened(60 * S) >= 60 * S && lengthened(60 * S) < 66 * S);
    // A pending write: its delay after the write, or at once for a zero timeout; never later than the interval
    assert_eq!(due(schedule(Some(0), 0, Some(10 * S)), false), 15 * S);
    assert_eq!(due(schedule(Some(0), 0, Some(10 * S)), true), 10 * S);
    assert_eq!(
        due(schedule(Some(0), 0, Some(70 * S)), false),
        lengthened(60 * S)
    );
}

#[test]
fn failures_back_off_doubling_up_to_the_cap_and_a_pending_write_waits_too() {
    let policy = SyncPolicy::default();
    let due = |failures, pending: Option<i64>, immediate| {
        next_due(
            &policy,
            &schedule(Some(0), failures, pending),
            replica(),
            immediate,
        )
    };
    for (failures, interval) in [
        (1, 120 * S),
        (2, 240 * S),
        (3, 480 * S),
        (4, 900 * S),
        (5, 900 * S),
        (40, 900 * S),
    ] {
        assert_eq!(
            due(failures, None, false),
            lengthened(interval),
            "{failures}"
        );
        // An offline command doesn't try at every run
        assert_eq!(
            due(failures, Some(S), true),
            lengthened(interval),
            "{failures}"
        );
    }
}

#[test]
fn while_a_sync_is_under_way_none_is_due_but_an_immediate_one_for_a_write_since() {
    let policy = SyncPolicy::default();
    let due = |failures, written_since, immediate| {
        let schedule = Schedule {
            under_way: Some(SyncUnderWay {
                renewed: 20 * S,
                written_since,
            }),
            ..schedule(Some(0), failures, Some(S))
        };
        next_due(&policy, &schedule, replica(), immediate)
    };
    assert_eq!(due(0, None, false), 35 * S, "once it would count as killed");
    assert_eq!(due(0, None, true), 35 * S);
    assert_eq!(due(0, Some(22 * S), false), 35 * S);
    assert_eq!(due(0, Some(22 * S), true), 22 * S);
    // Failing before it: the backoff holds for the write too
    assert_eq!(due(1, Some(22 * S), true), lengthened(120 * S));
    // Nothing pending: the interval, when that is later
    let idle = Schedule {
        under_way: Some(SyncUnderWay {
            renewed: 20 * S,
            written_since: None,
        }),
        ..schedule(Some(0), 0, None)
    };
    assert_eq!(
        next_due(&policy, &idle, replica(), false),
        lengthened(60 * S)
    );
}

#[test]
fn changes_are_empty_only_with_no_item_and_no_refusal() {
    let mut changes = Changes {
        cursor: Cursor {
            replica: replica(),
            seq: 0,
        },
        items: Vec::new(),
        refused: Vec::new(),
        complete: true,
        sync: SyncStatus::default(),
    };
    assert!(changes.is_empty());
    changes.refused.push(RefusedItem {
        item: "01a27ddc-804f-755b-a4f4-fb8e8a3ca53d".parse().unwrap(),
        reason: crate::Refusal::Corrupt,
    });
    assert!(!changes.is_empty());
}
