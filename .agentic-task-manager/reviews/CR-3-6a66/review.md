+++
id = "01a27c60-cca7-7392-95da-715b10a16a66"
number = 3
title = "SDB-13: merge property tests with proptest"
status = "approved"
tasks = ["SDB-13"]
author = "claude:dfa9ff76"
reviewers = []
created = 2026-12-16T01:04:08Z
updated = 2026-12-16T04:07:25Z
+++

Property tests for the merge with proptest: any order of the same changes converges.

## What changed
- **`proptest` 1.12** as a dev-dependency (you approved it), with default features off (`std` only): no process forking or timeouts, so fewer crates. `cargo deny check` passes.
- **`src/store/merge_props.rs`**, a unit test module on in-memory stores that pass whole documents by hand (no transport). Three replicas share an item, then each makes 0 to 7 generated edits:
  - set or unset a scalar;
  - insert or delete text, at a generated position within the current text;
  - push to a list;
  - increment a counter (negative too);
  - add a link to one of two targets, or remove one of the replica's links;
  - delete or restore the item.
- **Properties:**
  - `replicas_converge_whatever_order_they_merge_in`: each replica merges the others' documents in its own generated order, and all three end with the same item.
  - Merging every document again changes nothing.
  - The index agrees with the document after every edit and every merge: status queries, the counter's value, the tombstone (listed or not), and incoming links on each target.
  - `merging_in_steps_ends_where_merging_at_once_does`: a document relayed through another replica (1 → 0 → 2) ends where direct merges do.
- **`[profile.dev.package."*"] opt-level = 3`**: dependencies are optimized in debug builds (before, only SQLite was). Loro unoptimized made the property tests 4× slower. sidedb's own code stays unoptimized, so it still debugs as usual. This also made the integration suite faster: about 1 s in all, from 4.5 s.
- **`cargo make proptest`** runs 4,096 cases per property, in release. AGENTS.md lists it.

## Decision for you: the case count
The task said proptest's default case count (256). At 256, the property tests alone take about 3.4 s, so the unit suite would miss your 1 s budget (CR-1, c7). The unit suite therefore runs 64 cases (0.78 s for the whole suite), `PROPTEST_CASES` overrides it, and `cargo make proptest` runs 4,096. If you'd rather keep 256 in the unit suite and accept about 3.5 s, say so.

## Test report
- `cargo make dev` passes: fmt, ast-grep, clippy (pedantic), all tests, deny.
- **Unit:** 139 tests in 0.78 s (the 2 property tests at 64 cases each).
- **Property runs:**
  - 256 cases each: pass (debug build, 3.35 s);
  - 4,096 cases each: pass (`cargo make proptest`, release, 29.8 s);
  - no failure found, so no regression file.
- **Integration:** about 1 s in all now (crash 0.13 s, git_costs 0.38 s, git_trim 0.30 s, git_transport 0.13 s, sync_folder 0.02 s, CLI 0.03 s).

## Risks and limits
- Edits are generated on one item. Several items, and links between items each replica creates, aren't generated.
- Concurrent-write reports (`ConcurrentWrite`) aren't checked by the properties, only the resulting item. The example tests in `store/sync/tests.rs` cover them.
- Whole documents are exchanged, as the sync does. Exchanging updates since a version, and trimmed (shallow) documents, aren't generated. The trim has its own example tests.
