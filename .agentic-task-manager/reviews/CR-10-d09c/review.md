+++
id = "01a27d1b-b79f-7331-9bca-eac368c3d09c"
number = 10
title = "The sidedb command reads databases from git refs: listdbs, --db, export of all or some items"
status = "approved"
tasks = ["SDB-21"]
author = "claude:dfa9ff76"
reviewers = []
created = 2026-12-16T04:28:18Z
updated = 2026-12-16T04:41:36Z
+++

From CR-1 c9, c10 and c13. The command runs in a clone and finds its data through the refs. The store-file argument is gone.

## The command

```sh
sidedb listdbs                                   # refs/app/data	2 items	format 1	Loro 1.21.1
sidedb export --json                             # every item of the only database
sidedb export --json --db refs/app/data <ID>...  # one item, or several
```

- **A database** is a ref whose tree holds `store.json` at its root. sidedb doesn't fix the ref's name.
- **Without `--db`:** none fails with "no database among the refs of origin", one is used, and several fail, listing
  them and saying to name one with `--db`. `--db` naming a ref that holds no database fails, listing those that do.
- **IDs:** none means every item; with IDs, only those, once each, in ID order. An ID the database doesn't hold fails,
  naming it, before anything is printed.
- **`-C <folder>`** like git's; **`--remote <name or URL>`**, `origin` by default; **`--offline`**.
- Built with clap and anyhow; errors go to stderr as `Error: <context>: <cause>`.

## Where the refs are read from (my decision; design §4.4 has the table)

| Source | How | Cost |
|---|---|---|
| **The remote** (default) | `git ls-remote`, then one `git fetch --stdin` of the refs that may hold a database, with no destination ref and `--no-write-fetch-head` | two round trips plus the missing objects; it adds objects to the clone and writes no ref |
| **`--offline`** | `git for-each-ref` on the refs a sync fetched (`refs/sidedb/<the remote's hash>/…`), named back as `refs/…` | no network, nothing written; as of the last sync, and nothing in a clone that never synced |

I made the remote the default because this command is for looking at what the replicas share. A clone that never
synced, or synced long ago, would otherwise give an empty or stale answer without saying so.

## The library

- `GitRepository::new(repo, RefSource)` with `databases()` and `export(database, ids, out)`, and `GitDatabase` with
  `data_ref`, `commit`, `items`, `format` and `loro`. New public API; design §6 lists it.
- The checks a sync makes on a document (its header, an import on its own, the item it claims to be) are now one
  function, `sync::checked_document`. The merge and the export both call it. Export also checks the size limit
  (16 MiB).
- `GitRepository::new` is in `command_line.rs` with the other process edge. The scripted git moved from
  `transport_tests.rs` into `scripted.rs`, so both test modules share it.

## Security (design §5 updated)

- A ref name from `ls-remote` is the remote's. One that isn't a plain name under `refs/` (letters, digits, `-_./`, no
  `..`, no empty part, none starting with `.` or ending in `.lock`) is ignored. Branches, tags and the refs hosts
  keep for reviews and builds (GitHub, GitLab, Gerrit) are skipped. The names kept reach git on stdin.
- A document that fails a check is left out, named on stderr, and the command exits with 1.
- Blobs are read 16 at a time. **One weakness, inherited:** as in a sync's `list`, a blob is read whole before its
  size is checked. Bounding that needs `ls-tree -l` sizes in both places. I didn't do it here; it could be a
  follow-up task if you want one.

## Test report

`cargo make dev`: all pass. That is fmt, ast-grep, clippy, unit (216 library tests and 7 CLI tests in 890 ms of
1,500), integration (2,234 ms of 10,000), coverage and deny.

- **Library unit tests, against a scripted git** (21 new, `src/sync/git/repository/tests.rs`):
  - Listing:
    - no candidate refs means no fetch;
    - filtering: HEAD, branches, tags, peeled tags, `refs/pull`, a name with a space and a line with a forged object
      ID are all ignored, and only valid names are fetched, on stdin, in order;
    - a ref without `store.json` is not listed;
    - several databases in ref order;
    - a `store.json` naming nothing;
    - git failing at `ls-remote`, `fetch` and `ls-tree`, each with git's message.
  - `--offline` reads the sync's copies and names them back; a clone that never synced has none. One test checks
    that the prefix read is the one `GitTransport` writes, so the two can't drift.
  - Export:
    - every item in ID order;
    - an empty database;
    - the IDs named (one, and repeats read once), with only those blobs read;
    - a missing ID fails before any output;
    - a corrupt document, another item's document, and one at limit + 1 are left out with `Corrupt`, `WrongItem`
      and `TooLarge`;
    - a document whose header reads but whose body is broken;
    - 17 items read in two batches;
    - a store of format 2 refused;
    - a blob missing from the clone, and `cat-file` failing;
    - an output that can't be written.
  - A table of 26 ref names for the filter, and a table for object IDs.
- **CLI unit tests** (7, `crates/sidedb-cli/src/tests.rs`):
  - choosing the database: none, one, several, `--db` found, and `--db` not found, with or without others; exact
    names only;
  - the listing line, 0, 1 and many items, and Loro unknown;
  - the arguments with their defaults and with every flag, and 7 sets of wrong arguments.
- **Integration on real git** (9, `crates/sidedb-cli/tests/command.rs`, 0.10 s). Databases are synced to a bare
  remote by `GitTransport`, then:
  - a clone that never synced lists and exports (all, one, two with `--db`), and after that has **no ref and no
    `.git/sidedb` folder**;
  - a missing ID: exit 1 with the message, empty stdout;
  - `--offline` in a clone that never synced (none, with a hint), then in the writer's clone;
  - two databases plus a branch and a ref of another tree: `listdbs` lists the two, export without `--db` fails
    listing them, `--db` reads each, and `--db refs/misc/notes` fails;
  - a remote with no database;
  - `-C` from another folder, a renamed remote with `--remote`, and a remote given by URL;
  - an unreachable remote, and `--offline` outside a clone, each with git's message;
  - usage errors exit 2; `--help` and `--version`.
- **Coverage:** 99.25%. `repository.rs` is at 100%. The 25 lines left are the ones CR-9 listed (one moved to
  `sync.rs:29`). The CLI binary isn't in the figure, since `--lib` measures the library: its logic is in pure
  functions with unit tests, and its `main`/`run` glue is tested on real git.

## To check

- Is the remote the right default, or would you rather read locally by default and fetch only with a flag?
- The two output formats: `listdbs` is tab-separated, one line per database, with nothing on stdout when there are
  none; a refused document gives exit 1 after the JSON is printed.
