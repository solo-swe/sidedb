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
sidedb export --json > items.json               # every item a sync shared
sidedb log                                      # each sync's commit: ID, time, author, items, message
sidedb export --json --at v1.2 > then.json      # every item as it was at a tag, or at a commit `log` lists
```

It runs in a git clone, and never takes a file's path. `-C <folder>` runs it in another folder, as git's `-C` does.

## The clone's databases

A database is named by the name its application opens it with in the clone (`Store::open_in_repository`).

- `sidedb listdbs` prints each database's name and item count. Deleted ones are listed only with
  `--include-deleted`, with how many items a restore brings back.
- `sidedb deletedb <name>` deletes a database. It is a change like any other: the application's next sync deletes it
  in every replica. The items are set aside, never removed: each replica first adds what it hadn't synced, so nothing
  anyone wrote is lost, and the database reads as empty. A database written to after its deletion holds the new items.
- `sidedb restoredb <name>` undoes the database's latest deletion: its items come back, with every change made to them,
  when the application next opens, syncs or looks for changes, and its next sync restores them in every replica.
- **No purge:** data that went into sidedb can't be erased with sidedb's commands. It stays in the replicas, the remote
  and the git history sync shares; erasing it means rewriting that history in every replica and remote.

## What a sync shared

`export` and `log` read the git refs a sync shares, never a clone's own copy:

- **A database** there is a ref whose tree holds sidedb's `store.json` at its root. The application names the ref.
- `sidedb export --json [--db <ref>] [ID ...]` prints the items as JSON: their fields, links and a summary of their
  history, deleted ones too, every item without IDs. The format is in [sidedb's docs](https://docs.rs/sidedb).
  - Without `--db`, the only database is read. If there are none or several, it fails and says so.
  - An ID the database doesn't hold fails, naming it, before anything is printed.
  - `--at <commit or tag>` prints the items as they were there. A commit ID (hex digits, abbreviated or not) must be
    in the database's history. A tag may name any commit whose tree holds a database: tag the ref before a risky
    change and it stays readable. A value starting with `-` is written `--at=<value>`.
- `sidedb log [--db <ref>] [--limit N]` lists the database's commits that changed items, newest first (100 by
  default): a line per sync's push, with its commit ID, its time in UTC, its author, how many items it changed and its
  message's first line. The remote wrote all of it, so control characters are printed escaped.
- **Where they read:** by default, the remote as it is now (`--remote <name or URL>`, `origin` by default): one
  `git ls-remote` and one `git fetch`, which adds objects to the clone and writes no ref (`--at` a tag fetches the tag
  the same way). `--offline` reads, without the network, the copies the clone's last sync left, and its own tags.
- **They write nothing:** no push, no ref, no file. Every document is checked as a sync checks it. One that fails is
  left out, named on stderr, and the command exits with 1.

Apache-2.0.
