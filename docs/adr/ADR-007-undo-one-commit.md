# ADR-007: Undo one commit, keeping the commits after it

- **Status:** proposed, 2026-12-18 (SDB-48, from SDB-IN-3: atm's ATM-1108 spike); to build in SDB-49. Extends the
  design's §4.5 (reverts) and [ADR-006](ADR-006-one-shape-for-the-api-and-the-command.md)'s `Items`
- **Design:** §4.5, §6

## Context

atm wants an Undo for an item, as a document editor has: take back one change while keeping every change made after it,
another replica's concurrent one included. "I set the wrong status an hour ago; since then someone renamed the task and
added a note. Undo the status, and only the status."

What sidedb has today goes back to a state, not past a change:
- **`Items::revert(&[id], &Revision::Item(commit))`** makes the item what it was right after `commit`. Every later
  commit is undone with it, a concurrent one included (§4.5, "One item, to one of its commits"). The task manager
  example's `undo` is this, to the commit before the last.
- **`Items::history`** lists an item's commits with the names of the fields each changed (`Commit::changed`), not
  their values.
- **`Database::at`** reads every item at a database revision (a sync or a tag), not one item at one of its commits.

What Loro offers, at the pinned 1.21.1:
- **`UndoManager`** undoes this peer's own operations, recorded since the manager was created in this process, and
  leaves alone what a collaborator's change now decides. sidedb opens a document per write and draws a new peer each
  time a store opens (§3.4), so the manager's stack is always empty: it can't undo another replica's commit, or one
  written before the process started.
- **`LoroDoc::diff(a, b)` and `apply_diff`** give the change from one version to another, with positions as they were
  at those versions. Applied today, after later edits moved the text around, the positions are wrong, and the public
  API has no way to transform a diff over later changes.
- **`LoroDoc::revert_to(frontiers)`** writes the change back to a version: what `Items::revert` does, every later
  commit undone.
- **The inverse transformed over later changes** exists inside Loro, behind `UndoManager` (`undo_internal`), in
  `loro-internal`, a crate sidedb doesn't depend on and whose docs say not to use it directly. Its behavior and
  signature can change in any Loro release, and `loro` is pinned at an exact version for the stored format (§4.3), not
  so that sidedb can lean on internals.

A sidedb item is a small, fixed model, which makes a precise inverse feasible without Loro's general one: scalar fields
(a map, last writer wins), text, lists, counters, links (a map of link IDs), the tombstone, and the stamps and schema
version sidedb writes itself (§2.2).

## Decision

1. **sidedb undoes a commit itself, field by field, from the item before and after it.** For commit `C` of item `I`:
   - `B` is `I` at `C`'s dependencies (`LoroDoc::fork_at` of the frontier `C` was written on), and `A` is `I` right
     after `C` (`fork_at` of `C`), both read at the store's schema version, as a revert reads its past (§4.5), so a
     field a lens renamed since compares under its name now.
   - **The commits after `C`** are every commit of the document not in `C`'s causal past and not `C` itself: those
     written on top of it and those written concurrently with it. Their fields are known the way `Commit::changed`
     knows them today, from each commit's own operations.
   - **The current item** is the one undone, and the undo is written on it as one commit.

2. **Per value type**, what `C` changed is taken back when it is still in effect, and kept otherwise:

   | What `C` changed | The undo |
   |---|---|
   | A scalar, from `B`'s value to `A`'s | Set back to `B`'s value (unset when `B` lacked it), unless a commit after `C` wrote the field: then the later value is kept and the field reported (`UndoReport::kept_later`) |
   | A counter, by `A − B` | Incremented by `B − A`, always: increments add up in any order, so a later one still counts |
   | A text | By element, not by position. The characters `C` inserted that are still there are deleted. The text `C` deleted is inserted back where its neighbors are now, found by Loro cursors taken at `B` and resolved in today's document. Edits around the change, before or after it, stay |
   | A list | As a text, entry by entry. An entry `C` removed comes back as an equal value in a new entry, as a revert brings one back (a Loro entry can't be revived) |
   | A link, added or removed | Removed or added back under its own link ID, unless a commit after `C` added or removed that link: then kept and reported |
   | The tombstone | As a scalar: a delete undone restores the item, a restore undone deletes it, unless a later commit set the tombstone again: kept and reported |
   | The item's creation (`C` created it) | The tombstone, as a revert gives an item created since |
   | Stamps and the schema version | Never undone: the undo is a new write, with its own stamps, at the store's version |
   | A field the schema doesn't know (a newer application's) | Left as it is and reported (`unknown_kept`), as a revert does |

   A scalar's rule is "a later write wins": an undo never overwrites what someone wrote after the change, even when
   the value happens to equal what `C` wrote. That keeps concurrent replicas safe without comparing values, and matches
   what Loro's own `UndoManager` does for a key another peer now decides.

3. **The undo is one new commit** by the database's author (`Database::with_author`, the clone's git user), with the
   message `undo <peer>:<counter>`. It is written, derived and synced like any write, so every replica that merges it
   ends the same. It is in the item's history like any commit, so it can be undone in turn: undoing the undo is a redo.
   When nothing of `C` is left to undo (every field it changed was written again later), nothing is written and the
   report says so.

