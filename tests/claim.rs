//! Claiming a task without a lock (ADR-016), as the consistency guide says to: one of two wins on one clone by a refused
//! update, and between two clones by whose push git took first.

#[path = "common/git.rs"]
mod common;

use common::{Scratch, create, field, item, open, sync};
use sidedb::{Change, ClashQuery, Database, Error, ItemId, Scalar, SyncOptions, Value};

const CLAIM: &str = "status";

/// Whether `who` has the task: the claim, then a sync that pushes it and finds no other.
fn claim(db: &Database, id: ItemId, who: &str) -> sidedb::Result<bool> {
    let task = item(db, id);
    match db
        .items()
        .update(id, task.version(), &Change::new().set(CLAIM, who))
    {
        Ok(_) => confirm(db, id, who),
        Err(Error::Conflict { .. }) => Ok(false),
        Err(error) => Err(error),
    }
}

/// Shares the claim `who` wrote, and backs off when someone else's was there first.
fn confirm(db: &Database, id: ItemId, who: &str) -> sidedb::Result<bool> {
    let now = SyncOptions::new().now();
    let report = db.sync_with(&now)?.unwrap_or_default();
    let clash = report
        .clashes
        .iter()
        .find(|clash| clash.item == id && clash.field == CLAIM);
    let Some(clash) = clash else {
        return Ok(report.pushed.contains(&id));
    };
    let mine = Some(Scalar::from(who));
    let first = clash.sides.iter().find(|side| side.value != mine).unwrap();
    db.clashes().settle(&clash.id, first.value.clone())?;
    db.sync_with(&now)?;
    Ok(false)
}

fn holder(db: &Database, id: ItemId) -> Option<Value> {
    field(db, id, CLAIM)
}

#[test]
fn one_of_two_clones_claims_a_task_and_the_other_backs_off() {
    let scratch = Scratch::new("claim");
    let remote = scratch.bare("remote.git");
    let (a, b) = (
        open(&scratch.clone_of("a", &remote)),
        open(&scratch.clone_of("b", &remote)),
    );
    let id = create(&a, &Change::new().set("title", "Sign-in page"));
    sync(&a);
    sync(&b);

    // Each writes its claim before it can know of the other's
    let read = item(&b, id);
    let late = Change::new().set(CLAIM, "bob");
    b.items().update(id, read.version(), &late).unwrap();
    assert!(claim(&a, id, "ada").unwrap());
    assert!(!confirm(&b, id, "bob").unwrap());

    sync(&a);
    let ada = Some(Value::Scalar("ada".into()));
    for db in [&a, &b] {
        assert_eq!(holder(db, id), ada);
        assert_eq!(db.clashes().list(&ClashQuery::new()).unwrap().entries, []);
    }
}

#[test]
fn one_of_two_handles_of_a_clone_claims_a_task() {
    let scratch = Scratch::new("claim-local");
    let remote = scratch.bare("remote.git");
    let clone = scratch.clone_of("a", &remote);
    let (one, two) = (open(&clone), open(&clone));
    let id = create(&one, &Change::new().set("title", "Sign-in page"));
    let read = item(&two, id);
    assert!(claim(&one, id, "ada").unwrap());
    let late = Change::new().set(CLAIM, "bob");
    assert!(matches!(
        two.items().update(id, read.version(), &late),
        Err(Error::Conflict { clashes, .. }) if clashes[0].field == CLAIM
    ));
    assert_eq!(holder(&two, id), Some(Value::Scalar("ada".into())));
}
