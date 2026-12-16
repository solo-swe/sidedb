+++
id = "01a27e07-a11a-70bc-8f9e-f4fae29f0848"
number = 17
title = "Migrations tested: property, integration, compose and fuzz"
status = "approved"
tasks = ["SDB-30"]
author = "claude:dfa9ff76"
reviewers = []
created = 2026-12-16T08:45:58Z
updated = 2026-12-16T09:01:02Z
+++

# SDB-30: migrations tested beyond the unit tests

The scenarios from §2.6 (CR-12), and CR-11 c5's "test it properly".

## Test report

| Scenario | Where | Result |
|---|---|---|
| An old replica (v1) and two new ones (v2, a step copying `owner` to `assignee`, writable from 1 or not) edit and merge in any interleaving, then exchange until all hold the same changes | `merge_props.rs`, `replicas_at_two_versions_converge_and_lose_no_edit` | **4,096 cases pass** (`cargo make proptest`, 30 s, with the two existing merge properties). Checked: they converge within 5 rounds; the old replica's last owner is `owner` and `assignee` everywhere; replica 1's last `priority` survives; versions are (2,1) or (2,2); the old app's write is refused exactly when v2 isn't writable from 1 |
| The same with a step that **unsets** `owner` | experiment, reverted | **Fails** (finding 1); its minimal case is kept in `proptest-regressions/store/merge_props.txt` |
| 300 items a v1 app wrote, opened by v2 | `tests/migration.rs` | pass: 300 step calls, every item at 2 and found through the new `assignee` index, a second open calls nothing |
| A v1 process writing a migrated item while a v2 process holds the file open | `tests/migration.rs` (the test runs its own binary as the v1 process) | pass: refused without `writable_from(1)` with the exact upgrade message, written with it. Finding 2 is pinned here |
| Three replicas over git: `a` stays at 1, `b` and `c` expand to 2 and then contract to 3 (owner unset) | `tests/compose.rs`, `replicas_at_three_versions_converge_and_the_old_ones_edits_survive` | **pass** (`cargo make compose-test`: 7 of 7, 28 s, 4 CPUs). `a`'s concurrent edit (`bob`) and its edit after the migration (`cy`) both reach `assignee` on all three; after the contract `a` reads but is refused writing ("upgrade it to change the item"); `owner` is gone everywhere |
| Fuzzing, with the fuzz schema's task at v2 (writable from 1) and a step (`status` follows a string `title`) that runs on hostile content | `cargo make fuzz` | **no crash, no failed sync**: `import_document` 11,160 runs in 300 s (cov 15,604), `pull` 17,480 runs in 300 s (cov 16,451) |
| Everything else | `cargo make dev` | green: 266 unit tests in 1.1 s, integration in 2.4 s (budget 10 s), coverage 99.30%, deny ok; the compose replica program is formatted and lint-clean |

## Findings
1. **A step that unsets the old field loses concurrent edits.** An old replica's edit to `owner`, made before it saw the migration, is concurrent with the migration's unset, and Loro keeps one by Lamport time. When the unset wins, the edit is gone before any step can move it. This happens even without `writable_from`. The rule *A step copies; only a contract step unsets* is now in §2.6, the README and `Hook::migrate`'s docs. The README's expand example already copied.
2. **A gap, for you to decide:** an older app writing an item in the *same file* as a newer one (allowed by `writable_from`) is never migrated again. There's no merge, and a later merge only reads the commits it brings. The new field stays out of step until someone writes the item again (a replica elsewhere that merges the commit fresh does fix it). A proposed fix: the older writer marks the item's index row (`written_below`), and the newer app's open and its `changes`/`watch` migrate marked items again from that version. It needs an index column (index format 4) and a few lines in `put` and `migrate_all`. I can add it as a task, or into SDB-35, if you want it.
3. The unit test `an_older_writers_edit_is_migrated_again_when_it_arrives` (SDB-29) still uses an unsetting step with `writable_from(1)`, made deterministic by giving the old edit a later Lamport time. It tests the re-migration path, not the advised pattern.

## Note on commits
SDB-30's doc changes went in with SDB-34's commits, since they were uncommitted in the same files: §2.6's *A step copies…* bullet (31e66d2), and §2.6's *As built (SDB-30)* plus the README rule (cb96686). This commit, 12bff72, has the code, the tests, `Hook::migrate`'s docs, the compose README and the regression file.
