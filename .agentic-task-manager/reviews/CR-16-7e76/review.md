+++
id = "01a27ded-7a35-72bc-871c-efca4f207e76"
number = 16
title = "Design: Store::changes, one long-polling API"
status = "approved"
tasks = ["SDB-34"]
author = "claude:dfa9ff76"
reviewers = []
created = 2026-12-16T08:17:25Z
updated = 2026-12-16T08:42:37Z
+++

# SDB-34: design for `Store::changes`, one long-polling API

The design's new **§3.5 What changed, and when to sync**, as we agreed in chat on 2026-12-16. Also updated: §3.1 (scheduling is no longer only the application's), §4.1 (the new tables), §6 (the API) and §8 (decision 4).

## Decisions to check
These go past what we agreed in chat, so they're the review's main points:
1. **The transport and policy belong to the store:** `Store::sync_through(transport, policy)` attaches them once, so `changes(since, timeout)` takes nothing else. A store without one reports local changes only. *Not chosen:* passing the transport on every call.
2. **A server opens a second `Store` on the same file** for its writes while one store waits (`changes` takes `&mut self`). The waiting store checks `PRAGMA data_version` every 100 ms and reads the log only when it changed.
3. **`Cursor` = replica ID + sequence number**, readable and writable as text so a command can keep it. A cursor from another file gives `complete: false`.
4. **The change log:** `change_log` (a row per item per write, merge, migration or resolve, and per refusal) and `change_conflicts`, written in the same transaction as the change, inside `db::write`. Capped at 10,000 rows; older cursors get `complete: false`.
5. **The policy:** defaults of every 60 s, 5 s after a write, backoff doubling from 60 s up to 15 min, and 10% jitter. Limits: interval ≥ 5 s, write delay ≤ interval, cap ≥ interval. An invalid policy is refused with `Error::InvalidPolicy`.
6. **Jitter is derived from the replica ID and the attempt number**, not random: tests know it, and no RNG dependency is needed.
7. **One sync across processes:** a process takes the sync in an immediate transaction (compare-and-set on the last attempt), so two processes finding it due make one sync.
8. **Zero timeout:** a pending local write is due at once, but backoff still applies, so an offline CLI doesn't retry on every run.
9. **Early return** happens when the log gets an entry after `since`, or when syncing starts or stops failing. A sync with nothing new doesn't return early.
10. **Errors:** a `TransportError` is recorded in `SyncStatus.last_failure`; only the store's own errors are `Err`.
11. **Store format 3** adds the tables. Older sidedb versions refuse the file, since they would write without logging.

## Test report
A document change only: `docs/design.md`. No code changed, so no tests were run for this commit. The design's *Tests* paragraph lists the unit and integration cases SDB-35 and SDB-36 will cover, all with a fake clock and no time asserted.

## Findings
- There is no `docs/adr/` folder yet, although AGENTS.md mentions one. I recorded the decision in the design's §8 (decision 4) rather than writing the first ADR for it.
- SDB-35's description predates `sync_through` and `InvalidPolicy`. I'll update it to match this design once the review settles it.
