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
sidedb log                                      # each sync's commit: ID, time, author, items, message
sidedb export --json --at v1.2 > then.json      # every item as it was at a tag, or at a commit `log` lists
```

It runs in a git clone, and never takes a database's path: a database is named. `-C <folder>` runs it in another folder, as git's `-C` does.
Every command works on the clone's own copy of its databases, without the network.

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
- `sidedb log [--db <name>] [--limit N]` lists the commits the database's syncs shared, newest first (100 by
  default), as the clone's last sync left them: a line per push, with its commit ID, its time in UTC, its author, how
  many items it changed and its message's first line. Other replicas wrote it, so control characters are printed
  escaped.
- `sidedb export --json --at <commit or tag>` prints the items as they were at one of those commits. A commit ID (hex
  digits, abbreviated or not) must be in the database's shared history. A tag in the clone may name any commit whose
  tree holds a database: tag it before a risky change and it stays readable. A value starting with `-` is written
  `--at=<value>`. Every document is checked as a sync checks it; one that fails is left out, named on stderr, and the
  command exits with 1.
- **They write nothing:** no push, no ref, no file.

Apache-2.0.
