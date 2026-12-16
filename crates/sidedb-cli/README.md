# sidedb-cli

The `sidedb` command, for databases written by the [sidedb](https://crates.io/crates/sidedb) library and synced over
git refs.

```sh
cargo install sidedb-cli
cd my-clone
sidedb listdbs                                  # refs/app/items	42 items	format 1	Loro 1.21.1
sidedb export --json > items.json               # every item of the only database
sidedb export --json --db refs/app/items <ID>   # one item, or several IDs
sidedb log                                      # each sync's commit: ID, time, author, items, message
sidedb export --json --at v1.2 > then.json      # every item as it was at a tag, or at a commit `log` lists
```

It runs in a git clone and finds its data through the refs, never a file's path:

- **A database** is a ref whose tree holds sidedb's `store.json` at its root. The application names the ref.
- `sidedb listdbs` prints each database's ref, item count, format and the Loro version that wrote it.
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
- **Where it reads:** by default, the remote as it is now (`--remote <name or URL>`, `origin` by default): one
  `git ls-remote` and one `git fetch`, which adds objects to the clone and writes no ref (`--at` a tag fetches the tag
  the same way). `--offline` reads, without the network, the copies the clone's last sync left, and its own tags.
- **It writes nothing:** no push, no ref, no file. Every document is checked as a sync checks it. One that fails is
  left out, named on stderr, and the command exits with 1.
- `-C <folder>` runs it in another folder, as git's `-C` does.

Apache-2.0.
