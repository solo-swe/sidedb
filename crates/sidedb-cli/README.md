# sidedb-cli

The `sidedb` command, for databases written by the [sidedb](https://crates.io/crates/sidedb) library and synced over
git.

```sh
cargo install sidedb-cli
cd my-clone
sidedb listdbs                                  # tasks	28 items
sidedb deletedb tasks                           # deleted tasks: 28 items set aside; …
sidedb listdbs --include-deleted                # tasks	deleted	28 items to restore
sidedb restoredb tasks                          # restored tasks: 28 items back
sidedb setschema tasks rename.json              # set the schema of tasks: version 0750c76c…, shared by its next sync
sidedb export --json > items.json               # every item
sidedb export --json --derived                  # with what the schema derives for each
sidedb history 0190f0e0-…                       # an item's changes: time, who, fields, message
sidedb log                                      # each sync's commit: ID, time, author, items, message
sidedb export --json --at v1.2 > then.json      # every item as it was at a tag, or at a commit `log` lists
sidedb sync                                     # synced tasks: 2 items in, 1 item out
sidedb status                                   # tasks	synced …	next sync …: how syncing goes
```

It runs in a git clone, and never takes a database's path: a database is named. `-C <folder>` runs it in another folder, as git's `-C` does.
Every command works on the clone's own copy of its databases, and syncs it first when a sync is due.

## Sync

Sync is sidedb's: no application needs to be running for a database to be shared.

- Before a command reads a database, and after one writes it, the database syncs when a sync is due: at most once a
  minute, and at once when the clone has writes no sync pushed. A sync that fails warns on stderr, and the command goes
  on with the clone's copy; it tries again later, backing off.
- `sidedb sync [name]` syncs now. Without a name, it syncs every database the clone holds and every one its remote
  shares: in a new clone, that is how the shared databases arrive.
- A database syncs with the clone's `origin`; `git config sidedb.<name>.remote <remote>` names another.
  `git config sidedb.<name>.sync manual` turns the syncing before and after commands off, leaving `sidedb sync`. A
  clone without the remote syncs nothing, and `sidedb sync` says why.
- `sidedb status [--db <name>]` shows how syncing goes, a line per database, separated by tabs: when it last synced
  (UTC), or `never synced`; the failure since, if one came after it, with how many in a row and the first line of what
  git said; when it syncs next (`syncs when asked` when manual, `can't sync` without the remote); and
  `writes not shared yet` when it has writes no sync has pushed. It syncs nothing, so it is where a failure shows that
  a later command, waiting out the backoff, doesn't warn of again:

  ```
  tasks	synced 2026-12-17 09:12:04 UTC	failed 2026-12-17 09:40:31 UTC (3 in a row): git ls-remote: fatal: …	next sync 2026-12-17 09:48:31 UTC	writes not shared yet
  ```
- The application indexes and derives what the command's sync brought in when it next opens, syncs or looks for
  changes.

## The clone's databases

A database is named by the name its application opens it with in the clone (`Store::open_in_repository`). A command
that reads one takes `--db <name>`, needed only when the clone has several: without it, the only one is read, and none
or several fail, saying so.

- `sidedb listdbs` prints each database's name and item count. Deleted ones are listed only with
  `--include-deleted`, with how many items a restore brings back.
- `sidedb deletedb <name>` deletes a database. It is a change like any other: the application's next sync deletes it
  in every replica. The items are set aside, never removed: each replica first adds what it hadn't synced, so nothing
  anyone wrote is lost, and the database reads as empty. A database written to after its deletion holds the new items.
- `sidedb restoredb <name>` undoes the database's latest deletion: its items come back, with every change made to them,
  when the application next opens, syncs or looks for changes, and its next sync restores them in every replica.
- **No purge:** data that went into sidedb can't be erased with sidedb's commands. It stays in the replicas, the remote
  and the git history sync shares; erasing it means rewriting that history in every replica and remote.

## Its schema

The schema lives in the database, as a chain of versions synced with it
([the schema guide](https://github.com/solo-swe/sidedb/blob/main/docs/SideDBSchemaGuide.md): every operation, the
file's forms, and examples).

- `sidedb setschema <name> <file>` adds a version from a JSON file: a lens from the latest version, a list of
  operations, or the first kinds of a database with no schema yet:

  ```json
  {"lens": [{"op": "rename_field", "kind": "task", "from": "owner", "to": "assignee"},
            {"op": "add_field", "kind": "task", "field": "priority", "type": "scalar", "default": 4}]}
  ```

  A lens that doesn't apply is refused, naming the operation. Nothing is rewritten: each application goes on reading
  and writing the database at its own version, and the commands here read it at its latest. The application's next
  sync shares the version with every replica.

## Reading a database

- `sidedb export --json [--db <name>] [ID ...]` prints the items as JSON: their fields, links and a summary of their
  history, deleted ones too, every item without IDs. The format is in [sidedb's docs](https://docs.rs/sidedb). It
  reads the clone's database as it is, writes not yet synced included. An ID the database doesn't hold fails, naming
  it, before anything is printed.
- `sidedb export --json --derived` adds to each item what its schema's expressions derive for it
  ([the derived data guide](https://github.com/solo-swe/sidedb/blob/main/docs/SideDBDerivedDataGuide.md)):
  `"derived": {"fields": {"open_subtasks": 1}, "events": [{"event": "completed", "time": …, "subject": …, "group": …, "actor": …}]}`.
  What an application derives with its own code isn't there.
- Each item says who created it and who last updated it, and when: `"created_by": {"name": …, "email": …}`,
  `"created_at"`, `"last_updated_by"` and `"last_updated_at"` (UTC milliseconds). A clone writes as its git
  `user.name` and `user.email`; `git config sidedb.<name>.author name-only` keeps the email out, since what goes in a
  database syncs to every replica and can't be purged. It is what the writer's git said: a claim, not a proof.
- `sidedb history [--db <name>] <ID>` prints an item's changes, oldest first, from the clone's database: a line each,
  separated by tabs, with its time in UTC, who wrote it (`-` when it records no one), the fields it changed and its
  message's first line, control characters escaped:

  ```text
  2026-12-17 05:20:11 UTC	Ada <ada@example.com>	title	create the task
  2026-12-17 05:24:40 UTC	Bob	status	mark it done
  ```

  A field it can't tell, because the database trimmed the history before that change, is `?`.
- `sidedb log [--db <name>] [--limit N]` lists the commits the database's syncs shared, newest first (100 by
  default), as the clone's last sync left them: a line per push, with its commit ID, its time in UTC, its author (the
  git user of the clone that synced, or `unknown` when it had none), how many items it changed and its message's
  first line. Other replicas wrote it, so control characters are printed
  escaped.
- `sidedb export --json --at <commit or tag>` prints the items as they were at one of those commits. A commit ID (hex
  digits, abbreviated or not) must be in the database's shared history. A tag in the clone may name any commit whose
  tree holds a database: tag it before a risky change and it stays readable. A value starting with `-` is written
  `--at=<value>`. Every document is checked as a sync checks it; one that fails is left out, named on stderr, and the
  command exits with 1.
- **They write nothing** but the sync when due: no ref, no file of their own.

Apache-2.0.
