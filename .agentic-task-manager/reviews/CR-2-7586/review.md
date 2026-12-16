+++
id = "01a27c59-d1df-7074-b3e1-9c97536a7586"
number = 2
title = "SDB-14: no timing assertions, deterministic checks instead"
status = "approved"
tasks = ["SDB-14"]
author = "claude:dfa9ff76"
reviewers = []
created = 2026-12-16T00:56:30Z
updated = 2026-12-16T02:32:26Z
+++

No test depends on how fast the machine is any more.

## What changed
- **Index speed, now on the query plan.** `tests/index_speed.rs` (median under 1 ms over 10,000 items) is gone. `src/store/index/plan_tests.rs` checks SQLite's `EXPLAIN QUERY PLAN` for every query shape the index runs: kinds, fields (equal, in a set, null, null or a value), limits, links both ways with and without a relation, search, events by time, kind, item and actor, and event counts. Each plan must read no table whole and must use the index named. A unit test, so it is in the unit suite.
  - To test the exact SQL that runs, `query`, `links_of`, `search`, `events` and `event_counts` now build their statement in a function of its own (`*_statement`) and then run it. No behavior change.
  - The plans don't depend on the data, because the store never runs `ANALYZE`.
  - `Query::all()` with no condition is the one shape that reads every item, by design, and a test says so.
- **Git sync cost, now in objects written.** `tests/git_costs.rs` no longer times a sync (it asserted under 2 s). It counts the git objects each push adds to the remote ref (`git rev-list --objects new --not old`): for k changed items of 300, at most 2k + 4, whatever the store's size. A sync with nothing new leaves the ref unchanged. 300 items instead of 1,000, since the bound doesn't need more.
- **Crash test, now killed by count, never by timer.** The writer prints a line after each committed write, and the test kills it after 1, 2 or 3 of them (by round) instead of after a random 50 to 300 ms sleep. The old final check (more items than rounds) could fail on a slow machine. It now always holds.
- **Folder lock staleness, now decided without a clock.** `lock_is_stale(age, waited)` is a function of the lock's age and the time waited, tested over a table: at and just past the 30 s limit for each, both, and an unknown or future file time. Putting the real clock behind a trait is SDB-15's work.
- **Timings, now measured by hand.** `cargo run --release --example measure_index` and `measure_sync` print the numbers for design §3.2. They check nothing.
- **Docs.** Design §3.2 says how the tests check the cost and where the numbers come from. The Rust guide's Tests section now says no test asserts on time or waits on a timer, and that measurements are examples.

## Decision for you
The guide said benchmarks use `criterion` in `benches/`. I used examples for the measurements because they print numbers for the design and have no targets, and criterion would be a new dependency. If you'd rather have criterion benches, say so and I'll propose the dependency.

## Test report
- `cargo make dev` passes: fmt, ast-grep, clippy (pedantic), deny, all tests.
- **Unit:** 137 tests in 0.26 s (5 new: 3 plan tests over 18 shapes, a case for values that are never indexed, the lock-staleness table).
- **Integration:** about 4.5 s in all, from about 37 s before: crash 0.94 s (was 25 to 30 s), git_costs 1.36 s (was 4 s), git_trim 0.73 s, git_transport 0.14 s, sync_folder 0.14 s, CLI 0.01 s.
- **Grep:** no `sleep`, `Instant` or `elapsed` remains in `tests/` or test code. The only one left is the lock's own wait loop in `src/sync/folder.rs` (library code; its clock goes behind a trait in SDB-15).
- **Examples:** both run in release. Index: query 0.36 ms, links to one item (9,000 links) 1.7 ms, search 2.8 ms. Sync: in line with design §3.2's table.

## Risks and limits
- `the_history_holds_each_write_with_its_message_and_time` compares commit times with readings of the wall clock taken before and after the writes, ±2 s. A slow machine can't fail it; a wall clock stepped back over 2 s mid-test could. Loro reads the system clock itself, so this can't be faked without Loro's help. I left it.
- The object-count bound counts objects in the ref, not bytes sent over the wire. Whether `list()` fetches only what changed isn't checked yet: it needs the git runner trait (SDB-15) to count commands.
- The crash test still depends on where the OS scheduler lets the kill land. That's the point of the test, and every outcome passes when the code is right.
