+++
id = "01a27d3e-9931-74b4-951c-67a4d86d20f0"
number = 11
title = "Example: the task manager model and CLI"
status = "approved"
tasks = ["SDB-22"]
author = "claude:dfa9ff76"
reviewers = []
created = 2026-12-16T05:06:24Z
updated = 2026-12-16T09:12:55Z
+++

## What changed
A task manager on sidedb, as a Cargo example of the lib: `cargo run --example tasks -- <command>`.

- `examples/tasks/model.rs` holds the data, shared with the web example (SDB-24). Two kinds:
  - `task`: title (searched), description (text, searched), project, priority 1 to 4, due `YYYY-MM-DD` and done (all indexed), completed_at, labels;
  - `project`: name and color.
  - A subtask links to its parent with `subtask_of`.
  - A hook derives `open_subtasks` and a `completed` event, which drives `log`.
- `examples/tasks/main.rs` is the clap CLI. Its commands:
  - add, list (`--project`, `--inbox`, `--label`, `-P`, `--due today|overdue|upcoming|DATE`, `--all`), find, show, update, complete, reopen;
  - remove and restore (a tombstone, so a removal merges like any other edit);
  - projects, project-add, labels, history, log;
  - sync (`--git <clone> [--remote] [--ref refs/tasks/data]` or `--folder`).
  - `--db` defaults to `tasks.sqlite`.
  - A task is named by its full ID or by its "short ID", the last 8 or more hex digits (the random part; the first digits are the creation time, so they are shared by tasks made close together).
- Dev-deps: `clap` and `anyhow`, both approved in CR-1. Examples are already left out of the package (`include`).
- `cargo make unit` now runs `--examples` too, and `build-tests` builds them first.

## Choices worth a look
- **Labels are one scalar holding a list**, not a sidedb List field. A List can only be appended to, and `update --remove-label` must be able to take a label off. The cost: two replicas that both change labels keep one side's list, and sync reports that as a concurrent write.
- **`Edit<T>` (Keep, Set, Clear)** replaces `Option<Option<T>>` for the update's project and due date (clippy pedantic).
- **History:** Loro folds a peer's consecutive commits that carry the same message, so two updates in a row can show as one commit.

## Test report
- `cargo test --example tasks`: 11 tests, store in memory, about 0.02 s.
  - Dates: round trip; leap years; before 1970; refused inputs (a table of 10).
  - Short IDs: unique, ambiguous, unknown, too short, full ID, case and spaces.
  - Hook: open subtasks go down on complete and remove, back up on restore and reopen; the completion event comes and goes; a project derives nothing.
  - Lists: each filter (project, inbox, label, priority, overdue, by today, on a date, upcoming, done); sort by due date, then priority, then creation.
  - Labels are cleaned (no `@`, no blanks, no duplicates); label and project counts.
  - Update: writes only what it names; Clear unsets the project and the due date.
  - Refusals: priority out of range, blank title, missing parent, missing task for complete/reopen/remove/restore, duplicate or blank project, unknown project, bad FTS query.
  - Every command run through clap on a store; output lines checked.
  - Two stores sync through a folder; a title both changed is reported.
  - Sync report lines for refused and deferred items; commit line format.
  - Argument parsing: defaults, and 7 wrong argument sets refused.
- `cargo make dev`: fmt, ast-grep, clippy (pedantic), unit 898 ms (216 lib + 11 example + 7 CLI), integration 2253 ms, coverage 99.25% (lib only, unchanged), deny ok.
- Not done here: the built binary run end to end on a real file and real git. That is SDB-23 (`tests/example_tasks.rs`, with the seed script).
