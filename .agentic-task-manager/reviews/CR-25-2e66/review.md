+++
id = "01a27fd0-cb6e-7041-a44a-f6eb26e32e66"
number = 25
title = "The tasks README: what the examples show, how to try them, two replicas through git"
status = "open"
tasks = ["SDB-26"]
author = "claude:dfa9ff76"
reviewers = []
created = 2026-12-16T17:05:19Z
updated = 2026-12-16T19:34:42Z
+++

## What changed

SDB-26: `examples/tasks/README.md`, the page you try both apps from before 0.1.

- **What the examples show of sidedb:** a table with kinds and fields, links, the hook, search, history, sync and migrations, each pointing at where the example does it.
- **Try it:**
  1. `seed.sh` makes the demo database.
  2. The CLI: `list --due today`, `find`, `projects`, `add`, `complete`, `show`, `history`, `log` and `undo`, each with its real output.
  3. The web app: `cargo run --example tasks_web`, then <http://127.0.0.1:8080>, with the quick-add words and the keys.
  4. Two replicas through git: a bare repository and two clones, with a concurrent title edit plus a due date on one side, what the sync reports, and both replicas converging. Then the same through a folder, and syncing on its own.
- "Changing the schema" (SDB-31) stays. A last section, "The code", says where each part lives.
- The main `README.md` points to it twice: under *Use*, and in *Read more*.

**A fix the README turned up:** the CLI's sync report printed values in Rust's Debug form (`ours String("Plan the trip to Porto")`), and refusals by variant name (`Corrupt`). Values now read as written (`"Plan the trip to Porto"`, `2`, `["a", 2]`), through a small `shown` function in `examples/tasks/main.rs`. Refusals use their `Display` (`its document is corrupt`), in both the sync and the revert reports.

## Test report

| Check | Result |
|---|---|
| `cargo make dev` | green: unit 321 + 15 + 12 + 11 in 1,411 ms; integration 3,262 ms; coverage 99.16%; deny ok |
| `cargo test --example tasks` | 15 pass: 1 new (`a_value_in_a_report_reads_as_written`, every kind of value), 3 updated for the new wording |

**The README's commands, run by hand** against a fresh `seed.sh` database in my scratchpad. Every output block is pasted from those runs:
- the CLI walk-through, with the IDs as they came;
- the git walk-through: `git init --bare`, two `git clone`s, add, sync and pull, the concurrent edit, three syncs. Both replicas end with the same title and Bob's due date. The bare repository holds `refs/tasks/data` and no branch;
- `sync --folder` on a folder that doesn't exist creates it once there's something to push. With nothing to push it creates nothing, and the README's comment says so;
- `help sync`.

I checked the web app's address and flags against `tasks_web/main.rs`, with default port 8080. I didn't start the server again for this task: SDB-25 drove the page in headless Chrome.

**Findings**
- Fixed: the sync report's Debug output, above.
- Not fixed: `seed.sh` fails with SQLite's "unable to open database file" when the file's folder doesn't exist. The README seeds into the current folder, so trying the examples never meets it. I left it as is; say if you want a clearer message.
