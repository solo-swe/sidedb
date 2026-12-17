# tasks: a task manager on sidedb

Two examples on the same tasks: `tasks`, a command-line task manager, and `tasks_web`, the same tasks as a web app.
They show what an application brings to sidedb and what sidedb does with it:

| sidedb | In the example |
|---|---|
| **Kinds and fields** (a schema) | `task` and `project`, in `model.rs`'s `schema()`: scalar fields, a text field (a task's description), the fields the index keeps for queries (`project`, `priority`, `due`, `done`) |
| **Links** | a subtask links to its parent with `subtask_of`; a task names its project by ID |
| **Derived data** | the schema derives each task's open subtasks and a `completed` event, by CEL expressions sidedb evaluates ([Derived data](#derived-data)); both live in the index, so every replica derives the same, with no code of the application's |
| **Search** | `find` runs a full-text query (SQLite FTS5) over titles and descriptions |
| **History** | every change is a commit: `history` lists a task's, `undo` and `revert` go back |
| **Sync** | two clones merge through a ref of their remote (or a shared folder), and report what both sides changed |
| **Schema versions** | the schema lives in the database and changes by lenses ([Changing the schema](#changing-the-schema)); labels an older build wrote are read in lower case |

The tasks belong to a git repository: the one the command runs in, or the one `-C` names. sidedb keeps them for the
repository, out of its working tree and out of its commits, and syncs them through a ref of its remote. Each clone
has its own copy, which is what a replica is. Where and how sidedb keeps them is its own business: an application
only names the repository.

## Try it

From sidedb's root, in sidedb's own clone (any git repository will do):

```sh
examples/tasks/seed.sh                   # 3 projects and 25 tasks, due dates relative to today
t() { cargo run --quiet --example tasks -- "$@"; }
sidedb() { cargo run --quiet -p sidedb-cli -- "$@"; }
```

Nothing reaches the clone's working tree, its commits or its remote: the tasks stay in this clone until you `sync`
(skip `sync` here, or it pushes them to sidedb's `origin`; the two replicas below have a remote of their own). A short
ID (a task ID's last 8 characters) differs in every repository, so use the ones your own `list` prints.

To start again, delete the tasks and seed again; a deletion can be undone:

```console
$ sidedb listdbs
tasks	28 items

$ sidedb deletedb tasks
deleted tasks: 28 items set aside; `sidedb restoredb tasks` brings them back

$ t list --all
no tasks

$ sidedb listdbs --include-deleted
tasks	deleted	28 items to restore

$ sidedb restoredb tasks
restored tasks: 28 items back
```

The 28 items are the 25 tasks and the 3 projects: to sidedb, both are items.

A deleted database's items are set aside, never removed: they stay in its history and in what sync shares, so every
replica gets the deletion at its next sync and nothing anyone wrote is lost. That also means `deletedb` doesn't purge:
data that went into sidedb can't be erased with its commands, only by rewriting the git history of every replica and
remote.

### The command line

```console
$ t list --due today
[ ] 7b011dde  p3  2026-12-13  Answer the support emails  #Work  @email
[ ] a656ec08  p4  2026-12-14  Return the library books
[ ] ec0db561  p2  2026-12-15  Pay the electricity bill  #Home  @bills
[ ] 7747da72  p2  2026-12-16  Call the dentist  @phone
[ ] 594871f3  p2  2026-12-16  Review the pull requests  #Work  @code
[ ] 9c56b4bb  p4  2026-12-16  Buy groceries  #Home  @errand

$ t find 'report OR invoice'
[x] ff12ec35  p1  2026-12-12  Send the invoice  #Work  @bills
[ ] a7b4c7a4  p1  2026-12-21  Write the quarterly report  #Work  @writing

$ t projects
Inbox  4
Home  9  #c8553d
Side project  3  #5f8a3a
Work  5  #3d7ea6

$ t add 'Call the plumber' -p Home -P 1 --due +2 -l errand
added 6c2da252

$ t complete 6c2da252
completed 6c2da252

$ t show 6c2da252
Call the plumber  (done)
id        01a27fce-47cb-705c-afd5-952c6c2da252
project   Home
priority  p1
due       2026-12-18
labels    @errand
history   2 commits

$ t history 6c2da252
2026-12-16 17:02:34  2953416376933742882:8  Ada  add  (9 ops)
2026-12-16 17:02:37  11958524213220997175:1  Ada  complete  (2 ops)

$ t log
2026-12-16  6c2da252  Call the plumber
2026-12-16  ff12ec35  Send the invoice
2026-12-16  0cb65ae3  Send the standup notes
2026-12-16  6428ac66  Sell the old bikes

$ t undo 6c2da252
6c2da252 is back as it was after 2953416376933742882:8
```

`list --due today` includes what is overdue. A commit in `history` is named by the writer that made it (each run of
a command is its own) and a counter, then by who made it: the clone's git `user.name`, which sidedb records with
every write. `log` lists the `completed` events the schema derived.

`t help` lists every command: `add`, `list`, `find`, `show`, `update`, `complete`,
`reopen`, `remove`, `restore`, `projects`, `project-add`, `labels`, `history`, `undo`, `revert`, `log` and `sync`;
`help <command>` shows its options. A task is named by its short ID, more of its ID's end, or its whole ID.

### The web app

```sh
cargo run --example tasks_web                       # --port changes the port, -C another repository
```

Then open <http://127.0.0.1:8080> in a browser. It listens on `127.0.0.1` only. Its own
[README](../tasks_web/README.md) has its options, its JSON API and its code.

The sidebar has search, Inbox (tasks in no project), Today (overdue included), Upcoming by day, the projects and the
labels. The bar at the top adds a task in the view you're in. Anywhere in its text:
- `p1` to `p4` sets the priority;
- `#project` sets the project (`#side_project` for a name with a space);
- `@label` adds a label;
- `today`, `tomorrow` or `2026-12-31` sets the due date.

Clicking a task opens it to edit, with its subtasks; completing or deleting one offers an undo. `q` focuses the bar,
`/` the search, Esc closes the panel.

The page stays current. The server runs sidedb's `Store::watch` on a thread of its own, with a second store on the
same tasks, and the page asks it every 2 seconds what it has seen: a task the CLI adds appears without a reload. With
`--sync` (the repository's `origin`) or `--sync-folder <folder>`, that watch also syncs whenever a sync is due, and
the line at the foot of the sidebar says how it goes ("Synced just now", "Changes waiting to sync", "Can't sync: …
Changes are kept here."). Changes another clone pushes appear once the watch pulls them, about a minute later.

## Two replicas

Two clones of a repository are two replicas. Each edits on its own, and `sync` merges them through their remote,
`origin`, away from its branches: sidedb keeps the tasks in a ref of its own there, named after the database.
`git config sidedb.tasks.remote <remote>` syncs through another remote.

With a bare repository and two clones of it, one per person:

```console
$ git init --bare shared.git
$ git clone shared.git alice
$ git clone shared.git bob
$ t() { cargo run --quiet --example tasks -- "$@"; }

$ t -C alice add 'Plan the trip' -l travel
added 533428e3
$ t -C alice sync
pulled 0, pushed 1
$ t -C bob sync
pulled 1, pushed 0
$ t -C bob list
[ ] 533428e3  p4              Plan the trip  @travel
```

Now both change the title before they sync, and Bob also sets a due date:

```console
$ t -C alice update 533428e3 --title 'Plan the trip to Lisbon'
updated 533428e3
$ t -C bob update 533428e3 --title 'Plan the trip to Porto' --due +7
updated 533428e3

$ t -C alice sync
pulled 0, pushed 1
$ t -C bob sync
pulled 1, pushed 1
both changed title of 533428e3: ours "Plan the trip to Porto", theirs "Plan the trip to Lisbon", kept "Plan the trip to Lisbon"
$ t -C alice sync
pulled 1, pushed 0

$ t -C alice list
[ ] 533428e3  p4  2026-12-23  Plan the trip to Lisbon  @travel
$ t -C bob list
[ ] 533428e3  p4  2026-12-23  Plan the trip to Lisbon  @travel
```

The due date only Bob changed merges in. For the title both changed, the merge keeps one value, the same on every
replica, and the sync that saw both writes reports them, so the application can tell its user or apply a rule of its
own (sidedb's `Hook::resolve`). Every replica decides which one by the same rule, from the edits themselves, so in
your run it may be the other title.

### Who changed what

Every write records who made it, the clone's git user, and when. With Alice and Bob as each clone's `user.name`, and
Bob keeping his email out of the shared tasks (`git config sidedb.tasks.author name-only` in his clone):

```console
$ t -C alice add 'Plan the trip' -l travel
added bb2fbbb5
$ t -C alice sync
pulled 0, pushed 1
$ t -C bob sync
pulled 1, pushed 0
$ t -C bob update bb2fbbb5 --due +7
updated bb2fbbb5
$ t -C bob complete bb2fbbb5
completed bb2fbbb5
$ t -C bob sync
pulled 0, pushed 1
$ t -C alice sync
pulled 1, pushed 0

$ t -C alice history bb2fbbb5
2026-12-17 03:51:05  13629670191379645867:8  Alice  add  (9 ops)
2026-12-17 03:51:06  2305791912648296363:1  Bob  update  (2 ops)
2026-12-17 03:51:07  15830483721597399322:2  Bob  complete  (3 ops)

$ sidedb -C alice history 01a28220-0102-721d-861a-24cdbb2fbbb5
2026-12-17 03:51:05 UTC	Alice <alice@example.com>	done, labels, priority, title	add
2026-12-17 03:51:06 UTC	Bob	due	update
2026-12-17 03:51:07 UTC	Bob	completed_at, done	complete
```

`sidedb history` adds the fields each change made. The export carries the first and the latest:
`"created_by":{"name":"Alice","email":"alice@example.com"},"created_at":1797479465218,"last_updated_by":{"name":"Bob","email":null},"last_updated_at":1797479467310`.
A name is what the writer's git said, not a proof of who it was.

Without a shared remote, `sync --folder` merges through a folder both reach instead:

```sh
t -C a add 'Pay rent'
t -C a sync --folder shared       # pushed 1: creates the folder
t -C b sync --folder shared       # b has the task
```

### Syncing on its own

With `--sync` (or `--sync-folder <folder>`), any command syncs before it exits when a sync is due. A change it made
is pushed at once; otherwise it syncs once a minute. When the remote fails, the change is kept and the command still
succeeds, saying so on stderr; it then tries again less often, up to every 15 minutes, until a sync works. Every
process on the clone's tasks shares that schedule: that is `sidedb`'s `Store::sync_if_due`.

```sh
t -C alice --sync add 'Water the plants'    # pushed
```

### With no app running

The `sidedb` command syncs the tasks without `t`: `sidedb sync` now, and any other `sidedb` command when a sync is
due, the same schedule. A clone that has never seen the tasks gets them from `sidedb sync`:

```console
$ t -C alice add 'Move house'
added 0e38864d
$ sidedb -C alice listdbs          # due: never synced, so it pushes
tasks	1 item
$ sidedb -C bob sync               # every database the clone holds or its remote shares
synced tasks: 1 item in, 0 items out
$ t -C bob list
[ ] 0e38864d  p4              Move house

$ t -C bob add 'Book the van' --parent 0e38864d
added 7e9ac430
$ sidedb -C bob listdbs            # a change no sync pushed is due at once
tasks	2 items
$ sidedb -C alice sync tasks
synced tasks: 1 item in, 0 items out
$ t -C alice show 0e38864d
Move house
…
subtasks, 1 open:
  [ ] 7e9ac430  p4              Book the van
```

`sidedb` merges the tasks without `t`'s code; `t` indexes them and derives the open subtasks when it next runs.
`git config sidedb.tasks.sync manual` leaves the syncing to `sidedb sync` alone.

## Derived data

A task's open subtasks and its `completed` events aren't stored in any task: sidedb derives them from the tasks, after
every write and every sync, by two [CEL](https://cel.dev) expressions in the schema (`model.rs`):

```rust
/// How many of a task's subtasks are open: those linking to it with `subtask_of`, neither done nor removed.
pub const OPEN_SUBTASKS: &str = "size(neighbors.filter(n, n.edge.rel == 'subtask_of' && n.edge.to == item.id \
    && !n.item.deleted && !(has(n.item.fields.done) && n.item.fields.done)))";

/// When a task is done: then it has a `completed` event, at its `completed_at`.
pub const COMPLETED: &str =
    "!item.deleted && has(item.fields.done) && item.fields.done && has(item.fields.completed_at)";

Lens::new()
    .underive(TASK, "open_subtasks")
    .derive_as(TASK, "open_subtasks", OPEN_SUBTASKS)
    .add_event(TASK, "completed", EventRule::new(COMPLETED, "item.fields.completed_at").subject("item.fields.title"))
```

An expression reads `item` (its `id`, `kind`, `deleted` and `fields`) and `neighbors`, the items one link away, each
with the link (`edge.rel`, `edge.from`, `edge.to`). The app reads what sidedb derived from the index:
`store.derived(id)` for a task's fields, `store.events(&EventQuery::new().kind("completed"))` for the events.

### In the app

```console
$ t add 'Move house'
added 219faa68
$ t add 'Book the van' --parent 219faa68
added 85f57ae7
$ t add 'Pack the books' --parent 219faa68
added 2f1a99c2

$ t show 219faa68
Move house
…
subtasks, 2 open:
  [ ] 85f57ae7  p4              Book the van
  [ ] 2f1a99c2  p4              Pack the books

$ t complete 85f57ae7
completed 85f57ae7
$ t show 219faa68
…
subtasks, 1 open:
  [x] 85f57ae7  p4              Book the van
  [ ] 2f1a99c2  p4              Pack the books

$ t log
2026-12-17  85f57ae7  Book the van
```

Completing the subtask changed only the subtask: sidedb derived its parent again because the two are linked, and the
completion became an event. The web app shows the same count beside a task ("1 subtask open") and in its panel
("Subtasks · 1 of 2 open"). A sync derives again whatever it brought, so another clone shows the same.

### From the command line

`sidedb export --json --derived` prints each task with what the schema derives for it, under `derived`, with no
application running. After `t complete` on the first of two subtasks of "Move house", the parent and that subtask
(their lines cut short here):

```console
$ sidedb export --json --derived 01a281c5-f85a-7655-960f-babe12e503bb 01a281c6-0a64-70ab-8ff2-b794bc97fa43
{"sidedb_export":1,"items":[
{"id":"01a281c5-…","kind":"task", … "title":"Move house"}, … "derived":{"fields":{"open_subtasks":1},"events":[]}},
{"id":"01a281c6-…","kind":"task", … "title":"Book the van"}, … "derived":{"fields":{"open_subtasks":0},"events":[{"event":"completed","time":1797473573072,"subject":"Book the van","group":null,"actor":null}]}}
]}
```

It derives them from the tasks themselves, so it shows what a sync just brought in too. What an application derives
with its own code (its `Hook`) isn't there; `t` derives nothing that way.

`sidedb setschema` adds derived data to the database with no application, in a lens: here, every task's subtasks,
open or not. The lens goes in a JSON file:

```json
{"lens": [{"op": "derive", "kind": "task", "field": "subtasks",
  "expression": "size(neighbors.filter(n, n.edge.rel == 'subtask_of' && n.edge.to == item.id && !n.item.deleted))"}]}
```

```console
$ sidedb setschema tasks subtasks.json
set the schema of tasks: version 52f9ffee…, shared by its next sync
```

An expression is checked where it's set, so a mistake is refused before it reaches anyone, and nothing is written:

```console
$ sidedb setschema tasks bad.json      # "expression": "size(subtasks)"
Error: changing the schema of tasks: schema version 045f1b1d…: the lens's operation 0 is refused: subtasks: subtasks isn't known: an expression reads item and neighbors, with CEL's standard functions
```

Every program that opens the tasks at that version derives `subtasks`, on every clone, once a sync shares the
version: a program with that lens in its schema, or one opening at the database's own version
(`Schema::stored()`). This build of `t` still derives version 2's data: an application changes its version only in its
code. Other lens operations change an event (`drop_event`, then `add_event`, in one lens) or stop deriving
(`underive`); the [derived data guide](../../docs/SideDBDerivedDataGuide.md) has them all, with the language, every
function with an example, the results kept, and the limits.

## Changing the schema

The schema lives in the database ([the schema guide](../../docs/SideDBSchemaGuide.md)): `schema()`
in `model.rs` declares its first version and a lens for each version since, and a later build adds a version with
another lens, a list of changes such as `rename_field("task", "due", "deadline")` or
`add_field("task", "estimate", FieldType::Scalar, None)`.

Version 2 is one already. Version 1 left the derived data to a hook in the example's code, so only the example could
derive it; version 2's lens puts it in the schema, as expressions ([Derived data](#derived-data)). A later build adds
its lens the same way:

```rust
model::schema().lens(Lens::new().rename_field("task", "due", "deadline"))
```

sidedb never rewrites a task for a new version: each build reads every task at its own version, through the lenses,
and writes it at that version, so an older build and a newer one share the tasks and go on writing them.

The same change from the command line, with no application at all: the lens goes in a JSON file, and `sidedb
setschema` adds it to the database by its name, `tasks`.

```sh
echo '{"lens": [{"op": "rename_field", "kind": "task", "from": "due", "to": "deadline"}]}' > deadline.json
sidedb setschema tasks deadline.json  # set the schema of tasks: version f56d861f…, shared by its next sync
sidedb export --json                  # … "fields":{"deadline":"2026-12-31", … "title":"Pay rent"} …
t list                                # [ ] 218a8129  p4  2026-12-31  Pay rent
```

`sidedb` reads at the database's latest version, so it shows `deadline`. This build of `t` still reads and writes
`due`: its schema is version 2, and an application changes its own version only in its code, with the `.lens(...)`
above. A build with that lens opens the same database at the version `setschema` added (it is the same lens, so the
same version), and sees `deadline` too.

A rule a lens can't say is the application's to apply when it reads. Earlier builds of the example kept labels as
typed; this one keeps them in lower case, so `@Bills` and `@bills` are one label, and it reads a task's labels that
way, whichever build wrote them. The test `a_task_an_older_build_wrote_reads_with_lower_case_labels_and_lists_by_them`
in `tests.rs` walks through it.

## The code

- `examples/tasks/model.rs`: the schema, its derived data's expressions, and every read and write both apps make
- `examples/tasks/main.rs`: the CLI (clap); `tests.rs` runs its commands on a store in memory
- `examples/tasks_web/`: the server (`main.rs`, tiny_http), its JSON API (`api.rs`), the quick-add parser
  (`quick.rs`) and the page (`page.html`, one file, loading nothing from elsewhere); [its README](../tasks_web/README.md)
- `examples/tasks/seed.sh`: the demo tasks
- `tests/example_tasks.rs` and `tests/example_tasks_web.rs`: both built binaries, run as a user runs them
