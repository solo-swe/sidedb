# ADR-007: sidedb works with revisions; undoing one change is the application's

- **Status:** proposed, 2026-12-18 (SDB-48, from SDB-IN-3: atm's ATM-1108 spike; shaped by Hakan in CR-43).
  Changes the vocabulary of [ADR-006](ADR-006-one-shape-for-the-api-and-the-command.md)'s API and the design's
  §4.5
- **Design:** §4.5, §6

## Context

atm asked for an editor-style Undo on a task (SDB-IN-3): take back one change, and keep every change made after it,
another replica's included. sidedb can go back to a **revision**: `Database::revert` sets every item back to a sync
or a tag, and `Items::revert` sets one item back to one of its own revisions. Either way, every later change is
undone too.

Two designs were drafted in CR-43 and set aside:
- **Undo one commit, field by field, over the later changes.** An application's undo isn't sidedb's commit. Its unit
  is the application's: one field, a burst of typing, or one action that writes two or more items. So is its stack:
  undo again, redo, per person and session. Binding the data layer to one notion of an action doesn't serve the
  others.
- **Revert one commit as a new commit, as `git revert` does.** "Commit" is a git word, and a Loro one. sidedb's
  repository needn't be git (`InMemoryRepository`), and an application should never meet storage (ADR-006).

A third, a diff algebra (`db.apply(r.diff(r.parent).revert())`), was weighed in the same review:
- **A revision's parent is a set.** With concurrent replicas, a revision sits on one or more others.
- **`apply` would hold all of the meaning.** A diff holds positions as they were at its two revisions. Applied to
  today's item after other edits, a text or list change lands in the wrong place, unless `apply` moves it over every
  later change. That move is the hard part, and no public Loro API makes it (the one inside `loro-internal`, behind
  `UndoManager`, isn't sidedb's to use).
- **A public diff format** would have to stay readable once sidedb reaches 1.0.
- **It still isn't what applications want.** atm's undo is about its own actions.

Meanwhile "commit" was already in the public API: `Items::history` listed `Commit`s, `Revision::Item` held a
`CommitId`, `Database::log` returned `DataCommit`s, and a clash named `our_commit` and `their_commit`.

Loro's folding was turned off for the same reason as the undo: sidedb set the merge interval to `-1` on every document
it loads, so that each write would stay a commit of its own to go back past. But every write's message starts with
its stamp, its time to the millisecond and its author (SDB-39), and Loro folds only consecutive changes with one
message. So only writes by one author with one message in one millisecond could fold, and the import that loads the
document for each write already folded those.

## Decision

1. **sidedb offers revisions, and going back to one:** `Database::at` reads the database at a revision,
   `Database::log` lists the database's, `Items::history` lists an item's, and `Database::revert` and `Items::revert`
   set items back, as forward changes. It doesn't take back one change and keep the later ones. An application's undo
   and redo are the application's, in its own units. It builds them from `Items::history`, the item as it is, and its
   own writes, or from its own record of what each action changed.

2. **The public API speaks of revisions, never commits:**

   | Before | Now |
   |---|---|
   | `Commit` (an entry of `Items::history`) | `ItemRevision` |
   | `CommitId` (`<peer>:<counter>`) | `ItemRevisionId` |
   | `History::commits` | `History::revisions` |
   | `MalformedCommitId` | `MalformedItemRevisionId` |
   | `Error::UnknownCommit { item, commit }` | `Error::UnknownRevision { item, revision }` |
   | `DataCommit` (an entry of `Database::log`) | `DatabaseRevision` |
   | `ConcurrentWrite::our_commit`, `their_commit` | `our_revision`, `their_revision` |
   | `SyncStatus::last_commit` | `SyncStatus::last_revision` |

   `Revision::Database` and `Revision::Item` keep their names. The command's output and help follow: `item history`
   prints "N revisions", and the errors say "revision", or "sync" for a database's. The git transport's own code keeps
   git's words, since it handles git commits. The store's file keeps its column names (`our_commit`, `last_commit`),
   so its format doesn't change.

3. **Loro folds a peer's changes again, as it does by default.** sidedb no longer sets the merge interval. Writes
   with one message by one author in one millisecond are one revision, on the replica that wrote them as on every
   other. That was already so, through the import, so nothing a person sees changes.

4. **The task manager example's `undo`** stays the example's own: it reverts the task to its revision before the
   last, a choice of unit the example makes, not sidedb.

## Consequences

- SDB-49 (undo, and reading an item at a revision) is dropped. atm's inbox item gets this answer: sidedb won't undo
  one change; atm builds its undo in its own units.
- A breaking change to the API before 1.0, made in place, with no aliases. The CHANGELOG names each rename. JSON
  output changes with it: `history --json` has `revisions`, a clash `our_revision` and `their_revision`, a status
  `last_revision`.
- The stored data doesn't change: not the documents, the store's file, or the git ref.
- **Reading an item at one of its revisions**, for an application's history view, can be added later as
  `Items::at(id, &Revision)`, matching `Database::at`, if an application asks for it. It needs nothing new.
- No new place data comes from, and no check loosens (§5 unchanged).
