//! What the spike didn't measure (S10): a sync's commit for 1, 20 and 1,000 changed items, the listing after another
//! replica's push (the tree diff), and a sync with nothing new. Printed with `--nocapture`; the bounds only catch a
//! cost that grows with the store instead of the change.

mod common;

use std::time::{Duration, Instant};

use common::{Scratch, transport};
use sidedb::{Change, ItemId, Transport};

fn timed<T>(f: impl FnOnce() -> T) -> (T, Duration) {
    let start = Instant::now();
    let value = f();
    (value, start.elapsed())
}

#[test]
fn a_syncs_cost_follows_its_change_not_the_store() {
    let scratch = Scratch::new("costs");
    let bare = scratch.bare("remote.git");
    let (clone_a, clone_b) = (scratch.clone_dir("a"), scratch.clone_dir("b"));
    let (mut a, mut b) = (scratch.store("a"), scratch.store("b"));
    let (mut to_a, mut to_b) = (transport(&clone_a, &bare), transport(&clone_b, &bare));

    let changes: Vec<Change> = (0..1000)
        .map(|n| Change::create("task").set("title", format!("Item {n}")))
        .collect();
    let ids: Vec<ItemId> = a.put_all(changes).unwrap();
    let (report, first) = timed(|| a.sync(&mut to_a).unwrap());
    assert_eq!(report.pushed.len(), 1000);
    let (report, pulled) = timed(|| b.sync(&mut to_b).unwrap());
    assert_eq!(report.pulled.len(), 1000);
    println!("1000 new items: push {first:?}, pull into an empty store {pulled:?}");

    for count in [1, 20, 1000] {
        let changes: Vec<Change> = ids[..count]
            .iter()
            .map(|id| Change::update(*id).set("status", format!("s{count}")))
            .collect();
        a.put_all(changes).unwrap();
        let (report, push) = timed(|| a.sync(&mut to_a).unwrap());
        assert_eq!(report.pushed.len(), count);
        let (listed, list) = timed(|| to_b.list().unwrap());
        assert_eq!(listed.len(), 1000);
        let (report, pull) = timed(|| b.sync(&mut to_b).unwrap());
        assert_eq!(report.pulled.len(), count);
        println!("{count} changed of 1000: push {push:?}, the tree diff {list:?}, pull {pull:?}");
    }

    let (report, quiet) = timed(|| b.sync(&mut to_b).unwrap());
    assert!(report.pulled.is_empty() && report.pushed.is_empty());
    println!("nothing new: {quiet:?}");
    assert!(
        quiet < Duration::from_secs(2),
        "a sync with nothing new took {quiet:?}"
    );
}
