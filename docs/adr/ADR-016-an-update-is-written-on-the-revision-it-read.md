# ADR-016: An update is written on the version of the item it read

- **Status:** proposed, 2026-12-28 (SDB-98). Adds to [ADR-010](ADR-010-unsettled-clashes.md) (clashes) and changes what
  `Items::update` returns ([ADR-006](ADR-006-one-shape-for-the-api-and-the-command.md))
- **Design:** §2.4, §3.3, §3.4, §6

## Context

Two processes on one device read a task, and each sets its `owner`. The second write replaces the first, and nobody is
told: no clash is listed. The same two writes on two devices merge, and the clash is listed on both.

The cause is what sidedb tells Loro. `Items::update` loads the item's latest document and commits on top of it, so the
history says that the writer knew every change before its own. It didn't: it had read an older state. A write made by
someone who saw the other value and one made by someone who didn't look the same, and only the first settles anything.

The same cause makes a saved form undo others' work. A form that writes back every field, also those the person left
alone, sets them to what they were when it was opened.

The usual answer is optimistic locking: refuse the write, and have the caller read and try again. sidedb has what
makes that unnecessary. Loro merges writes made apart, and ADR-010 finds the ones that disagree.

## Decision

1. **An item says which version of it was read,** `Item::version()`, an `ItemVersion`: the last revisions of its history
   that no other follows, one, or more after a merge. It is opaque, with a text form, so it can go to a web page and come
   back with the form. Reading it costs no extra read: every item is read from its document.
2. **An update can name the version it was made from:**

   ```rust
   let task = db.items().show(&[id])?.next().unwrap()?;
   // … a person edits it, and meanwhile another process writes
   let report = db.items().update(id, &Change::new().set("owner", "ada").read_at(task.version()))?;
   for clash in &report.clashes { /* ada, and what the other one wrote */ }
   ```

   The change is made on that version and merged with what came since, in one transaction, exactly as another device's
   would be. Nothing is refused for being late. Checked with Loro 1.21.1:

   | Written meanwhile | The late update | After it |
   |---|---|---|
   | Nothing | Sets a field | An ordinary write |
   | Another field | Sets a field | Both are kept |
   | The same field | Sets another value | A clash, with both values |
   | The same field | Sets it to what it read | The other's value stands: the late update changed nothing |
   | Text, at its start | Adds at the end it read | Both edits, each in its place |
   | A list entry, an increment | Another of each | Both entries, both increments |

   The schema's rules settle a clash found this way, as they do one a sync finds.
3. **`Items::update` returns what came of it:** an `UpdateReport` with the item's `version` now, and the `clashes` the
   update caused that no rule settled. Someone who writes twice names the version the first write returned: two updates
   that name one version were made apart, and clash with each other if they disagree.
4. **An update that names no version works as today:** it says that the writer means to replace whatever is there. That is
   right for a script that sets a value, and nothing written so far changes its meaning.
5. **A late write has a Loro peer of its own.** The handle's may have written since that version, and one peer can't write
   twice from one point: Loro refuses it (`UsedOpID`). It is written with Loro's detached editing, which draws a new peer
   itself and works on a trimmed document; `fork_at` doesn't. An update whose version is the latest is written as today,
   by the handle's peer.
6. **A version the item doesn't hold is refused,** and nothing is written: one from another device's copy that hasn't
   arrived, or one from before a trim. The caller reads the item again. A trim is rare: past 1 MiB of history or when
   asked for, and only up to what every replica holds.
7. **The command:** `sidedb item show` gives the version, and `sidedb item update <ID> --read-at VERSION` names it.

### Claiming something, without a lock

One of several agents is to take a task. Each sets a field that says who it is, naming the version it read; setting only
a status isn't enough, as two that write one value agree.

- **On one device,** the update's report says it at once: the one told of a clash came second.
- **Between devices,** the claim is followed by a sync that is asked for (`SyncOptions::now`). Git takes one push at a time
  and refuses the other, whose sync then pulls, merges and reports the clash. The task is claimed when the sync succeeded,
  pushed the item, and reported no clash of the field.
- **The second one backs off,** by settling the clash with the other's value. The field reads as either until then, as
  Loro's choice is arbitrary, and if the second one is killed first the clash stays listed. No rule belongs on this field:
  it couldn't know who came first.
- It holds among agents that follow it. One that is offline can't claim, only write, and its write clashes when it arrives.

## Alternatives

- **A conditional update, refused when the item changed:** the familiar one. It refuses writes that don't disagree, such as
  one of another field, and each caller needs a loop that reads and tries again. It would hold on one device only, so an
  application still needs clashes for the others. A caller who wants a refusal can compare versions and look at the report.
- **A lock,** in the store file or as a git ref: it needs an expiry for a holder that is killed, and stops offline work.
- **Requiring a version in every update:** no write could be late unnoticed, but every script would read before it sets a
  value, and each caller breaks. It can still come before 1.0.
- **Each handle remembering what it read:** nothing to pass around, but a handle is shared by many readers, and a form's
  read is long gone when it is saved, often in another process.
- **Naming the version by one revision** (`ItemRevisionId`): an item just merged has two last ones, and naming either says
  that the writer didn't see the other.

## Consequences

- **The API breaks:** `Items::update` returned nothing. A caller that ignores the result with `?;` still compiles.
- **A local write can now cause a clash,** not only settle one, so the index looks for clashes after a late write as after a
  pull. ADR-010's point 6 says otherwise, and design §3.3 with it.
- **What is stored doesn't change:** a late write is what two devices make today, and an older sidedb reads it.
- **Each late write adds a peer** to the item's version, and counts as a change made apart, of which the search for clashes
  takes 2,000 in one item (ADR-010). A trim folds them away.
- **An application gains by naming versions,** not by upgrading: atm's dashboard forms and its task claims are the first
  places.
- **§5:** an `ItemVersion` can come from outside. It is parsed strictly, with a limit on its length, and looked up in the
  item's own history.
- **The consistency guide** says that locking isn't needed rather than that there is none, and has the claim above.

## Implementation, once accepted

1. `ItemVersion`, `Change::read_at`, `UpdateReport`, and the late write in the store. Tests: each row of the table; two
   updates from one version; a version with two last revisions; a rule; a converted field; a deletion and a restore
   meanwhile; a version unknown, trimmed away, and at the trim itself; and, as a property, that a late write and the same
   write on another replica give the same item and clashes. The cost of a late write is measured beside an ordinary one.
2. The command, the guide with the claim, and an integration test of two clones claiming one task through git.
