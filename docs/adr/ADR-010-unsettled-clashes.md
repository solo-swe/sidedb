# ADR-010: Unsettled clashes are read from an item's history, listed, and settled by a write

- **Status:** accepted, 2026-12-23 (Hakan, in CR-66; SDB-75); built in SDB-76. Changes
  [ADR-006](ADR-006-one-shape-for-the-api-and-the-command.md)'s §5 (where unsettled clashes are kept, and what a rule
  writes)
- **Design:** §3.3, §3.5, §4.2, §5, §6

## Context

Two replicas set one scalar field apart from each other. The merge keeps one value, arbitrarily, and a rule in the
schema or a person should decide. A person can't do that well today:

- **There is no list of clashes.** One comes out of the changes feed once. An application that missed it, or starts
  from nothing (`ChangesQuery::new()`), never hears of it.
- **A clash is forgotten.** It hangs on a row of the change log, which keeps 10,000 rows.
- **Only one replica knows.** The one whose sync merges the two writes records the clash. The others pull a document
  already merged, and see nothing.
- **Nothing says it's settled.** Writing the field again leaves the clash as it was reported.
- **It doesn't say who wrote each value.**

All five have one cause: a clash is kept as an event of one replica's sync, when it's a state of the item.

## Decision

1. **A clash is read from the item's history, never stored in the document.** A field has a clash when two or more
   writes of it are such that no later write knew of them, and their values differ. Those writes are its **sides**.

   Every replica holds the same history, so each finds the same clash, with the same sides, and none has to tell
   another. Checked with Loro 1.21.1, on a document two replicas wrote:

   | | The clash found |
   |---|---|
   | On each of the two, after they merged | Yes, the same |
   | On a third that only pulled the merged document | Yes, the same |
   | After a write of another field | Still there |
   | After a write of the field that knew both sides | Gone |
   | Settled by two people apart, with the same value | Gone |
   | Settled by two people apart, with different values | A new clash, between their two values |
   | Settled, then a write arrives that knew neither side | A new clash, between it and the settlement |

   As today, only scalar fields have clashes, and both sides writing one value is agreement. A clash can have more than
   two sides.

2. **Any later write of the field settles it,** by whoever and with whatever sidedb, when its writer held both sides.
   The value then stands because someone wrote it, no longer by chance. That the writer saw the other value isn't
   certain: an application that wants the person to see it shows the clash.
   - **Saving a form unchanged settles nothing:** a field set to the value it has writes nothing (Loro skips it).
   - **Deleting the item** doesn't settle a clash, it hides it: clashes of deleted items aren't listed, and come back
     if the item is restored.

3. **Settling is a call of its own, which writes even the value already kept.** The call unsets the field and sets
   it, in one revision: two operations, checked to clear the clash. It's an ordinary write, by its author, in the item's
   history, so there's no new stored format.

   **It names the clash the person looked at, and is refused if that changed since** (`Error::ClashChanged`): another
   side arrived, or somebody settled it. A choice made between A and B doesn't silently decide against a C nobody saw.

4. **The API: a `Clashes` handle, beside `Items` and `Events`.**

   ```rust
   trait Database { fn clashes(&self) -> impl Clashes; /* … */ }

   trait Clashes {
       /// The unsettled clashes the query matches, by item, then field.
       fn list(&self, query: &ClashQuery) -> Result<Page<Clash>>;
       /// Writes `value` as the field's, or unsets it with `None`, and so settles the clash.
       fn settle(&self, clash: &ClashId, value: Option<Scalar>) -> Result<()>;
   }

   impl ClashQuery { new(), kind(kind), item(id), limit(n), after(position) }

   pub struct Clash {
       pub id: ClashId,             // the item, the field and the sides' revisions, as text: the same on every replica
       pub item: ItemId,
       pub field: String,
       pub kept: Option<Scalar>,    // what the field reads as now; None is unset
       pub sides: Vec<ClashSide>,   // two or more, in one order on every replica
   }

   pub struct ClashSide {
       pub value: Option<Scalar>,
       pub revision: ItemRevisionId,
       pub author: Option<Author>,  // as its writer claimed
       pub time: Option<i64>,
   }
   ```

   `value` can be a side's or a new one. `Clash` replaces `ConcurrentWrite`, whose "ours" and "theirs" mean nothing on a
   replica that wrote neither. `SyncReport::concurrent_writes` becomes `SyncReport::clashes`.

   The command (ADR-006):

   ```
   sidedb clash list [--kind K] [--item ID] [--limit N] [--after POSITION]
   sidedb clash settle <CLASH> (--value VALUE | --unset)
   ```

5. **The feed gives an item's clashes as they are now:** `Update::Clashes { item, clashes }`, in place of
   `Update::Clash`. It comes when the item's unsettled clashes changed, on every replica, and holds all of them: none
   when the last one was settled. An application replaces what it shows for that item. A feed read from the start gives
   the items, then the clashes of each item that has some.

