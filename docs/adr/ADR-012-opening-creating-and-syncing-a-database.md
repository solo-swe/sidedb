# ADR-012: A database is opened by name or with options, and its handle may sync only when asked

- **Status:** accepted, 2026-12-24 (Hakan, in the design of SDB-84 and SDB-85). Changes
  [ADR-006](ADR-006-one-shape-for-the-api-and-the-command.md)'s `Repository::database`, `create` and `sync`, and
  `Database::sync`
- **Design:** §3.5, §6

## Context

- **Every method syncs first when a sync is due** (ADR-006), so an application needn't. One that is about to do several
  operations pays for a slow sync in the middle of them. The only way out was `SyncMode::Manual`, a setting kept in the
  database: it stops syncing for every process on it, and has to be set back.
- **Opening took an `Option` for the name,** `None` meaning the default database, and creating one for the schema:
  `repo.create("tasks", None)` doesn't say what isn't there. There was no place for another option.
- **A sync took options always,** and ran whether one was due or not unless told `if_due`. Asked only when due, it gave an
  empty report both when nothing was due and when the remote failed.

## Decision

1. **A name is a name.** `repo.database("tasks")` opens a database and `repo.create("tasks")` makes one. The default
   database has its own method, `repo.default_database()`.
2. **Options go through a builder**, whose `build()` does the work and gives every error:

   ```rust
   let db = repo.database_with("tasks").sync(SyncControl::Manual).build()?;
   let db = repo.default_database_with().sync(SyncControl::Manual).build()?;
   let db = repo.create_with("tasks").schema(&schema).build()?;
   ```

3. **`SyncControl` is the handle's, never the database's.** A `Managed` handle, the default, syncs by the database's
   settings, as before. A `Manual` one never syncs on its own: not in its methods, not in a feed it follows, not when it
   is dropped. Other handles, processes and the `sidedb` command sync the same database as they would, and the feed of
   the manual handle gives what they bring. It still brings the database in line with its record, so a deletion made
   elsewhere is seen.
4. **`db.sync()` syncs if a sync is due**, the same as `db.sync_with(&SyncOptions::new())`; `SyncOptions::now` syncs
   whether one is or not. Both give `Option<SyncReport>`, `None` when none was due, and an error when the remote fails.
   They sync a handle or a database that is manual too: that is what asking is. `Repository::sync` and `sync_with` do
   the same for every database.
5. **`db.batch(|db| { … })` runs several operations with no sync between them,** then syncs once if one is due, also when
   the closure failed. It isn't a transaction: each write is saved by itself, and an error undoes nothing. On a manual
   handle nothing syncs after it either.
6. **The command keeps its shape.** `--db` stays optional, `sidedb sync` syncs now, as a person who types it means, and
   `--if-due` only when one is due. A script runs that one again and again, so a failure of the remote is said on stderr
   and doesn't fail the command.

## Alternatives

- **The closure alone,** without the manual handle: a batch that spans functions, or a server that syncs on a timer of
  its own, has nowhere to put it.
- **The manual handle alone:** the sync at the end is easily forgotten.
- **`SyncMode` for the handle too:** the setting's `Scheduled` and the handle's `Managed` are not the same, as a managed
  handle on a database set to manual doesn't sync. One name for both would hide which of them holds.

## Consequences

- It breaks the API, in 0.7.0. An application's own `Repository` implements `open_database`, `create_database` and
  `sync_with`; the others are provided.
- A database set to manual (`SyncMode::Manual`) is synced by `sync()` when a sync is due. `if_due` left it out before,
  though the design said that asking syncs it. So `sidedb sync --if-due` now syncs such databases too.
