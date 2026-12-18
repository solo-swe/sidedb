# ADR-007: Revert one commit as a new commit, as git does; undo is the application's

- **Status:** proposed, 2026-12-18 (SDB-48, from SDB-IN-3: atm's ATM-1108 spike; scoped by Hakan in CR-43: "all we can
  do is reverting a commit as a new commit, like git"); to build in SDB-49. Extends the design's §4.5 (setting the
  database back) and [ADR-006](ADR-006-one-shape-for-the-api-and-the-command.md)'s `Items`
- **Design:** §4.5, §6

## Context

atm asked for an editor-style Undo on a task (SDB-IN-3): take back one change, keep every change made after it,
another replica's included. What sidedb has goes back to a **state**: `Items::revert(&[id], &Revision::Item(commit))`
makes the item what it was right after a commit, undoing every later commit with it, a concurrent one included.

An application's undo and redo don't map onto sidedb's commits:
- **The unit is the application's.** An undo step may be one field, a burst of typing, or one action that writes two
  or more items. It depends on the domain and the application.
- **The stack is the application's.** "Undo again" goes one step further back, "redo" re-applies, per person and
  session.
- **A commit is Loro's.** It is what one peer wrote between two commits, and Loro folds a peer's consecutive commits
  that share a message into one (§4.5, "Commits fold less").

Forcing sidedb's commits to be an application's undo steps would bind the data layer to every application's notion of
an action, and still not cover the step that writes several items. What a data layer can offer, and git does, is
**reverting a commit**: writing, as a new commit, what takes that commit's changes back, keeping the commits after it.

What Loro offers, at the pinned 1.21.1:
- **`UndoManager`** undoes this peer's own operations, recorded since the manager was created in this process. sidedb
  opens a document per write and draws a new peer each time a store opens (§3.4), so it can't revert another
  replica's commit, or one written before the process started.
- **`diff` and `apply_diff`** carry positions as they were at the diffed versions: wrong once later edits moved a
  text, and the public API can't transform a diff over later changes.
- **`revert_to(frontiers)`** goes back to a version, as `Items::revert` does.
- **An inverse transformed over later changes** exists only inside `loro-internal` (`undo_internal`), which sidedb
  doesn't depend on, whose docs say not to use it directly, and which can change in any Loro release.

A sidedb item is a small, fixed model (scalar fields, text, lists, counters, links, the tombstone, and the stamps and
schema version sidedb writes itself: §2.2), so the inverse can be sidedb's own.

## Decision

1. **sidedb reverts one commit of an item, as a new commit, keeping the commits after it.** As `git revert` does: it
   is no undo step and keeps no stack. An application that wants undo and redo builds them on top, in its own units,
   from `Items::history`, its own records, and this revert or its own writes.

2. **How a commit is reverted.** For commit `C` of item `I`, `B` is `I` at `C`'s dependencies
   (`LoroDoc::get_change(..).deps`, forked) and `A` is `I` right after `C`; both are read at the store's schema
   version, as a revert reads its past (§4.5), so a field a lens renamed since compares under its name now. **The
   commits after `C`** are those not in `C`'s causal past: written on top of it, or concurrently with it. What `C`
   changed is taken back, field by field, where no commit after `C` changed it again; where one did, it is left and
   reported, as `git revert` stops at a conflicting hunk:

   | What `C` changed | The revert |
   |---|---|
   | A scalar, a link (by its ID), the tombstone | Set back to `B`'s (a scalar unset when `B` lacked it, a link removed or added back, a delete or restore taken back), unless a commit after `C` changed it: then left, and reported (`RevertCommitReport::kept_later`) |
   | A counter, by `A − B` | Incremented by `B − A`, always: increments add up in any order |
   | A text or a list | By element, not by position: what `C` inserted and is still there is deleted, and what `C` deleted is inserted back where its neighbors are now (Loro cursors taken at `B`, resolved in the current document). A list entry comes back as an equal value in a new entry, as a revert brings one back |
   | The item's creation (`C` created it) | The tombstone, as a revert gives an item created since |
   | Stamps and the schema version | Never reverted: the revert is a new write, with its own stamps, at the store's version |
   | A field the schema doesn't know | Left, and reported (`unknown_kept`) |

   It is one commit, by the database's author, with the message `revert <peer>:<counter>`, written, derived and synced
   like any write; it can itself be reverted. When nothing of `C` is left to take back, nothing is written.

3. **The API**, as ADR-006 shapes it:
   ```rust
   let commit: CommitId = "1234:56".parse()?;            // one of the item's commits, from `Items::history`
   let report = db.items().revert_commit(id, commit)?;    // `sidedb item revert-commit <ID> 1234:56`
   ```
   `RevertCommitReport`: `commit`, its own commit (`None` when nothing was written); `reverted`, the fields taken back
   (by name, `links` and `deleted` as in `Commit::changed`); `kept_later`; `unknown_kept`. Errors: `Error::ItemNotFound`;
   `Error::UnknownCommit` for a commit the document doesn't hold (never there, or dropped by a trim, §4.2); the
   read-only errors as any write. `Items::revert` (to a state) stays as it is. Reading an item at a commit, and values
   in `history`, are not added: an application that needs them asks for them in a task of its own.

4. **Loro folds a peer's commits again** (its default: consecutive commits with one message within 1,000 s, locally
   too). sidedb turned that off so that each write was a commit an item could be set back past, the closest a commit
   came to an application's action. With the commit no longer an action, that reason is gone. Folding keeps documents
   and histories smaller. And today the writer's history can differ from another replica's: the import there still
   folds a peer's commits of one message written in one second. With folding on, the writer's own commits are already
   folded when they are sent, so every replica's history reads the same.

5. **The task manager example** keeps its `undo` as the application's own: it reverts the item's last commit, and
   shows it is the example's choice of unit, not sidedb's.

## Consequences

- sidedb stays in the data layer: one primitive, `revert_commit`, with git's meaning. atm and other applications build
  undo and redo in their own units. One that spans two items reverts each item's commit, or writes its own inverse.
- **A commit can hold several writes:** with folding on, a long-running process's writes to one item with one message
  (none, usually) within 1,000 s are one commit, in `history` and for `revert_commit` and `Items::revert`. An
  application that wants a write to stay a commit of its own gives it its own message (`Change::message`). The
  `sidedb` command and atm's CLI open a store per command, so a new peer per command: their writes never fold.
- **Two replicas reverting the same commit apart** each write a revert: scalars, links and the tombstone end the same,
  but a counter goes back twice and a text or list it deleted comes back twice, as two people typing the same fix.
- **Text put back is placed by its old neighbors;** with both deleted since, by the nearest that remains.
- **No new place data comes from** (§5 unchanged): a revert reads only the item's own document, checked when it came
  in, and writes forward changes only.
- The inverse is sidedb's own, tested against its model, not an internal Loro API; if Loro makes a transformable
  inverse public, the text and list cases can move to it with no change to the API.
- **Tests (SDB-49):** each row of the table with and without a later commit to the same field, written on top and
  concurrently; a revert reverted; a commit that created the item; one a trim dropped; text inserted and deleted with
  edits before, after and inside it since; two replicas reverting one commit apart, converging; folding on (writes of
  one message folding into a commit, and writes with their own messages not); a property test that a revert after any
  interleaving of edits converges on every replica.