6. **The index keeps the clashes found,** in a table by item and field, so that a list opens no document.
   - A pulled or merged document is searched when it's written. A local write knows every write its document holds, so
     it can only settle a clash: its item is searched again only when the index has clashes of it. (Proposed as
     removing the rows of the fields it wrote; as built, one search decides what a clash is, in every case.)
   - The table is worked out from the documents, like the rest of the index. `change_conflicts` goes. The index's
     format goes from 10 to 11: each index is rebuilt once, and so finds the clashes made before the upgrade.

7. **A rule's choice is always written, also when the merge kept that value already.** Today it's then left unwritten,
   and by decision 1 the clash would stay. The write joins the document the sync is about to push.
   - A sync applies the rules to every unsettled clash in a document it pulls, so a clash made before a rule existed is
     settled the next time its item is pulled.
   - Two settlements that clash are still left to a person, never to a rule (ADR-006), so replicas with different rules
     don't go back and forth.

8. **A trim keeps an unsettled clash.** A trim past both sides loses the clash (checked), and one behind them keeps it
   (checked). So a trim stops at what every side knew, until the clash is settled. An item whose document is over
   8 MiB, half of what a sync accepts, is trimmed all the same: losing the clash is better than an item that no
   longer syncs.

### What it costs

Measured on this machine, a release build, the search alone, the median of up to 21 runs:

| Changes in the item | In a line, no clash | One clash at the end | A tenth of the writes made apart |
|---|---|---|---|
| 20 | 0.02 ms | 0.05 ms | 0.05 ms |
| 200 | 0.2 ms | 0.5 ms | 0.7 ms |
| 3,000 | 3.8 ms | 9.0 ms | 50 ms |

- **A first pull or an index rebuild of 10,000 items,** estimated here to gain 0.2 to 0.5 s, gains less. As built
  (SDB-76, on this machine, before and after on the same day):
  - a new clone's first pull of 10,000 new items: 0.84 s before, 0.98 s after;
  - an index rebuild of 10,000 items of about 20 changes each: 1.0 s, of which the search is 0.05 s; with a clash in
    every item 1.26 s, of which the search is 0.13 s;
  - a pull of 20 changed items: 39 ms before, 47 ms after; a write of one item: 135 µs before, 138 µs after.
- **A normal sync** pays for the items it pulled: under 0.1 ms for each such item. **A list** reads the index.
- **The cost grows with the square of the changes written apart:** 5,000 of them take 0.3 s, and 10,000 take 1.1 s. So
  the search stops at 2,000 in one item, and the item then lists no clashes. The count is the document's, so every
  replica stops at the same ones.

### Set aside

- **Writing each clash into the item's document,** by the replica that finds it. It would survive every trim, and a list
  would need no search. But it says again what the history says, and the two can disagree: a sidedb 0.4 writes the
  field and leaves the clash recorded, and one replica can settle a clash while another records it anew.
- **Keeping today's table, and never trimming it:** still one replica's own, so two people see different lists.
- **Only the call settles.** A clash would stay listed after both its values were replaced, and every application would
  have to settle in each place it writes a field.
- **A `settled` mark beside the field,** for a person who chooses the kept value: a new format, which 0.4 doesn't
  write. Unsetting and setting the field needs none.
- **`Update::Clash` and `Update::ClashSettled`,** one of each per clash: a third side makes it another clash, so an
  application would have to pair them up. The whole list needs no pairing.

## Consequences

- **The API breaks,** in 0.5.0: `ConcurrentWrite`, `Update::Clash` and `SyncReport::concurrent_writes` are replaced.
- **Documents don't change.** A 0.4 replica syncs with a 0.5 one, and its writes settle clashes. But:
  - a clash its rule settles by the value already kept stays listed on 0.5 replicas, until a 0.5 sync pulls the item;
  - its trim can lose an unsettled clash.
- **An application at an older schema version** also lists a clash on a field a later version converted, under the key
  that version writes, as it reads that key as a field it doesn't know.
- **After the upgrade, old clashes show up:** every one where the arbitrary value still stands. That's what they are, but
  a database without rules may list many at once.
- **A history shows a settlement** as a change of the field, also when the value stayed.
- **§5:** no new source of data. A clash or a settlement is a field write, which anyone who can push can make already,
  and a side's author is as its writer claimed. What's new is work done on a document from a remote, which decision
  6's search does and the limit above bounds. A `ClashId` can come from outside: it's parsed strictly, and settling
  checks it against the clashes there are.
- **Tests (SDB-76):**
  - each row of decision 1's table, between stores, and as a property: replicas that merged the same writes in any order
    list the same clashes;
  - three sides; a side that unset the field; a renamed and a converted field;
  - settling with the kept value, another side's, a new one, and unset; refused for a changed, a settled and an
    unknown clash, and for a value the field doesn't take;
  - rules: the kept value chosen, a rule added later, two settlements that clash;
  - a trim with an unsettled clash, one settled, and one over 8 MiB; a clash that outlives the change log;
  - a deleted item, and a restored one; paging; the feed from the start, followed, and by kind;
  - a document at and past 2,000 changes written apart, and the search in the fuzzer's import.
