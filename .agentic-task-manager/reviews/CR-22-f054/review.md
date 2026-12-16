+++
id = "01a27e40-d8b8-75f6-a8bf-f9d6e70ff054"
number = 22
title = "Changes API: the change log, the cursor, the sync policy and Store::changes"
status = "approved"
tasks = ["SDB-35"]
author = "claude:dfa9ff76"
reviewers = []
created = 2026-12-16T09:48:28Z
updated = 2026-12-16T17:01:06Z
+++

## What changed

SDB-35, the first half of design §3.5: what changed in a store, and a sync schedule every process on the file shares.

- **Store format 4:** `change_log`, `change_conflicts` and `sync_state` (`src/store/db.rs`). A file of format 1 to 3 gets them, empty, at its open.
- **Every write is logged** where the documents are (`db::write` takes the source): a put (`Write`), a merge (`Pull`, and `Migration` after it when the merge migrated), the open's migration (`Migration`), a hook's resolve (`Resolve`). A merge's concurrent writes go in `change_conflicts` against its row; a sync's refusals in the log with their reason. Past 10,000 rows a write drops the oldest; `AUTOINCREMENT`, so no number is reused.
- **`Store::changes(since, timeout)`** (`src/store/changes.rs`): migrates what an older application wrote since the open, syncs when due, and returns each changed item once by its latest change (sources each once, latest first), the refusals, the conflicts, `complete` (false for another file's cursor, one past the end, or one older than the log), the cursor and a `SyncStatus`.
- **`Store::sync_through(transport, policy)`** and **`Store::sync_if_due()`**. `SyncPolicy` (60 s, 5 s after a write, backoff to 15 min, jitter up to 10% from the replica ID and attempt number); an invalid one is `Error::InvalidPolicy`. The schedule is read and the attempt recorded in one immediate transaction: two stores on a file make one sync.
- **`Store::sync` counts too:** it records its attempt and its outcome. Only a `TransportError` is a failure; the store's own error fails the call and isn't recorded as the remote's.
- **A failing migration step in a sync refuses its item** (`Refusal::Migration { step, error }`), as CR-16 decided; the open still fails on one. `Hook::migrate`'s docs say so.
- **`Transport::last_commit()`**, `None` by default; the git transport's is the commit it listed or pushed.
- New public types (`src/changes.rs`): `Since`, `Cursor` (text `replica.seq`), `MalformedCursor`, `Changes`, `ItemChange`, `ChangeSource`, `SyncStatus`, `SyncFailure`, `SyncPolicy`. `Refusal` gets `Display`.
- **The tasks example:** global `--sync-folder`/`--sync-git`; after any command but `sync`, it attaches the transport and calls `sync_if_due`; a failure is one line on stderr and the command still succeeds. `examples/tasks/README.md` (named by `main.rs` since SDB-22, never written) is written, with that.
- Docs: the crate docs get a section and a doctest; design §3.5 records what was built.

## Deviations from the design, for the reviewer

- `changes` doesn't wait yet: a timeout above zero returns at once (the only difference: a pending write waits for its delay). The wait, `watch`, `Update` and `Notice` are SDB-36's, as planned.
- `SyncFailure` is the time and the transport's message, without a kind (the design said "and its kind").
- `sync_state` has no "oldest pending write's time": pending writes come from the log, as this file's own rows after the last one a sync pushed. A sync records the row before the first write another process made while it ran, so that write stays pending.
- The tasks example takes no environment variables for the remote (that would need clap's `env` feature): the flags only.

## Test report

| Check | Result |
|---|---|
| `cargo make dev` (fmt, ast-grep, module-files, clippy, unit, integration, coverage, deny) | green |
| Unit tests | 321 + 13 + 7 + 11 pass, 1,444 ms (budget 1,500) |
| Integration tests and doctests | all pass, 3,568 ms (budget 10,000) |
| Unit coverage | 99.16% of lines (minimum 99) |
| `cargo make proptest` (4,096 cases each) | 4 pass, 42 s |
| `cargo deny check` | ok |

**What the new tests cover**

- `src/changes/tests.rs`: the cursor's text and 9 malformed ones; each source's name; the policy at and past each bound; the jitter's range, spread and determinism; each due rule (never synced, the interval, a pending write with and without a zero timeout, a write later than the interval); the backoff doubling to its cap, a pending write waiting for it; `is_empty`.
- `src/store/changes/tests.rs` (fake clock, a shared in-memory transport):
  - local changes without a transport; `Since::Now`; a cursor passed again;
  - one entry per item, in the order of their latest change, sources latest first, a deletion;
  - a cursor from another file, past the end, older than the log, and at its bound;
  - the log keeps 10,000 rows and never reuses a number;
  - each due rule end to end; failures, backoff and recovery, the last failure kept; a deferred push isn't a failure but keeps writes pending; a store failing;
  - two stores on one file (a real SQLite file in the test's folder) make one sync, see each other's writes, and push the other's write;
  - conflicts a merge found, seen by another store on the file;
  - `Resolve` and a merge's `Migration` as sources; a refused document; a failing step refusing only its item;
  - the store's own error in a scheduled sync; an invalid policy; a sync by hand counted, with the remote's commit; a store opened read-only never syncs and writes nothing.
- `src/sync/tests.rs`: every refusal's text round trip, 10 texts that aren't one, and every refusal's sentence.
- `src/value.rs`: a scalar's bytes round trip; truncated, unknown and too-deep bytes read as none.
- The format test covers 1, 2 and 3 now; the migrate tests expect the refusal instead of the error.
- The git transport's last commit (listed, then pushed); the folder's is none.
- `tests/example_tasks.rs`: `--sync-folder` pushes a command's write before it exits; a remote it can't reach leaves the change, the command succeeds, and stderr says so.

**Findings**

- `examples/tasks/main.rs` named a README that didn't exist; written here.
- **Unit time:** the suite ran 1,432 to 1,524 ms over five runs while this was built, against 1,310 ms before it. Every write now adds a log row, and the four merge property tests (64 cases each) set the suite's time: 0.85 s alone, 1.3 to 1.5 s among the rest. Done here: the log's statements are cached, and the migration batch is 16 items under `cfg(test)` instead of 256 (the batch tests crossed it with 257 items). It is under the warning now, but near it. Lowering the unit suite's proptest cases (AGENTS.md says 64) is yours to decide.
- The uncovered lines this change adds are SQLite's and Loro's error branches (`?` on a failed query or migration), which no unit test reaches without injecting a fault. Two helpers in `db.rs` (`one`, `run`) hold most of them in one place.
- I stubbed out the log once to measure its cost. That run failed, and proptest wrote three regression entries; I removed them, and `proptest-regressions/` is unchanged.
