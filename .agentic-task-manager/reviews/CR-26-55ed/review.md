+++
id = "01a27fdf-fe90-76f6-9a52-a17290aa55ed"
number = 26
title = "The long poll and Store::watch"
status = "approved"
tasks = ["SDB-36"]
author = "claude:dfa9ff76"
reviewers = []
created = 2026-12-16T17:21:55Z
updated = 2026-12-16T18:16:47Z
+++

## What changed

`Store::changes(since, timeout)` now really waits, and `Store::watch` is the loop most applications need, written once (design §3.5).

- **The long poll** (`src/store/changes.rs`). Each pass migrates, syncs when due, and reads the log. It returns early on any of these:
  - a change after `since`;
  - a refusal;
  - a lost cursor;
  - syncing starting or stopping to fail;
  - the stop flag.

  Otherwise it sleeps through the `Clock` in 100 ms steps until the next sync is due or the timeout ends. It wakes when `PRAGMA data_version` says another connection committed to the file. sidedb starts no thread: the caller's thread waits.
- **A wake costs a read, not a lock.** `sync_when_scheduled` reads the schedule without the lock first, and takes the immediate transaction only when a sync looks due.
- **`Store::watch` / `watching()`** (`src/store/watch.rs`). The builder takes `kinds`, `timeout` (30 s), `from(cursor)` and `until(&AtomicBool)`. The closure gets one `Update` at a time:
  - `Reset`, followed by every item as `Show { item, writable, from_elsewhere, conflicts }`;
  - `Hide(id)`;
  - `Status { sync, cursor }`, sent when either differs from the last one shown;
  - `Notice(NewerVersion | NotTaken)`, each with a sentence (`Display`).
- **`FakeClock::schedule(after, action)`**: tests make things happen at a given fake time (another store's write, a stop flag). `advance` runs each action at its own time, in order.
- **The web example** (`examples/tasks_web`):
  - It runs `Store::watch` on a thread with its own store. `--sync-folder` and `--sync-git` make that watch sync.
  - `GET /api/live` reports what the watch saw.
  - The page polls it every 2 s and reloads when the count moves. A status line at the sidebar's foot reads "Synced just now", "Changes waiting to sync" or "Can't sync: …".
- **Docs:** the crate docs gain a `watch` doctest; the README, design §3.5 and `examples/tasks/README.md` are updated.

## Deviations from the design, for you to check

1. **`Update::Status { sync, cursor }` is a struct variant**, not `Status(&SyncStatus)`. An application that keeps the cursor resumes with `watching().from(cursor)` after a restart, without a reset. The design and README snippets match it.
2. **The reset reads the cursor without syncing** (the log's end, before the items are read). An earlier draft used `changes(Now, ZERO)`, which counts as a zero timeout and made a pending write's sync due at once. The first sync now comes with the first wait, by the policy.
3. **The web example's watch waits 5 s, not 30.** A sync that brings nothing doesn't end a wait (only a change, a failure or the timeout does), so the wait's length is how late "Synced just now" can be. I found this in the browser: with 30 s the line stayed on "Syncing…" at first load.

## Test report

`cargo make dev` passed: fmt, ast-grep, module-files, clippy `-D warnings`, the tests, coverage and deny.

| Suite | Result | Time |
|---|---|---|
| Unit (lib 338, tasks 15, tasks_web 13, cli 11) | all pass | 1,458 ms of the 1,500 budget |
| Integration and doctests | all pass | 3,327 ms of 10,000 |
| Coverage (unit only) | 99.05% lines; `store/changes.rs` 98.94%, `store/watch.rs` 94.81% | |
| `cargo deny check` | ok | |

What remains uncovered in the new code is only the `?` of SQLite reads failing, which no unit test reaches without injecting a fault.

**New unit tests, all on the fake clock with no sleeping**

`store::changes` (23 tests):
- A wait with nothing changed ends at its timeout with the cursor unchanged. With `Duration::MAX`, the stop flag ends it.
- A change already after the cursor, or a lost cursor, returns at once.
- Another store's write to the file wakes the wait within a poll: written at 3.05 s, seen at 3.1 s. A read-only store sees it too.
- A wait syncs when due and returns with what the pull brought.
- A wait returns when syncing starts failing, and again when it stops.
- The stop flag ends a wait at the next look.
- Every due rule of the sync policy is exercised through timeouts.

`store::watch` (10 tests):
- reset, then items, then changes and statuses;
- `from(cursor)` with kinds, conflicts and newer-version items;
- what a sync didn't take (a corrupt blob);
- a lost cursor restarts with a reset;
- a read-only store shows its items as read-only;
- a reset shows only the watched kinds;
- a flag set before the first update;
- a migrated item is shown once, in its new shape;
- only the store's own error ends a watch;
- the notice sentences.

`clock`: scheduled actions run at their time, in order, once.

`tasks_web`: the live view counts changes, keeps the last status and numbers its notices.

**Integration**
- `tests/watch.rs`: two stores on one real file, with the watcher on its own thread syncing through a folder. It sees the reset, the item written before, three writes in order, then a delete. It stops when the flag is set (0.31 s).
- `tests/example_tasks_web.rs`: the server with `--sync-folder`. `/api/live` shows the watch synced. An item the CLI adds raises the count.

**By hand, in headless Chrome**
- With a seeded database and `--sync-folder`, the status line read "Synced just now" in green.
- A task added with the CLI under a fresh title appeared in Today without a reload, the view kept its place, and there were no script errors.
- With `--sync-folder` pointing at a plain file, `/api/live` gave `failures: 1` and "Not a directory" at once, because a failure starting ends the wait. The page showed it in red: "Can't sync: the transport: Not a directory (os error 20); trying again at 05:22 PM."

## Findings

- **Fixed:** with the 30 s default the web example's status line lagged (deviation 3).
- **Noticed, not changed:** two processes on one file share its sync schedule (on purpose, design §3.5). A second server on the same file with a broken transport shows no failure until the first one's success is older than the policy's interval. That is how the schedule is meant to work, but it can surprise someone trying it.
- **The unit time budget is tight:** 1,458 of 1,500 ms. The property tests (64 cases) are most of it. Lowering them is still your call (asked earlier).
