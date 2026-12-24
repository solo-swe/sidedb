# tasks: a task manager on sidedb

Two examples on the same tasks: `tasks`, a command-line task manager, and `tasks_web`, the same tasks as a web app.
They show what an application brings to sidedb and what sidedb does with it:

| sidedb | In the example |
|---|---|
| **Kinds and fields** (a schema) | `task` and `project`, in `model.rs`'s `schema()`: scalar fields, a text field (a task's description), the fields the index keeps for queries (`project`, `priority`, `due`, `done`) |
| **Links** | a subtask links to its parent with `subtask_of`; a task names its project by ID |
| **Derived data** | the schema derives each task's open subtasks and a `completed` event, by CEL expressions sidedb evaluates ([Derived data](#derived-data)); both live in the index, so every replica derives the same, with no code of the application's |
| **Search** | `find` runs a full-text query (SQLite FTS5) over titles and descriptions |
| **History** | every change is a revision: `history` lists a task's, `undo` and `revert` go back |
| **Sync** | sidedb merges the clones through a ref of their remote on its own schedule, and `sync` merges now and reports what both sides changed |
| **Schema versions** | the schema lives in the database, and the app opens it at its own version ([Changing the schema](#changing-the-schema)); labels an older build wrote are read in lower case |

The tasks belong to a git repository: the one the command runs in, or the one `-C` names. sidedb keeps them for the
repository, out of its working tree and out of its commits, and syncs them through a ref of its remote. Each clone
has its own copy, which is what a replica is. Where and how sidedb keeps them is its own business: an application
only names the repository and the database, through sidedb's `Repository` (`model::open`):

```rust
let repository = GitRepository::open(&RepositoryOptions::new(repo))?;
let db = match repository.database(Some(NAME)) {
    Err(Error::DatabaseNotFound(_)) => repository.create(NAME, None)?,
    db => db?,
};
let version = db.schema().update(&schema())?; // nothing new when the database holds it already
let db = db.at_schema(&version)?;              // reads and writes at the app's version, whatever else the database holds
```

## Try it

From sidedb's root, in sidedb's own clone (any git repository will do):

```sh
examples/tasks/seed.sh                   # 3 projects and 25 tasks, due dates relative to today
t() { cargo run --quiet --example tasks -- "$@"; }
sidedb() { cargo run --quiet -p sidedb-cli -- "$@"; }
```

Nothing reaches the clone's working tree or its commits. The tasks do reach its remote: sidedb syncs them through
`origin` on its own, in a ref of its own, so in sidedb's own clone run `sidedb db update --db tasks --sync manual`
first to keep them here until you `sync` (the two replicas below have a remote of their own). A short ID (a task ID's
last 8 characters) differs in every repository, so use the ones your own `list` prints.

To start again, delete the tasks and seed again; a deletion can be undone:

```console
$ sidedb db list
tasks	28 items

$ sidedb db delete --db tasks
deleted: 28 item(s) set aside; db restore brings them back

$ t list --all
no tasks

$ sidedb db list --include-deleted
tasks	deleted	28 items to restore

$ sidedb db restore --db tasks
restored: 28 item(s) back
```

The 28 items are the 25 tasks and the 3 projects: to sidedb, both are items.

A deleted database's items are set aside, never removed: they stay in its history and in what sync shares, so every
replica gets the deletion at its next sync and nothing anyone wrote is lost. That also means `db delete` doesn't purge:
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
history   2 revisions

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

`list --due today` includes what is overdue. A revision in `history` is named by the writer that made it (each run of
a command is its own) and a counter, then by who made it: the clone's git `user.name`, which sidedb records with
every write. `log` lists the `completed` events the schema derived.

`recent` lists the tasks changed latest, 10 at a time, and ends with the command for the next page (`more: recent
--after …`), as `log`, `find` and `history` do. `recent` and `log` read only their page (`db.items().list`,
`db.events().list`, with a limit), however many tasks there are. `find` ranks every match for each page
(`db.items().search`), and `history` loads the task's whole document (`db.items().history`). `undo` asks for the two
latest revisions, and `show` for all of them, to count them.

`t help` lists every command: `add`, `list`, `recent`, `find`, `show`, `update`, `complete`,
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

The page stays current. The server follows the tasks' changes (`Database::changes`, with `follow`) on a thread of its
own, with a second handle on the same tasks, and the page asks it every 2 seconds what it has seen: a task the CLI adds
appears without a reload. sidedb syncs while it waits, whenever a sync is due, and the line at the foot of the sidebar
says how it goes ("Synced just now", "Changes waiting to sync", "Can't sync: … Changes are kept here."). Changes
another clone pushes appear once a sync pulls them, about a minute later.

## Two replicas

Two clones of a repository are two replicas. Each edits on its own, and sidedb merges them through their remote,
`origin`, away from its branches: it keeps the tasks in a ref of its own there, named after the database.
`git config sidedb.tasks.remote <remote>` syncs through another remote.

The app doesn't sync: sidedb does, inside its calls. A write is pushed before the command exits, and a command syncs
first when a sync is due, once a minute, or at once for a clone that has never synced. With a bare repository and two
clones of it, one per person:

```console
$ git init --bare shared.git
$ git clone shared.git alice
$ git clone shared.git bob
$ t() { cargo run --quiet --example tasks -- "$@"; }

$ t -C alice add 'Plan the trip' -l travel
added 62c30fcb
$ t -C bob list
[ ] 62c30fcb  p4              Plan the trip  @travel
```

Now both change the title, and Bob also sets a due date:

```console
$ t -C alice update 62c30fcb --title 'Plan the trip to Lisbon'
updated 62c30fcb
$ t -C bob update 62c30fcb --title 'Plan the trip to Porto' --due +7
updated 62c30fcb

$ t -C alice sync
pulled 1, pushed 0
$ t -C alice show 62c30fcb
Plan the trip to Porto
id        01a28727-dc70-7388-9485-bd2f62c30fcb
project   Inbox
priority  p4
due       2026-12-25
labels    @travel
history   3 revisions
```

Bob's command merged Alice's change before it pushed its own; `sync` brings the merge to Alice now, without waiting
for a sync to be due. The due date only Bob changed merges in. For the title both changed, the merge keeps one value,
the same on every replica, chosen by the same rule from the edits themselves, so in your run it may be the other title.
A `sync` that brings both writes in reports them (`both changed title of 62c30fcb: … and …, kept …`), so the
application can tell its user, or settle them by a rule (a lens's `resolve`). Until someone writes the title again, the
clash stays listed on every replica: `sidedb clash list` shows it with who wrote each title, and `sidedb clash settle`
decides.

### Who changed what

Every write records who made it, the clone's git user, and when. With Alice and Bob as each clone's `user.name`:

```console
$ t -C alice history 62c30fcb
2026-12-18 03:17:46  18282622268859347285:8  Alice  add  (9 ops)
2026-12-18 03:17:57  1879268905865567028:1  Alice  update  (2 ops)
2026-12-18 03:17:57  4633433906811979862:2  Bob  update  (3 ops)

$ sidedb --repo alice item history --db tasks 01a28727-dc70-7388-9485-bd2f62c30fcb
18282622268859347285:8	2026-12-18 03:17:46 UTC	Alice <alice@example.com>	done, labels, priority, title	add
1879268905865567028:1	2026-12-18 03:17:57 UTC	Alice <alice@example.com>	title	update
4633433906811979862:2	2026-12-18 03:17:57 UTC	Bob <bob@example.com>	due, title	update
```

`sidedb item history` adds the fields each change made. `item show --json` carries the first and the latest:
`"created_by":{"name":"Alice","email":"alice@example.com"},"created_at":1797563866224,"last_updated_by":{"name":"Bob","email":"bob@example.com"},"last_updated_at":1797563877387`.
`sidedb db update --db tasks --author-mode name-only` keeps a clone's email out of the shared tasks. A name is what
the writer's git said, not a proof of who it was.

### When the remote fails

The change is kept and the command still succeeds. The next command says so on stderr, `not synced (1 in a row): …;
changes are kept here`, and sidedb tries again less often, up to every 15 minutes, until a sync works. Every process
on the clone's tasks shares that schedule, `t`, `tasks_web` and `sidedb` alike. `sidedb db update --db tasks --sync
manual` leaves the syncing to `sync` alone.

### With no app running

The `sidedb` command syncs the tasks without `t`: `sidedb sync` now, and any other `sidedb` command when a sync is
due, the same schedule:

```console
$ sidedb --repo bob sync
synced tasks: 0 items in, 0 items out
$ sidedb --repo bob sync --db tasks
synced: 0 items in, 0 items out
```

`sidedb` merges the tasks without `t`'s code, and indexes them and derives the open subtasks by the schema the
database holds.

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

KindSchema::new()
    // …
    .derived("open_subtasks", OPEN_SUBTASKS)
    .event("completed", EventRule::new(COMPLETED, "item.fields.completed_at").subject("item.fields.title"))
```

An expression reads `item` (its `id`, `kind`, `deleted` and `fields`) and `neighbors`, the items one link away, each
with the link (`edge.rel`, `edge.from`, `edge.to`). The app reads what sidedb derived from the index:
`item.derived_field("open_subtasks")` on an item it read, `db.events().list(&EventQuery::new().kind("completed"))` for
the events.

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

`sidedb item show --json` and `item list --json` print each item with what the schema derives for it, under
`derived`, with no application running:

```console
$ sidedb item show --db tasks --json 01a28727-dc70-7388-9485-bd2f62c30fcb
{"id":"01a28727-…","kind":"task", … "fields":{"done":false,"due":"2026-12-25", … "title":"Plan the trip to Porto"},"links":[],"derived":{"open_subtasks":0}}
```

It derives them from the tasks themselves, so it shows what a sync just brought in too; `sidedb event list` lists the
events.

`sidedb schema update` adds derived data to the database with no application, in a lens: here, every task's subtasks,
open or not. The lens goes in a JSON file:

```json
{"lens": [{"op": "derive", "kind": "task", "field": "subtasks",
  "expression": "size(neighbors.filter(n, n.edge.rel == 'subtask_of' && n.edge.to == item.id && !n.item.deleted))"}]}
```

```sh
sidedb schema update --db tasks subtasks.json   # prints the new version
```

An expression is checked where it's set, so a mistake is refused before it reaches anyone, and nothing is written.

Every program that opens the tasks at that version derives `subtasks`, on every clone, once a sync shares the
version: `sidedb`, which reads at the database's latest version, or an app whose schema has that lens. This build of
`t` still opens at its own version: an application changes its version only in its code. Other lens operations change
an event (`drop_event`, then `add_event`, in one lens) or stop deriving (`underive`); the
[derived data guide](../../docs/SideDBDerivedDataGuide.md) has them all, with the language, every function with an
example, the results kept, and the limits.

## Changing the schema

The schema lives in the database ([the schema guide](../../docs/SideDBSchemaGuide.md)): `schema()` in `model.rs`
declares its first version, and `model::open` adds it to the database (nothing, when the database holds it already)
and opens the database at it, with `db.at_schema(&version)`. A later build adds a version with a lens, a list of
changes such as `rename_field("task", "due", "deadline")` or `add_field("task", "estimate", FieldType::Scalar, None)`,
from the first version:

```rust
let first = db.schema().update(&model::schema())?;
let version = db.schema().update(&SchemaChange::new(Lens::new().rename_field("task", "due", "deadline")).parent(first))?;
let db = db.at_schema(&version)?;
```

sidedb never rewrites a task for a new version: each build reads every task at its own version, through the lenses,
and writes it at that version, so an older build and a newer one share the tasks and go on writing them.

The same change from the command line, with no application at all: the lens goes in a JSON file, and `sidedb schema
update` adds it to the database.

```console
$ echo '{"lens": [{"op": "rename_field", "kind": "task", "from": "due", "to": "deadline"}]}' > deadline.json
$ sidedb schema update --db tasks deadline.json
40f5a648e01cc2b97224e32ba365fd99
$ sidedb item list --db tasks
01a28727-dc70-7388-9485-bd2f62c30fcb	task	deadline="2026-12-25" done=false labels=["travel"] priority=4 title="Plan the trip to Porto"
$ t list
[ ] 62c30fcb  p4  2026-12-25  Plan the trip to Porto  @travel
```

`sidedb` reads at the database's latest version, so it shows `deadline`. This build of `t` still reads and writes
`due`: it opens the database at its own version, whatever versions others added. A build with that lens opens the
same database at the version `schema update` added (it is the same lens from the same version, so the same version),
and sees `deadline` too.

A rule a lens can't say is the application's to apply when it reads. Earlier builds of the example kept labels as
typed; this one keeps them in lower case, so `@Bills` and `@bills` are one label, and it reads a task's labels that
way, whichever build wrote them. The test `a_task_an_older_build_wrote_reads_with_lower_case_labels_and_lists_by_them`
in `tests.rs` walks through it.

## The code

- `examples/tasks/model.rs`: the schema, its derived data's expressions, opening the tasks, and every read and write
  both apps make
- `examples/tasks/main.rs`: the CLI (clap); `tests.rs` runs its commands on databases in memory
  (`InMemoryRepository`, with a replica for the syncs)
- `examples/tasks_web/`: the server (`main.rs`, tiny_http), its JSON API (`api.rs`), the quick-add parser
  (`quick.rs`), the live view (`watch.rs`) and the page (`page.html`, one file, loading nothing from elsewhere);
  [its README](../tasks_web/README.md)
- `examples/tasks/seed.sh`: the demo tasks
- `tests/example_tasks.rs` and `tests/example_tasks_web.rs`: both built binaries, run as a user runs them, on git
