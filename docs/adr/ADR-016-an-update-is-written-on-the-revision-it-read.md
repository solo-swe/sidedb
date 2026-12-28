# ADR-016: An update is written on the version of the item it read

- **Status:** accepted, 2026-12-28 (Hakan, in CR-86); built in SDB-102. Adds to [ADR-010](ADR-010-unsettled-clashes.md) (clashes) and changes `Items::update`
  ([ADR-006](ADR-006-one-shape-for-the-api-and-the-command.md))
- **Design:** §2.4, §3.3, §3.4, §6

## Context

Two processes on one device read a task, and each sets its `owner`. The second write replaces the first, and nobody is
told: no clash is listed. The same two writes on two devices merge, and the clash is listed on both.

The cause is what sidedb tells Loro. `Items::update` loads the item's latest document and commits on top of it, so the
history says that the writer knew every change before its own. It didn't: it had read an older state. A write made by
someone who saw the other value and one made by someone who didn't look the same, and only the first settles anything.

The same cause makes a saved form undo others' work. A form that writes back every field, also those the person left
alone, sets them to what they were when it was opened.

sidedb has what solves both without a lock: Loro merges writes made apart, and ADR-010 finds the ones that disagree.

## Decision

1. **An item says which version of it was read,** `Item::version()`, an `ItemVersion`: the last revisions of its history
   that no other follows, one, or more after a merge. It is opaque, with a text form, so it can go to a web page and come
   back with the form. Reading it costs no extra read: every item is read from its document.
2. **Every update names the version it was made from,** and returns the one it wrote, for the next. After a merge that
   version knows the update alone, not what it was merged with, which its caller never saw:

   ```rust
   let task = db.items().show(&[id])?.next().unwrap()?;
   // … a person edits it, and meanwhile another process writes
   match db.items().update(id, task.version(), &Change::new().set("owner", "ada")) {
       Ok(version) => { /* written: the next update of it names `version` */ }
       Err(Error::Conflict { clashes, .. }) => { /* read it again, decide, and write from what it is now */ }
       Err(other) => return Err(other.into()),
   }
   ```

3. **The change is made on that version and merged with what came since,** in one transaction, exactly as another device's
   would be. **It fails only when the two disagree:** when the merge would leave a clash that wasn't there, nothing is
   written, and `Error::Conflict` has each such clash, with both values and who wrote them. Being late is no failure by
   itself. Checked with Loro 1.21.1:

   | Written meanwhile | The late update | What comes of it |
   |---|---|---|
   | Nothing | Sets a field | Written |
   | Another field | Sets a field | Both are kept |
   | The same field | Sets another value | `Error::Conflict`, nothing written |
   | The same field | Sets the same value | Written: they agree |
   | The same field | Sets it to what it read | The other's value stands: the late update changes nothing |
   | Text, at its start | Adds at the end it read | Both edits, each in its place |
   | A list entry, an increment | Another of each | Both entries, both increments |

   A clash that a rule of the schema settles is no conflict: the rule decides, as it does in a sync.
4. **Which writes name a version:** every one that updates an item's fields and links, so also an update in
   `Items::import`, where one conflict refuses the whole import, as any refusal does. Not those that say what they replace
   already, or replace nothing: `create`, `delete`, `restore`, `revert`, and `Clashes::settle`, which names the clash.
5. **A late write has a Loro peer of its own.** The handle's may have written since that version, and one peer can't write
   twice from one point: Loro refuses it (`UsedOpID`). It is written with Loro's detached editing, which draws a new peer
   itself and works on a trimmed document; `fork_at` doesn't. An update from the latest version is written as today, by
   the handle's peer.
6. **A version the item doesn't hold is refused** (`Error::UnknownVersion`), and nothing is written: one from another
   device's copy that hasn't arrived, or one from before a trim. The caller reads the item again. A trim is rare: past
   1 MiB of history or when asked for, and only up to what every replica holds.
7. **The command:** `sidedb item show` and `--json` give the version, and `sidedb item update <ID> --read-at VERSION`
   requires it.

### Between devices

A conflict is refused only where it can be seen: against what this device's copy holds. Two devices that write apart
still both succeed, and the sync that brings the writes together lists the clash, as today.

**Claiming something, without a lock.** One of several agents is to take a task. Each sets a field that says who it is;
setting only a status isn't enough, as two that write one value agree.

- **On one device,** the second one's update fails.
- **Between devices,** the claim is followed by a sync that is asked for (`SyncOptions::now`). Git takes one push at a time
  and refuses the other, whose sync then pulls, merges and reports the clash. The task is claimed when the sync succeeded,
  pushed the item, and reported no clash of the field.
- **The second one backs off,** by settling the clash with the other's value. The field reads as either until then, as
  Loro's choice is arbitrary, and if the second one is killed first the clash stays listed. No rule belongs on this field:
  it couldn't know who came first.
- It holds among agents that follow it. One that is offline can't claim, only write, and its write clashes when it arrives.

## Alternatives

- **Naming a version is optional** (proposed at first): no caller breaks, but a late write by one that names none stays
  unseen, which is the defect.
- **Refusing any late write,** also one of another field: simpler to say, but it refuses writes that don't disagree, and a
  busy item would make every caller try again and again.
- **Writing the disagreeing change and listing the clash,** as between devices (proposed at first): nothing is ever refused,
  but the one who could decide at once, knowing both values, is let go.
- **A lock,** in the store file or as a git ref: it needs an expiry for a holder that is killed, and stops offline work.
- **Each handle remembering what it read:** nothing to pass around, but a handle is shared by many readers, and a form's
  read is long gone when it is saved, often in another process.
- **Naming the version by one revision** (`ItemRevisionId`): an item just merged has two last ones, and naming either says
  that the writer didn't see the other.

## Consequences

- **The API breaks,** in 0.8.0: `Items::update` takes a version and returns one, and so does the command. A script reads an
  item before it changes it, also to raise a counter.
- **What is stored doesn't change:** a late write is what two devices make today, and an older sidedb reads it.
- **A late write costs three ordinary ones:** 0.40 ms beside 0.13 ms (SDB-102, `cargo bench --bench index`, small items
  written several times). An update from the latest version costs what it did.
- **Each late write adds a peer** to the item's version, and counts as a change made apart, of which the search for clashes
  takes 2,000 in one item (ADR-010). A trim folds them away.
- **An item with 2,000 changes written apart lists no clashes** (ADR-010), so there a late write that disagrees isn't
  refused either.
- **§5:** an `ItemVersion` can come from outside. It is parsed strictly, with a limit on its length, and looked up in the
  item's own history.
- **The consistency guide** says that a late write that disagrees is refused on its device, rather than that there is no
  such thing, and has the claim above.

## Implementation

1. `ItemVersion`, `Items::update`, `Items::import`, `Error::Conflict` and `Error::UnknownVersion`, and the late write in the
   store. Tests: each row of the table; two updates from one version; a version with two last revisions; a clash listed
   before the write; a rule; a converted field; a deletion and a restore meanwhile; a version unknown, trimmed away, and at
   the trim itself; an import with one conflict; and, as a property, that a late write that isn't refused gives what the
   same write on another replica would. The cost of a late write is measured beside an ordinary one.
2. The command, the examples, the guide with the claim, and an integration test of two clones claiming one task through git.
