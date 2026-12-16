# ADR-002: sidedb keeps the store; an application names a repository, never a file

- **Status:** accepted, 2026-12-16 (Hakan, in CR-25). Replaces [ADR-001](ADR-001-the-model-sync-and-storage.md)'s
  storage location: "under the application's folder (atm: `.git/atm/items.sqlite`)", and `Store::open(path)` on a
  file. Its consequence "starting again is a new clone" is changed by
  [ADR-003](ADR-003-deleting-and-restoring-a-database.md): `sidedb deletedb` starts again
- **Design:** §4.1, §5, §6, §8 decision 5

## Context

Until 0.1, an application opened a store with `Store::open(path, schema)`, the path a SQLite file it chose. The
examples passed it on to people as `--db tasks.sqlite`, and the file sat in the working folder, untracked, for git
to show and for a person to wonder whether to delete.

To a person, sidedb is an application's commands and data synced through git; the file is sidedb's internals. A
file with a readable name and a `.sqlite` extension invites people and tools to open it, query it and depend on its
tables. That would make the file an API nobody chose, and sidedb couldn't change its storage once anyone did.

## Decision

- **An application names a git repository and itself:** `Store::open_in_repository(repo, name, schema)`. sidedb
  finds the clone's common git folder (so the clone's worktrees share one store) and keeps the store there, under
  `sidedb/<16 hex digits>/`, the digits a hash of the name. One store per name and clone.
- **Nothing in the path names what it holds:** no application name, no `.sqlite`, no readable file name inside.
- **Never in the working tree, never committed.** No `.gitignore` entry is needed.
- **Without git,** `Store::open(folder, schema)` takes a folder, not a file. It's for the folder transport and for
  tests, and its contents are just as much sidedb's own.
- **The contents are no API:** their names, format and number of files may change in any release. sidedb migrates
  what an earlier release wrote, as §4.3 already requires. People and tools read the data through the application or
  `sidedb export`.
- **The examples follow:** `tasks` and `tasks_web` take `-C <repo>` (the current folder by default), and `sync` goes
  through that repository's `origin`.

## Consequences

- Removing a clone removes its store. Starting again is a new clone; each clone is its own replica, as before.
- An application can't put its store elsewhere, for example on another disk. If one needs to, that's a new option
  sidedb offers, not a path the application builds.
- Opening needs git: `open_in_repository` runs `git rev-parse` once. Outside a clone it fails with git's error.
- A hash isn't a secret: a determined person can still find and open the store. The point is that nothing invites
  it, and nothing promises it stays the same.
- Breaking for 0.1's API before release: `Store::open` and `Store::open_read_only` now take a folder.
