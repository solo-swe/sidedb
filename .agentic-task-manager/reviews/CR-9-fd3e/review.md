+++
id = "01a27d10-0305-76af-a764-d927eaecfd3e"
number = 9
title = "Unit coverage measured and enforced at 99%, its gaps closed"
status = "approved"
tasks = ["SDB-16"]
author = "claude:dfa9ff76"
reviewers = []
created = 2026-12-16T04:15:31Z
updated = 2026-12-16T04:20:21Z
+++

## What changed

- **`cargo make coverage`**: cargo-llvm-cov over the unit tests only (`--lib`), listing every line no unit test runs.
  It fails below `COVERAGE_MIN_LINES` (99). `check` and `dev` run it on Linux through `coverage-gate`; the figure
  is the same on every platform. It needs the toolchain's `llvm-tools`, now in `rust-toolchain.toml`, and CI installs
  cargo-llvm-cov 0.9.4 next to its other tools. That one-line change to `.github/workflows/ci.yml` was my decision:
  the gate does nothing in CI otherwise.
- **The process edge in a file of its own**: `src/sync/git/command_line.rs` holds `GitCommandLine` (spawn git, feed
  its stdin from a thread) and `GitTransport::new`. Coverage leaves it out, as it leaves out the test files: no unit
  test starts a process, and the git integration tests run it. Everything else in the git transport goes through
  the `Git` trait and is unit-tested with `ScriptedGit` (SDB-15).
- **Two `if let Some(parent)` branches removed** (folder store, git version cache): the folder is now named
  directly, so there's no branch that can never be taken.
- **AGENTS.md** says what coverage counts, what it leaves out, and when a line may stay uncovered.

## Test report

`cargo make dev`: fmt, ast-grep, clippy, 196 unit tests in 895 ms (budget 1,500), integration and doctests in
2,151 ms (budget 10,000), coverage, cargo deny: all pass.

Unit line coverage: **96.75% → 99.21%** (3,153 lines, 25 missed). New tests:

| Test | What it covers |
|---|---|
| `derived_fields_of_every_scalar_type_read_back` | a derived float, string, null and bool read back from the index (a bool as an integer: SQLite) |
| `a_hook_without_a_resolve_leaves_concurrent_writes_to_the_application` | `Hook::resolve`'s default: the writes are reported and nothing is written |
| `an_item_of_a_kind_the_schema_lacks_has_no_derived_fields` | `derived` for an item merged in from another application's kind |
| `a_link_that_doesnt_read_is_left_out` | a table of 7 malformed links (not a map, no rel, rel not text, no target, target not text or not an ID, a container), and attrs that aren't a map |
| `an_item_map_of_the_wrong_shape_is_malformed` | an item root that's a list; an ID or kind that isn't text |
| `an_items_links_are_exported_in_order_separated_by_commas` | export of an item with two links |
| `text_and_lists_are_never_indexed_nor_numbers_searched` | a schema asking to index text and lists and to search numbers: nothing is indexed or searched |
| `a_folder_it_cant_read_fails_the_list` | a file where the items folder goes; a folder where a version file goes |

## The 25 lines left, and why

| Lines | Why no unit test reaches them |
|---|---|
| `store/db.rs` 112, 132, 220; `store/index.rs` 138; `store.rs` 400; `store/sync.rs` 288 | the `?` of a SQLite statement failing inside an open transaction on a good database: only an injected fault reaches it |
| `store/db.rs` 184 | a version blob in the `items` table that doesn't decode: sidedb writes only encoded versions |
| `store.rs` 528 | Loro refusing an insert into a root map of an attached document: it never does |
| `store.rs` 168; `store/sync.rs` 165; `store/index.rs` 115 | an item listed a moment before, in the same connection, that `load` doesn't find: sidedb never deletes an item's row |
| `store/index.rs` 110 | an `items` row whose ID doesn't parse: sidedb writes only IDs |
| `item.rs` 125 | Loro's deep value of a document that isn't a map: it always is |
| `history.rs` 42, 56 | Loro giving no change, or an empty one, for a counter below the oplog's version: it doesn't |
| `store/sync.rs` 245, 261 | an import Loro refuses after `decode_import_blob_meta` accepted the bytes. The fuzz targets (S9) reach these; a crafted blob for a unit test would depend on Loro's internals |
| `store/sync.rs` 344 | a non-map op on the `fields` map root: the root is always a map |
| `sync/folder.rs` 78 | the lock file failing to be created for a reason other than "already exists" (permissions): this needs a file system fault |

## To check

- Is 99% the right floor? It leaves room for 31 lines like the ones above as the code grows.
- Is leaving `command_line.rs` out of the figure acceptable, instead of a fake process runner? A fake would be an
  abstraction only for a test, which AGENTS.md rules out.
