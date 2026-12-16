+++
id = "01a27c28-8756-73ac-9d95-29a6e128518a"
number = 1
title = "Sprint 0.1: SDB-1 to SDB-11, reviewed after the fact"
status = "approved"
tasks = ["SDB-11"]
author = "claude:dfa9ff76"
reviewers = []
created = 2026-12-16T00:02:40Z
updated = 2026-12-16T04:16:19Z
+++

The whole sprint 0.1 (SDB-1 to SDB-11), reviewed together after the tasks were marked done without a review. Nothing is pushed. A task you send back is reopened and fixed on its own commits. `cargo make check` passes, with 131 unit tests plus the integration tests. CI has never run, because nothing is pushed: macOS and Windows are unverified.

The design (`docs/design.md`) has an **As built** note per task: start there for what each one decided.

## Where to look, task by task

- **SDB-1, the skeleton** (`Cargo.toml`, `deny.toml`, `Makefile.toml`, `.github/workflows/ci.yml`, `rules/`). loro pinned `=1.21.1`, clippy pedantic as errors, the ast-grep naming check, CI on three platforms. Check: the CI workflow, never run yet.
- **SDB-2, items** (`src/item.rs`, `value.rs`, `change.rs`, `schema.rs`). The document layout: an `item` map (id, kind, deleted), `fields`, `links`, and `text:`/`list:`/`counter:` containers. It is the on-disk encoding from 0.1 on, so it's hard to change later.
- **SDB-3, the local store** (`src/store.rs`, `src/store/db.rs`, `tests/crash.rs`). Snapshots plus pending updates, folded every 32. WAL with `synchronous=NORMAL`: a power loss may lose the last commits, but nothing is left half written.
- **SDB-4, the index** (`src/store/index.rs`). FTS5 keeps its own copy of the text, the choice measured. The index is rebuilt when the schema's indexed fields change.
- **SDB-5, sync and the folder transport** (`src/sync.rs`, `src/store/sync.rs`, `src/sync/folder.rs`). Every check before an import: size, header, the item it claims to be, read alone before the merge. One bad item doesn't stop a sync. Concurrent writes are found from both sides' history.
- **SDB-10, the git-ref transport** (`src/sync/git.rs`, 1,000+ lines, the biggest risk). It runs the git CLI with fixed arguments: ls-remote, fetch into `refs/sidedb/<hash>/…` only when the ref moved, one commit per sync, and a push without force as the compare-and-set. Costs are measured in design §3.2. Check: the arguments passed to git, and the retry on Conflict.
- **SDB-6, derived data** (`src/derive.rs`, `src/store/derive.rs`). `Hook::derive` runs in the write's transaction for the changed items and their one-hop neighbors, former link targets included. `Hook::resolve` answers concurrent writes.
- **SDB-7, trimming** (`src/sync/git.rs` replicas file, `src/store/sync.rs`). Each replica's last whole merge is recorded in the ref. Trims are shallow snapshots, only behind every replica seen in 90 days. Edits from before a trim are refused as `TooFarBehind` and stay where they are. Check: the floor computation (`trim_floor`, `lowest`) and adopting an incoming trimmed document.
- **SDB-8, the encoding policy** (`src/encoding.rs`, `tests/encoding_fixtures.rs`, `tests/fixtures/loro-1.21.1/`). Fixtures per pinned Loro. A store or ref written by a later Loro is read and never written.
- **SDB-9, fuzzing** (`fuzz/`). Two targets, 5 minutes each, nothing found. A separate unpublished crate with its own `deny.toml`, which allows libFuzzer's NCSA license.
- **SDB-11, export and 0.1** (`src/history.rs`, `src/export.rs`, `src/main.rs`, the crate docs in `src/lib.rs`, `README.md`). Two additions the design didn't plan: `Store::open_read_only`, which the CLI needs to export without a schema, and timestamps recorded on every write (Loro's, to the second). Version 0.1.0, not published.

## Decisions worth a second look
1. The git transport shells out to `git` instead of using a git library (no new dependency, git's own locking and credentials).
2. A store draws a new Loro peer at every open, never stored.
3. Trimming is done at push time by the replica pushing, not by a separate command.
4. The export JSON is written by hand (no serde). Its format is numbered `sidedb_export: 1`.
5. `cf9a3bb` (the README's atm paragraph removed) is in the range but belongs to no task.
