# ADR-015: Local work doesn't wait for a sync

- **Status:** proposed, 2026-12-27 (SDB-95). Adds to
  [ADR-012](ADR-012-opening-creating-and-syncing-a-database.md); keeps sidedb without threads of its own (design §8,
  decision 4)
- **Design:** §3.5

## Context

atm measured its writes on a remote that answers in 1.5 s: most of those sent a few seconds apart took 3 s, a fetch and a
push, and so did reads on other handles of the same database. There are two causes, and no database lock is one of them:
the store file is in WAL mode, and no transaction is open while a sync waits for the remote.

- **A due sync runs inside the call that finds it due** (ADR-006), and that call waits for the remote. A write is due 5 s
  after it's made, so an application in use pays for a sync every few clicks.
- **While one handle syncs, the others start the same sync.** An attempt is recorded as it starts, which is meant to make
  one sync of a due one. That holds for the interval. A write is pending until the sync that pushes it succeeds, so it
  stays due all along: each managed handle called meanwhile, or dropped, syncs too, and waits as long. A test shows it:
  a second handle's call during the first one's push lists the remote again.

## Decision

1. **An application that can't wait uses two kinds of handle,** which it can do today:

   ```rust
   // On a thread of its own: syncs when a sync is due, and says what changed
   let syncing = repo.database("tasks")?;
   for update in syncing.changes(&ChangesQuery::new().follow())? { /* … */ }

   // Everywhere else: reads and writes, and never waits for the remote
   let db = repo.database_with("tasks").sync(SyncControl::Manual).build()?;
   ```

   The following handle sees the others' writes and pushes them by the database's schedule. `tests/local_work_during_sync.rs`
   holds a push at the remote and reads and writes meanwhile. The README and `SyncControl::Manual` describe it.
2. **sidedb still starts no threads.** The application has the thread already, as it follows the feed.
3. **One sync at a time for a database's own schedule.** The store file records the sync under way: the last row of the
   change log when it started, cleared when it ends.
   - A method, or a feed, that finds a sync under way goes on without one. It never waits for it.
   - A write made after that sync started may not be in it. Once the sync ends, the write is due by the schedule.
   - `Database::sync`, and dropping a managed handle, sync during another's only for such a write, so a command still
     pushes its own write before it exits. Two pushes at once are settled as today: the one refused pulls and pushes again.
   - `SyncOptions::now` always syncs.
4. **A sync that never ended** (its process was killed) counts as under way until the interval has passed since it
   started, when a sync is due anyway. Until then its writes wait, 66 s at most by the default schedule.
5. **What a failure is stays as it is:** recorded in the status, said by the feed, and backed off from.

## Alternatives

- **A thread of sidedb's own,** per database or per handle: nothing for the application to arrange, but it needs a way to
  stop, a rule for a process that exits, and a panic's way out, and a short command gains nothing. It can still be added
  over the two handles, by choice.
- **Syncing in steps on the caller's thread,** the store free between them: the caller waits as long.
- **A longer delay after a write** (`Settings::sync_after_write`, up to the interval): fewer calls wait, each as long.
- **Clearing the pending write as a sync starts:** a sync that fails, or a process that is killed, would lose track of it.

## Consequences

- A managed handle's call still waits when it is the one that syncs. That is its contract: simple, for commands and
  scripts.
- The store file gets a column, so its format goes up: an older sidedb refuses the file. It is this clone's own and is
  upgraded as it's opened; nothing that syncs changes.
- SDB-94 (sharing a `Database` across threads) can share a manual handle: a sync no longer has to fit under its lock.
- atm's part: open the handles that serve requests as `Manual`, and let the handle that follows the feed sync.

## Implementation, once accepted

One task, points 3 and 4: the column and its upgrade, `next_due`, and the storage contract. Its tests: a call, a feed and
a drop during another handle's sync, with and without a write made since it started; a sync that fails; one that never
ended, before and after the interval; `SyncOptions::now` during another.