4. **The API**, as ADR-006 shapes it: a method on the `Items` handle, mirrored by a subcommand.
   ```rust
   let commit: CommitId = "1234:56".parse()?;        // one of the item's commits, from `Items::history`
   let report = db.items().undo(id, commit)?;         // `sidedb item undo <ID> <peer>:<counter>`
   let item = db.items().show_at(id, commit)?;        // `sidedb item show <ID> --at <peer>:<counter>`
   ```
   - **`Items::undo(id, CommitId) -> Result<UndoReport>`.** `UndoReport`: `commit`, the undo's own commit (`None`
     when nothing was written); `undone`, the fields taken back (by name, `links` and `deleted` as in
     `Commit::changed`); `kept_later`, the fields a later commit wrote, left; `unknown_kept`.
   - **`Items::show_at(id, CommitId) -> Result<Item>`:** the item right after one of its commits, read at the store's
     version. `sidedb item show <ID> --at` takes an item's commit as well as a database revision: a revision with a
     `:` is an item's commit (`Revision::Item`), for one item.
   - **Errors:** `Error::ItemNotFound`; `Error::UnknownCommit` for a commit the document doesn't hold (never there,
     or dropped by a trim, §4.2); `Error::ReadOnly` and the read-only causes as any write.

5. **`Items::history` keeps the field names only.** The values before and after a commit are `show_at` of the commit
   and of the one before it, read when asked; storing them in every history listing would make `history` load two
   forks per commit.

6. **The task manager example's `undo`** undoes the last commit only, keeping any other replica's concurrent change;
   `revert` stays for going back to a commit.

## Consequences

- An application gets the Undo a document editor has, for any commit of any replica, written or merged, in this
  process or long ago, as long as no trim dropped it.
- **Two replicas undoing the same commit apart** each write an undo. Scalars, links and the tombstone end the same
  either way (both set the same value). A counter goes back twice, and a text or list it deleted comes back twice, as
  when two people type the same fix. sidedb doesn't prevent it: an undo is a person's action, and the history shows
  both. (Alternatives, for the maintainer: record the undone commit in the document so the second replica's merge
  notices; that still can't stop the second undo, written before the merge.)
- **Text put back is placed by its old neighbors.** When the neighbors on both sides were deleted since, it goes where
  the nearest one that remains is, which may read oddly; it is still the text `C` deleted.
- **No new place data comes from:** an undo reads only the item's own document, already checked when it came in
  (§5), and writes forward changes only, as a revert does.
- sidedb keeps an inverse it owns, tested against its own model, rather than an internal Loro API. When Loro makes a
  transformable inverse public, the text and list cases can move to it without changing the API.
- **Tests (SDB-49):** each row of the table with and without a later commit to the same field, the later commit written
  on top and written concurrently; an undo undone (a redo); a commit that created the item; a commit a trim dropped;
  text inserted and deleted with edits before, after and inside the change since; two replicas undoing the same commit
  apart, converging; a property test that undo after any interleaving of edits converges on every replica.
