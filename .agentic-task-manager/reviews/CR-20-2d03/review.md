+++
id = "01a27e24-2f04-73db-80f4-1afe1b722d03"
number = 20
title = "The task manager seed script and its end-to-end test"
status = "approved"
tasks = ["SDB-23"]
author = "claude:dfa9ff76"
reviewers = []
created = 2026-12-16T09:17:10Z
updated = 2026-12-16T09:18:14Z
+++

# SDB-23: the task manager's seed script and its end-to-end test

## What changed
- **`examples/tasks/seed.sh [file]`** (default `tasks.sqlite`) refuses an existing file, builds the example once, and runs the binary. It creates:
  - 3 projects with colors (Home, Work, Side project);
  - 25 tasks across them and the inbox, with priorities 1 to 4, labels, and descriptions on a few;
  - due dates relative to today: 4 overdue, 3 today, 1 tomorrow, the rest up to two weeks out, 5 with none;
  - "Clear out the garage", with 3 subtasks, 1 of them done; 3 tasks completed and 1 removed.

  It ends by printing three commands to try.
- **Relative due dates in the example:** `--due +3` and `--due -2` are days from today, so the script computes no calendar dates and needs no GNU-only `date` flags. The script is POSIX `sh` and was run with dash. clap took `-2` for a flag, so the three `--due` options accept a leading hyphen.
- **`tests/example_tasks.rs`** runs the built example through a whole session in a folder of its own:
  - project-add and add, including a subtask and two refusals (an unknown project, a malformed date);
  - list with each filter: project, inbox, label, priority, overdue, today, upcoming;
  - find (a word, a prefix);
  - show (fields, subtasks, the parent, an unknown ID);
  - update, complete, list --all, log, reopen, remove, restore;
  - projects, labels, history;
  - a sync through a folder: a second database gets every task, then completes one and adds one, and the first database sees both changes.

## Test report

| What | Result |
|---|---|
| `seed.sh` into a new file: the listing, the parent task with its subtasks, projects, labels, log | as listed above |
| `seed.sh` on an existing file | refused, exit 1 |
| The date parser: `+0`, `+3`, `-2`, `-14`, `+99999` accepted; `+`, `-`, `+x`, `++1`, `+-1`, `+1d`, `+100000`, `+ 1` refused | unit, pass |
| clap: `add --due -2`, `list -d -1`, `update --due -3` read as values | unit, pass |
| The end-to-end session and sync | integration, pass in 0.14 s |
| `cargo make dev` | green: 294 unit tests (1.27 s, unchanged), integration 2.8 s, coverage 99.27%, clippy, deny |

## Findings
1. **Integration tests can't depend on an example:** cargo gives tests no path to example binaries, and `cargo test --test example_tasks` doesn't build examples. The test therefore runs `cargo build --example tasks` itself (through `env!("CARGO")`, in its own profile) before it starts. That takes about 0.05 s when the example is already built.
2. **Two behaviors to confirm, both as SDB-22 built them:**
   - `list --due today` includes overdue tasks, as a Today view does;
   - `list --due upcoming` starts from today.

   The test pins both. Say if either should change before you try the example.
3. As the task says, CI doesn't run the script itself. The end-to-end test covers the same commands.
