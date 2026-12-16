+++
id = "01a27deb-aaf2-74fa-8bf6-2e1916c91847"
number = 15
title = "The migrate hook, on open and in a merge"
status = "approved"
tasks = ["SDB-29"]
author = "claude:dfa9ff76"
reviewers = []
created = 2026-12-16T08:15:26Z
updated = 2026-12-16T08:25:19Z
+++

# SDB-29: the migrate hook, on open and in a merge

Built as the design's §2.6 says (approved in CR-12), with an *As built (SDB-29)* entry.

## What changed
- **`Hook::migrate(&self, item, to) -> Option<Change>`**, `None` by default: the item then only gets its version keys.
- **Errors:** `Error::MigrationWrite { item, kind, step, write }` for a write a step may not make (text, a list entry, a counter change, another item, a new item); `Error::MigrationStep { item, kind, step, cause }` for a change the schema refuses.
- **`src/store/migrate.rs`** (new):
  - `migrate` runs the steps `from+1..=target` on the item's document. Each step's change is checked as a `put` would check it, then applied. The version keys are written (floor = min(kind floor, key)), and everything is one commit stamped `sidedb:v<target>`, with the last step's message or `migrate <kind> to <n>`.
  - A step's link gets `LinkId::of_migration(item, rel, target, step)` (two FNV-1a hashes, UUID v8), so two replicas add one link.
  - `migrate_all`, on open: pages through `item_index` by kind, version and ID (the `item_index_version` index; a plan test checks it's used), 256 items a transaction, each written with its index rows and derived again. It isn't run on a store a later Loro wrote.
  - `lowest_stamp`: the lowest version among the commits an import brought.
- **In a merge** (`merge_document`): after the import, an item at or below its kind's version is migrated from `min(item version, lowest imported stamp)`. The migration's commit is this replica's, so the same sync pushes it. A migration error fails the merge, and nothing is written.
- **Concurrent writes:** fields both sides set to the same value are no longer reported.

## Test report
`cargo make dev`: fmt, ast-grep, clippy (pedantic, deny), 265 unit tests in 1.0–1.3 s (budget 1.5 s), integration tests and doctests in 2.6 s, coverage **99.30%** of lines (unit only), `cargo deny` ok.

New unit tests (`src/store/migrate/tests.rs`, a fake hook counting its calls):

| Case | Checked |
|---|---|
| Nothing to migrate (kind at 0; item at its kind's version) | no step called, no commit |
| Open migrates an old item | the field moved, versions (2,2), one commit `(2, message)` by this replica's peer, `item_index.version` = 2; the next open calls nothing |
| Several steps | in order, step 3 reads step 2's result; one commit at 3 |
| No step changes the item | versions recorded, for floors none / 2; message `migrate task to N` |
| A hook without `migrate`, and no hook | versions recorded (the default) |
| A step the schema refuses | `MigrationStep` naming the item, the kind and the step, its message; the open fails; the item unchanged |
| Each write a step may not make (7: set_text, insert_text, delete_text, push, increment, another item, a new item) | `MigrationWrite` with its text; nothing written |
| What a step may write (set/unset, link, delete, restore) | migrates |
| 257 items, the last one failing | the first batch of 256 stays migrated; a fixed hook migrates the rest, calling only the failed item |
| A deleted item | migrated, still deleted |
| A store a later Loro wrote | not migrated |
| A merge bringing an old item | migrated as this replica's commit; the old app reads it at 2 and is refused writing it |
| A merge bringing an item at or above the version | left alone |
| A migration failing in a merge | the merge fails, nothing stored or indexed |
| An older writer's edit, concurrent with the migration and after it | migrated again from the edit's stamp; a merge of commits at the item's version calls nothing |
| Two replicas migrating one item | converge, one link with the derived ID, no concurrent write reported |
| Equal concurrent writes | not reported; different ones are |
| `lowest_stamp` | no commits, from the start, since a version, nothing new, an unstamped commit (0), another peer's commits |
| `LinkId::of_migration` (`item.rs`) | the same for the same inputs, different when any input differs |

One SDB-28 test changed: `an_update_leaves_the_items_version_as_it_was` merged an old item into a newer app and expected it to stay at version 1. The merge now migrates it, so the test checks the same rule where it still holds: an older writer the floor allows (version 2 on an item at 3, writable from 1) leaves the version as it was.

## Findings and points for the review
- **Steps called again for nothing:** a replica taking an item for the first time reads every commit's stamp, so it calls steps the item already went through. They return `None` and write nothing, since steps must be idempotent. Avoiding the calls would need the item's version history; I left it as it is.
- **A concurrent edit to a retired field is reported:** when an older writer sets `owner` while a migration unsets it, the merge reports `owner` (ours `None`, theirs `bob`, kept `None`) after moving the edit to `assignee`. That's accurate but may be noise to an app. Leaving it out would need the report to know which writes the step absorbed. Tested and documented as it is.
- **Uncovered lines** in `migrate.rs`: two guards in `lowest_stamp` for states Loro doesn't produce (a missing change inside the version vector, a change of length 0), and a failed SQLite write.
- The property, integration, compose and fuzz tests are SDB-30's.
