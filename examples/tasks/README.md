# tasks: a task manager on sidedb

A command-line task manager, to show what an application brings to sidedb: its kinds (`task`, `project`), its rules
(a hook that derives a task's open subtasks, and a `completed` event that `log` lists) and its sync. Each task is a sidedb item, indexed in the SQLite file
`--db` names (`tasks.sqlite` by default).

## Try it

From the repository's root:

```sh
examples/tasks/seed.sh            # 3 projects and 25 tasks, due dates relative to today
cargo run --example tasks -- list
cargo run --example tasks -- list --due today
cargo run --example tasks -- find 'report OR invoice'
cargo run --example tasks -- add 'Call the plumber' -p Home -P 1 --due +2 -l errand
cargo run --example tasks -- show <id>
cargo run --example tasks -- complete <id>
cargo run --example tasks -- log
```

`cargo run --example tasks -- help` lists every command: `add`, `list`, `find`, `show`, `update`, `complete`,
`reopen`, `remove`, `restore`, `projects`, `project-add`, `labels`, `history`, `undo`, `revert`, `log` and `sync`.
A task is named by the short ID `list` prints (its ID's last 8 characters), more of its end, or its whole ID.

## Changing the schema

A kind has a version, and an item records the one it was written at. When the shape of `task` changes, the example
raises `TASK_VERSION` and writes a step in `Rules::migrate` (`model.rs`) that brings a task from the version before.
sidedb runs the steps when a store opens and when a sync brings an older item, and runs a step again on a task an older
build edited later, so a step reads the task as it is and returns `None` once it's in the new shape.

Version 2 is the example: labels are kept in lower case, so `@Bills` and `@bills` are one label. The step lowercases
a task's labels and merges the ones that become the same; a database made by an older build is migrated the first
time this one opens it. `writable_from(0)` lets an older build go on writing tasks at version 2 (what it writes as
typed is lowercased at the next open or merge); without it, an older build may not write a task a newer one
migrated. The test `a_task_an_older_build_wrote_migrates_to_lower_case_labels_and_lists_by_them` in `tests.rs` walks
through it.

## The web app

`examples/tasks_web` serves the same database as a page, Sidelist, and a JSON API, on `127.0.0.1` only:

```sh
cargo run --example tasks_web -- --db tasks.sqlite      # then open the address it prints
```

The sidebar has Inbox, Today (overdue included), Upcoming by day, the projects and the labels. The bar at the top adds
a task; anywhere in its text, `p1` to `p4` sets the priority, `#project` the project (`#side_project` for a name with
a space), `@label` a label, and `today`, `tomorrow` or `2026-12-31` the due date. Clicking a task opens it to edit,
with its subtasks. `q` focuses the bar, `/` the search, Esc closes the panel. The CLI may write the file while the
server runs; the page shows it at its next load.

## Two replicas

Two files are two replicas: each edits on its own, and `sync` merges them through a folder they share, or a git ref.

```sh
t() { cargo run --quiet --example tasks -- "$@"; }
t --db a.sqlite add 'Pay rent'
t --db a.sqlite sync --folder shared
t --db b.sqlite sync --folder shared        # b has the task
t --db b.sqlite complete <id>
t --db a.sqlite update <id> --title 'Pay the rent'
t --db b.sqlite sync --folder shared
t --db a.sqlite sync --folder shared        # both edits, merged
```

Through git, `sync --git <clone>` keeps the tasks in the clone's remote at `refs/tasks/data` (`--remote` and `--ref`
change them), away from the branches.

### Syncing on its own

With `--sync-folder <folder>` or `--sync-git <clone>`, any command syncs before it exits when a sync is due: a change it
made is pushed at once, and otherwise it syncs once a minute. When the remote fails, the change stays in the file, the
command still succeeds, and it says so on stderr; it then tries again less often, up to every 15 minutes, until a sync
works. Every process on the file shares that schedule, which is kept in the file: `sidedb`'s `Store::sync_if_due`.

```sh
t --db a.sqlite --sync-folder shared add 'Water the plants'    # pushed
```
