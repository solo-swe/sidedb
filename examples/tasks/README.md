# tasks: a task manager on sidedb

Two examples on one database: `tasks`, a command-line task manager, and `tasks_web`, the same tasks as a web app.
They show what an application brings to sidedb and what sidedb does with it:

| sidedb | In the example |
|---|---|
| **Kinds and fields** (a schema) | `task` and `project`, in `model.rs`'s `schema()`: scalar fields, a text field (a task's description), the fields the index keeps for queries (`project`, `priority`, `due`, `done`) |
| **Links** | a subtask links to its parent with `subtask_of`; a task names its project by ID |
| **A hook** | `Rules` derives each task's open subtasks and a `completed` event; both live in the index, so every replica derives the same |
| **Search** | `find` runs a full-text query (SQLite FTS5) over titles and descriptions |
| **History** | every change is a commit: `history` lists a task's, `undo` and `revert` go back |
| **Sync** | two files merge through a shared folder or a git ref, and report what both sides changed |
| **Migrations** | version 2 of `task` keeps labels in lower case, and a step brings older tasks there |

Each task is a sidedb item (a Loro document), kept in the SQLite file that `--db` names: `tasks.sqlite` in the current
folder by default.

## Try it

From the repository's root:

```sh
examples/tasks/seed.sh                 # tasks.sqlite: 3 projects and 25 tasks, due dates relative to today
```

`seed.sh other.sqlite` writes another file; it refuses to overwrite one. To start again from a fresh database, stop
the web app if it runs, and remove the file with the two SQLite keeps next to it while it's open (git ignores all
three):

```sh
rm -f tasks.sqlite tasks.sqlite-wal tasks.sqlite-shm
```

