+++
id = "01a27e16-4925-70f7-bc34-a01e5ed6c5ab"
number = 18
title = "Going back in time: revert_to and revert_item"
status = "approved"
tasks = ["SDB-33"]
author = "claude:dfa9ff76"
reviewers = []
created = 2026-12-16T09:01:59Z
updated = 2026-12-16T09:08:21Z
+++

# SDB-33: going back in time

`Store::revert_to(&PastState, ids)` sets a database back to a past commit or tag of its git ref. `Store::revert_item(id, CommitId)` sets one item back to one of its own commits, without git. Both write a forward change, one commit per item (`revert to <commit>`), which syncs and merges like any edit. CR-12 c9 asked for them.

## What changed
- `src/store/revert.rs` (new): picks the targets, forks a past item at a commit, and diffs it against the current item, one rule per value type as §4.5 gives them. `RevertReport` is the result.
- `Change` gained `ListInsert` and `ListDelete`, internal, for a list diffed by a longest common subsequence.
- `migrate::run_steps` is split out of `migrate`, so a revert runs the steps on a past item.
- `CommitId` (`<peer>:<counter>`, `Display`/`FromStr`, `MalformedCommitId`), `Commit::id`, and `Error::UnknownCommit`.
- `db::load` stops Loro folding a write into the commit before it (see finding 1).
- The example: `tasks undo <task> [--to <commit>]`, `tasks revert --git <clone> --to <commit or tag>`, and commit IDs in `tasks history`.
- `design.md`: §4.5 *As built (SDB-33)*, the granularity line, and §5's past-states bullet (the import's checks and steps on a fork).

## Test report

| Scenario | Where | Result |
|---|---|---|
| Every value type set back to a commit: scalar set and unset, text, list, counter, links (one removed, one kept, one added), tombstone. The derive hook runs again and the commit message is `revert to <id>` | unit, `every_value_type_is_set_back_to_a_commit` | pass |
| Going back to the last commit (nothing written), the first, each commit in turn, then forward again | unit, 2 tests | pass |
| A revert undone by going back to the commit before it | unit | pass |
| Unknown commit (counter past the end, negative, another peer), unknown item: refused, nothing written | unit | pass |
| A commit a trim dropped: `UnknownCommit` | unit, `past_of` on a shallow document | pass |
| Going back past a concurrent commit another replica made: undone too | unit | pass |
| A database set back: one item changed, one created since (tombstoned), one already as it was, one the store lacked (imported), and a restored one deleted again. Then a second revert of the created-since item: unchanged | unit | pass |
| `ids` given: only those items; an ID in neither the store nor the past is ignored | unit | pass |
| A past item that failed its checks is left as it is, not deleted | unit | pass |
| A past document of another kind, or one claiming another item: `Refusal::WrongItem`, and nothing imported | unit | pass |
| An item a newer app wrote (above the floor), and one of a kind the schema lacks: left alone, reported | unit | pass |
| A field and a link relation the schema doesn't know: kept, reported in `unknown_kept` | unit | pass |
| A past item at version 1, the app at 2 (a step copies `owner` into `assignee`): compared in today's shape, so both read the past owner | unit, file store reopened | pass |
| A step failing on the past item: `MigrationStep`, nothing written | unit | pass |
| A store opened read-only: both refused | unit | pass |
| Lists: 10 cases (empty, one, insert, delete, swap, reverse, duplicates), each ending at the past list with the fewest operations. Past the table's size, the middle is replaced whole | unit, 2 tests | pass |
| `CommitId` text: 3 round trips, 14 malformed inputs; the ID is the commit's last operation | unit | pass |
| Writes with one message: apart when a second apart, folded within one second | unit | pass, and **fails without the `db::load` line** (all four writes folded) |
| Example: `undo` with nothing to undo, one step back, `--to` the first commit, an unknown commit; the revert report's lines; the commit line | example unit tests | pass |
| On real git: A sets the database back to a tag while B appends to a description; both sync and converge with B's edit kept, and the created item deleted. B then undoes A's revert, and both converge again | `tests/revert.rs` | pass, 0.16 s |
| Property: three replicas edit and share an item; replica 0 goes back to any of its commits (alone or as a past state) while the others edit; all exchange and converge, the index agrees, and with no concurrent edits the item reads as it was | `merge_props`, `a_revert_with_concurrent_edits_converges` | **4,096 cases pass** (`cargo make proptest`, 34 s for all four properties) |
| Everything | `cargo make dev` | green: 288 unit tests in 1.14 s, integration in 2.6 s, coverage 99.30% (the one new uncovered line is an invariant: `targets` never yields an item missing from both the store and the past), clippy, deny |

## Findings
1. **Loro folds commits.** It folds a peer's consecutive commits that share a message: locally within 1,000 s by default, and on import those within the same second, whatever the setting. So two `update`s ten minutes apart became one commit, and "undo the last edit" went back two. sidedb now turns off the local folding on every document it loads (the test above fails without it). The import's folding of same-second, same-message writes is Loro's own and stays: an application that wants each write apart gives each its own message. A `CommitId` inside a folded commit still works, since `fork_at` goes by operation.
2. **Steps run on a fork of the past item**, not on the reverted item as the plan said. After a contract step, the reverted item no longer has the old field to move, and the fork does. The diff then writes only the difference.
3. **A text, list or counter the past didn't have reads empty** after a revert (`""`, `[]`, 0), not absent: Loro can't remove a container. The tests compare with that in mind.
4. **The bug the tests caught:** an item created since the past state was first given `Restore`, not `Delete` (the tombstone's arguments were swapped). Fixed before the commit.
