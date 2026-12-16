+++
id = "01a27e1d-472e-7409-afbb-0384f4f40278"
number = 19
title = "Re-migrate an item an older app wrote in the same file"
status = "approved"
tasks = ["SDB-37"]
author = "claude:dfa9ff76"
reviewers = []
created = 2026-12-16T09:09:37Z
updated = 2026-12-16T09:12:17Z
+++

# SDB-37: re-migrate an item an older app wrote in the same file

This closes the gap SDB-30 found (CR-17 c1). An older application writing an item in the *same file* as a newer one (allowed by `writable_from`) was never migrated again: no merge saw the write.

## What changed
- **The mark:** `put_in` records an item written by an application whose kind's version is below the item's, in a new table `remigrate (item, from_version)`. It keeps the lowest version. That's **store format 3**; files of formats 1 and 2 are upgraded on open.
  - *Why a table, not an index column as proposed:* the index is rebuilt from the documents at will, which would drop the marks, and no document says which of its writes are still to migrate.
- **The pass:** `migrate_all` (on open), after the items below the version, pages through each kind's marks below its version, 256 a transaction, runs the steps from the marked version, and clears the mark. An item above the application's version keeps its mark for the newer application. The batch body is now `migrate_batch`, shared by both passes.
- **SDB-35** now runs the same pass in `Store::changes`, and its tables take store format 4 (its description is updated).
- **Docs:** design §2.6 *As built (SDB-37)* replaces the gap's paragraph, and §3.5 names format 4. `Store::open`'s doc and `db.rs`'s table list are updated.

## Test report

| Scenario | Where | Result |
|---|---|---|
| v1 writes a v2 item in the same file: marked from 1. A read-only open keeps the mark. v2's next open migrates it (the step called once, `assignee` follows, one commit "migrate task to 2") and clears the mark; the open after calls nothing | unit | pass |
| A write by an app at the item's version: no mark | unit | pass |
| v2 then v1 then v2 write a v3 item: the mark stays at 1, and v3's open runs steps 2 and 3 | unit | pass |
| v1 writes a v3 item, v2 opens: no step, the mark kept; v3 opens: migrated, cleared | unit | pass |
| A step failing on a marked item: `MigrationStep`, the mark kept; a fixed hook then migrates | unit | pass |
| 257 marked items (past one batch): all migrated, all cleared | unit | pass, 0.11 s |
| Format 1 and 2 files upgraded to 3, with an empty `remigrate` | unit (table) | pass |
| Two processes, v1 and v2, on one file: v1's write is refused without `writable_from(1)`; with it, written, and v2's next open sets `assignee` from it | `tests/migration.rs` | pass (it pinned the gap before) |
| Property: the two-version property gains `SharedFile`, where the old app writes through replica 1's file (SQLite's shared memory) and replica 1 reopens. `assignee` follows at once, before any merge, and all replicas converge with `assignee == owner` | `merge_props` | **4,096 cases pass**. **Without the mark it fails**, shrinking to the single action `[SharedFile(1)]`; that case is kept in the regression file |
| Everything | `cargo make dev` | green: 294 unit tests, coverage 99.27% (the new uncovered lines are SQLite error branches), clippy, deny, integration 2.6 s |

## Findings
1. **Unit time grew:** the suite takes about 1.28 s (the warning is at 1.5 s, the aim about 1 s), up from 1.14 s. Most of it is the property's new action, which opens two file stores each time (0.74 to 0.84 s for the four properties). I cut the batch test from 0.23 to 0.11 s by creating its items at version 2. If you'd rather keep the suite nearer 1 s, I can lower the shared action's weight or move it to the 4,096-case run only.
2. **Merges don't read the marks:** a merge of the same item still migrates by the stamps of the commits it brings, and leaves the mark for the next open (re-running an idempotent step). That's simpler, and costs one extra pass per marked item.
