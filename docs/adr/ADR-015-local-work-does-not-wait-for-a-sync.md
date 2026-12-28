# ADR-015: Local work doesn't wait for a sync

- **Status:** accepted, 2026-12-28 (Hakan, in CR-84, round 2); built in SDB-100 (points 3 and 4) and SDB-101 (point 5). Adds to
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
4. **A sync is under way while it shows signs of life,** however long it takes. The process that runs it renews its mark
   in the store file every 5 s. Without a renewal for 15 s, its process was killed: the mark counts for nothing, and its
   writes are due again.
   - Between its own steps, a merge of pulled items among them, it renews once 5 s have passed.
   - While git runs, it looks each second whether 5 s have passed, and renews. A thread reads git's output meanwhile and ends with the
     command, as the one that writes git's input does today. sidedb still has no thread between calls.
   - A sync shorter than 5 s, as most are, never renews.
   - 15 s is the longest gap a live sync should leave, with room to spare: 5 s between renewals, and up to 5 s waiting for
     another process's write. Taking a live sync for dead costs a duplicate sync, nothing more. Measured
     (SDB-100, this machine, a release build): a sync that pulls 10,000 items while another process writes 100 every 50 ms
     took 0.58 s in all, so its own steps leave no gap to speak of. On real git, a push held for 20 s stayed under way.
5. **A git that hangs fails.** Renewals say that the process lives, not that the remote answers, so git gives up on a
   connection that has gone silent, and the sync fails as any does. The call that syncs no longer hangs for it either.
   - Over HTTPS: `http.lowSpeedLimit` and `http.lowSpeedTime`, unless the user's git config sets them. A server that is
     busy but alive sends keepalives, which count.
   - Over ssh: `ServerAliveInterval` and `ServerAliveCountMax` in the ssh command sidedb gives git, which it does only
     when the user has none.
   - With an ssh command of the user's own, those are theirs to set, so a sync stops renewing after 10 minutes, and others
     no longer hold back for it.
6. **What a failure is stays as it is:** recorded in the status, said by the feed, and backed off from.

## Alternatives

- **A thread of sidedb's own,** per database or per handle: nothing for the application to arrange, but it needs a way to
  stop, a rule for a process that exits, and a panic's way out, and a short command gains nothing. It can still be added
  over the two handles, by choice.
- **Syncing in steps on the caller's thread,** the store free between them: the caller waits as long.
- **A longer delay after a write** (`Settings::sync_after_write`, up to the interval): fewer calls wait, each as long.
- **A mark that expires with the sync interval,** 66 s by default, with no renewals: simpler, but writes wait that long
  after a kill, and a healthy sync that takes longer is taken for dead.
- **A lock of the operating system's on a file,** held while syncing: gone the moment its process is, with no number to
  choose. It needs a second file beside the store, its behavior checked on three platforms and on network folders, and
  something else for a database in memory: too much to save 15 s after a kill.
- **Clearing the pending write as a sync starts:** a sync that fails, or a process that is killed, would lose track of it.

## Consequences

- A managed handle's call still waits when it is the one that syncs. That is its contract: simple, for commands and
  scripts.
- The store file gets two columns, the log row and the last renewal, so its format goes up: an older sidedb refuses the file. It is this clone's own and is
  upgraded as it's opened; nothing that syncs changes.
- SDB-94 (sharing a `Database` across threads) can share a manual handle: a sync no longer has to fit under its lock.
- atm's part: open the handles that serve requests as `Manual`, and let the handle that follows the feed sync.

## Implementation, once accepted

1. **Points 3 and 4:** the columns and their upgrade, `next_due`, the renewals, and the storage contract. Its tests, by the
   fake clock: a call, a feed and a drop during another handle's sync, with and without a write made since it started; a
   sync that fails; one that is long and renews; one that stops renewing, before and after 15 s; `SyncOptions::now`
   during another. The gap between renewals is measured by a benchmark, by hand.
2. **Point 5:** git's limits, and the settings of the user's that win over them; design §5 says what they protect from.