A short ID (a task ID's last 8 characters) differs in every database, so use the ones your own `list` prints.

### The command line

```console
$ cargo run --example tasks -- list --due today
[ ] 7b011dde  p3  2026-12-13  Answer the support emails  #Work  @email
[ ] a656ec08  p4  2026-12-14  Return the library books
[ ] ec0db561  p2  2026-12-15  Pay the electricity bill  #Home  @bills
[ ] 7747da72  p2  2026-12-16  Call the dentist  @phone
[ ] 594871f3  p2  2026-12-16  Review the pull requests  #Work  @code
[ ] 9c56b4bb  p4  2026-12-16  Buy groceries  #Home  @errand

$ cargo run --example tasks -- find 'report OR invoice'
[x] ff12ec35  p1  2026-12-12  Send the invoice  #Work  @bills
[ ] a7b4c7a4  p1  2026-12-21  Write the quarterly report  #Work  @writing

$ cargo run --example tasks -- projects
Inbox  4
Home  9  #c8553d
Side project  3  #5f8a3a
Work  5  #3d7ea6

$ cargo run --example tasks -- add 'Call the plumber' -p Home -P 1 --due +2 -l errand
added 6c2da252

$ cargo run --example tasks -- complete 6c2da252
completed 6c2da252

$ cargo run --example tasks -- show 6c2da252
Call the plumber  (done)
id        01a27fce-47cb-705c-afd5-952c6c2da252
project   Home
priority  p1
due       2026-12-18
labels    @errand
history   2 commits

$ cargo run --example tasks -- history 6c2da252
2026-12-16 17:02:34  2953416376933742882:8  add  (9 ops)
2026-12-16 17:02:37  11958524213220997175:1  complete  (2 ops)

$ cargo run --example tasks -- log
2026-12-16  6c2da252  Call the plumber
2026-12-16  ff12ec35  Send the invoice
2026-12-16  0cb65ae3  Send the standup notes
2026-12-16  6428ac66  Sell the old bikes

$ cargo run --example tasks -- undo 6c2da252
6c2da252 is back as it was after 2953416376933742882:8
```

`list --due today` includes what is overdue. A commit in `history` is named by the replica that wrote it (each
process on a file is its own) and a counter. `log` lists the `completed` events the hook derived.

`cargo run --example tasks -- help` lists every command: `add`, `list`, `find`, `show`, `update`, `complete`,
`reopen`, `remove`, `restore`, `projects`, `project-add`, `labels`, `history`, `undo`, `revert`, `log` and `sync`;
`help <command>` shows its options. A task is named by its short ID, more of its ID's end, or its whole ID.

### The web app

```sh
cargo run --example tasks_web          # serves tasks.sqlite; --db names another file, --port another port
```

Then open <http://127.0.0.1:8080> in a browser. It listens on `127.0.0.1` only.

The sidebar has search, Inbox (tasks in no project), Today (overdue included), Upcoming by day, the projects and the
labels. The bar at the top adds a task in the view you're in. Anywhere in its text:
- `p1` to `p4` sets the priority;
- `#project` sets the project (`#side_project` for a name with a space);
- `@label` adds a label;
- `today`, `tomorrow` or `2026-12-31` sets the due date.

Clicking a task opens it to edit, with its subtasks; completing or deleting one offers an undo. `q` focuses the bar,
`/` the search, Esc closes the panel.

The page stays current. The server runs sidedb's `Store::watch` on a thread of its own, with a second store on the
file, and the page asks it every 2 seconds what it has seen: a task the CLI adds appears without a reload. With
`--sync-folder <folder>` or `--sync-git <clone>`, that watch also syncs whenever a sync is due, and the line at the
foot of the sidebar says how it goes ("Synced just now", "Changes waiting to sync", "Can't sync: … Changes are kept
here."). Changes another replica pushes appear once the watch pulls them, about a minute later.

```sh
cargo run --example tasks_web -- --sync-folder shared
```

## Two replicas

Two database files are two replicas. Each edits on its own, and `sync` merges them through a git ref or a folder they
share. A git ref keeps the tasks in a repository, away from its branches: `refs/tasks/data` in the clone's `origin`
(`--remote` and `--ref` change them).

Through git, with a bare repository and two clones of it, one per replica:

```console
$ git init --bare shared.git
$ git clone shared.git alice
$ git clone shared.git bob
$ t() { cargo run --quiet --example tasks -- "$@"; }

$ t --db alice.sqlite add 'Plan the trip' -l travel
added 74023e9d
$ t --db alice.sqlite sync --git alice
pulled 0, pushed 1
$ t --db bob.sqlite sync --git bob
pulled 1, pushed 0
$ t --db bob.sqlite list
[ ] 74023e9d  p4              Plan the trip  @travel
```

Now both change the title before they sync, and Bob also sets a due date:

```console
$ t --db alice.sqlite update 74023e9d --title 'Plan the trip to Lisbon'
updated 74023e9d
$ t --db bob.sqlite update 74023e9d --title 'Plan the trip to Porto' --due +7
updated 74023e9d

$ t --db alice.sqlite sync --git alice
pulled 0, pushed 1
$ t --db bob.sqlite sync --git bob
pulled 1, pushed 1
both changed title of 74023e9d: ours "Plan the trip to Porto", theirs "Plan the trip to Lisbon", kept "Plan the trip to Lisbon"
$ t --db alice.sqlite sync --git alice
pulled 1, pushed 0

$ t --db alice.sqlite list
[ ] 74023e9d  p4  2026-12-23  Plan the trip to Lisbon  @travel
$ t --db bob.sqlite list
[ ] 74023e9d  p4  2026-12-23  Plan the trip to Lisbon  @travel
```

The due date only Bob changed merges in. For the title both changed, the merge keeps one value, the same on every
replica, and the sync that saw both writes reports them, so the application can tell its user or apply a rule of its
own (sidedb's `Hook::resolve`). Every replica decides which one by the same rule, from the edits themselves, so in
your run it may be the other title.

Through a folder, the same commands with `--folder`:

```sh
t --db a.sqlite add 'Pay rent'
t --db a.sqlite sync --folder shared       # pushed 1: creates the folder
t --db b.sqlite sync --folder shared       # b has the task
```

### Syncing on its own

With `--sync-folder <folder>` or `--sync-git <clone>`, any command syncs before it exits when a sync is due. A change
it made is pushed at once; otherwise it syncs once a minute. When the remote fails, the change stays in the file and
the command still succeeds, saying so on stderr; it then tries again less often, up to every 15 minutes, until a sync
works. Every process on the file shares that schedule, which is kept in the file: that is `sidedb`'s
`Store::sync_if_due`.

```sh
t --db a.sqlite --sync-folder shared add 'Water the plants'    # pushed
```

## Changing the schema

A kind has a version, and an item records the one it was written at. When the shape of `task` changes, the example
raises `TASK_VERSION` and writes a step in `Rules::migrate` (`model.rs`) that brings a task from the version before.
sidedb runs the steps when a store opens and when a sync brings an older item. It runs a step again on a task an older
build edited later, so a step reads the task as it is and returns `None` once it's in the new shape.

Version 2 is the example: labels are kept in lower case, so `@Bills` and `@bills` are one label. The step lowercases
a task's labels and merges the ones that become the same; a database made by an older build is migrated the first
time this one opens it. `writable_from(0)` lets an older build go on writing tasks at version 2 (what it writes as
typed is lowercased at the next open or merge); without it, an older build may not write a task a newer one
migrated. The test `a_task_an_older_build_wrote_migrates_to_lower_case_labels_and_lists_by_them` in `tests.rs` walks
through it.

## The code

- `examples/tasks/model.rs`: the schema, the hook, the migration step, and every read and write both apps make
- `examples/tasks/main.rs`: the CLI (clap); `tests.rs` runs its commands on a store in memory
- `examples/tasks_web/`: the server (`main.rs`, tiny_http), its JSON API (`api.rs`), the quick-add parser
  (`quick.rs`) and the page (`page.html`, one file, loading nothing from elsewhere)
- `examples/tasks/seed.sh`: the demo database
- `tests/example_tasks.rs` and `tests/example_tasks_web.rs`: both built binaries, run as a user runs them
