# ADR-003: Deleting and restoring a database are changes like any other

- **Status:** accepted, 2026-12-16 (Hakan, in CR-25). Changes one consequence of
  [ADR-002](ADR-002-sidedb-keeps-the-store.md): starting again is no longer a new clone, but `sidedb deletedb`
- **Design:** §3.6, §4.1, §4.3, §4.4, §5, §6, §8 decision 6

## Context

Once sidedb keeps the store (ADR-002), a person has no file to remove to start again, and shouldn't need one: to
them, sidedb is their database in their clone, and sync shares it. Starting again, or changing their mind, is
something they do to their database.

A database is shared. Its replicas sync when they choose, edit without being online, and push what they wrote since
their last sync. Removing data in one replica would come back at the next sync from another, and a removal that did
win would lose what others wrote and hadn't pushed yet.

## Decision

- **Two commands, by the database's name:** `sidedb deletedb <name>` and `sidedb restoredb <name>`. A database is
  named by the name its application opens it with (`Store::open_in_repository(repo, "tasks", schema)`), which the
  store records inside itself; its folder stays a hash. `sidedb listdbs` lists the clone's databases by name, and
  `--include-deleted` lists deleted ones too.
- **They are writes to the database, carried by sync like any other.** Neither names a remote or a ref: how sync
  shares them is sidedb's own business.
- **A database keeps a record of itself:** a document that syncs like an item, under the nil ID, that applications
  never see. It holds each deletion (its time), each restore of one, and the items each deletion set aside.
- **A deletion sets items aside; it never removes them.** It names every item the database holds where it is made.
  Each replica that learns of it (at its next sync, or its next open, or its next look for changes) first adds every
  item it holds to it, its unsynced changes included, then sets them all aside. Deletion wins over what was written
  concurrently. A set-aside document is kept whole, synced, and merges the changes it gets; it is never indexed and
  never trimmed.
- **What's written after a replica learned of the deletion stays.** A database deleted and then written to holds the
  new items, and can be deleted again.
- **A restore undoes the latest deletion in force:** the items it set aside come back in every replica, with every
  change anyone made to them, unless another deletion in force set them aside too. A deletion restored stays in the
  record, so the history shows both.
- **No purge.** Data that went into a sidedb database can't be erased with sidedb's commands: it stays in the
  replicas, in the remote, and in the git history of the ref sync shares. Erasing it means rewriting the git history
  of every replica and remote, which is beyond sidedb.
- **`listdbs` now lists the clone's databases.** `export` and `log` name a database the same way, by name, and read
  the clone: `--remote` and `--offline` are gone from the command (design §4.4).

## Consequences

- Nothing anyone wrote is lost by a deletion, so a deletion can always be undone, from any replica.
- A deleted database takes as much room as before, in every replica and in the remote. That is the price of
  undoing, and of the next point.
- A remote, or a person who can push to it, can delete a database for every replica (§5). They can also undo it, and
  so can anyone else: the documents are all still there.
- The record is a document every replica writes when it learns of a deletion, so a deletion makes a round of small
  pushes.
- An application sees a deletion as every item changed to deleted (`Store::changes`), and a restore as every item
  back: it redraws as it does for any change.
- The command line works on a store without its application's schema. A deletion takes the items out of the index
  itself; a restore leaves the bringing back to the application's store, which does it when it next opens, syncs or
  looks for changes. Until then `listdbs` counts the items as there.
- The store's file is format 5 (a table of set-aside documents); earlier formats are migrated.
