# sidedb

**sidedb is a local-first database that lives inside a git repository and stays outside of your working folders.**
Its items are [Loro](https://loro.dev) CRDTs, synced over git refs beside your branches, never in them.

> **Before 1.0.** Until 1.0 a minor release may change the API, and data written before it may not be readable by a
> later release: the release notes name each break. From 1.0 on, data written by a release stays readable by every
> later one.

sidedb stores **items**: each has an ID, a kind, key/value fields and links to other items. Replicas work offline,
then push, pull and merge through a git ref.

## Why

An application that keeps its data next to a repository (tasks, reviews, notes) wants it to:
- **travel with the repository** without being in its working tree, its branches, its pull requests or its CI;
- **work offline,** on every machine, and merge when machines meet, with two people's concurrent edits both kept;
- **keep every item's history,** by whom and when, and go back to any earlier state;
- **stay fast as it grows,** without archiving finished items;
- **survive the application changing:** the people sharing the data upgrade on their own schedules, so for days or
  weeks an old version and a new one edit the same items. Neither may erase what the other wrote, and the data has
  to move to the new shape on every machine without anyone coordinating it;
- **derive what it shows from the data,** such as a task's open subtasks or a timeline of what was done when, the
  same on every machine, by rules that travel with the data, so any program reading it derives the same and not only
  the application whose code knows them.

## How

- **Every item is a [Loro](https://loro.dev) document,** a CRDT: its history is kept, and two replicas' changes merge
  without a merge driver, text character by character. A field both sides wrote is reported, so the application's
  rules decide.
- **A write is a set of operations, never a whole record:** set this field, unset that one, add a link, insert text.
  Fields a write doesn't name are left alone, so an older application updating an item keeps every field a newer one
  added, and is refused when it tries to write a field it doesn't know.
- **The schema lives in the database,** synced with it, as a chain of versions: each one after the first is a lens
  from the one before (a field renamed, added, dropped, or converted to another type). An application reads and
  writes at its own version, and every item is translated as it is read, never rewritten, so an old version and a new
  one share the items and both go on writing them ([below](#changing-the-schema)).
- **A local SQLite index** (with FTS5 search) answers lists, filters, link lookups and full-text search without
  loading every item, so 50,000 settled items cost what their index rows cost.
- **Derived data is [CEL](https://cel.dev) in the schema:** a derived field (a task's open subtasks) or an event (a
  task completed, at its time) is an expression over the item and its linked neighbors, which sidedb evaluates after
  every change and merge, in any program that opens the database, and keeps in the index for queries and timelines
  ([below](#derived-data)).
- **Sync goes through a git ref** outside `refs/heads/`, so a repository's data travels with it and no branch rule or
  CI run applies. Sync is sidedb's: it syncs on its own schedule, and the application never does. Where a host takes only
  branches and tags, sidedb uses a branch instead, `sidedb/db/<name>`: it holds the database, so leave it there, and never
  merge it into your code.
- **Every push is a commit holding the whole database,** so the ref's history is the database's: `sidedb log` lists
  it, `--at <sync or tag>` reads any point (`Database::at`), and `Database::revert` sets the data back to one with a
  forward change that syncs like any edit (moving the ref back wouldn't: every replica would merge its newer changes
  over it). One item goes back to any of its own revisions, write by write, with `Items::revert`. Undoing one change
  while keeping the later ones is the application's to build (ADR-007).

## What it promises, and what it can't

Every machine reads and writes its own copy, offline, and syncs when it can. Two machines' changes always merge, and
every copy that has seen the same changes holds the same data, whatever order they came in. That costs what a central
database gives you:
- **Transactions are local.** A write is atomic on its machine; nothing is atomic across machines, and there are no
  locks.
- **Fields merge one by one.** A scalar both sides wrote keeps one value, which the schema's rule or a person settles;
  text, lists, links and counters merge. A rule spanning two fields can break after a merge.
- **Nothing is unique across machines.** Two offline machines can both create `username = ada`.
- **A counter adds every machine's increments.** Use it for facts each machine adds on its own; derive counts of
  items' state instead.
- **Reads are eventually consistent.** You see your own writes at once, and another machine's after both have synced,
  about a minute by default.

[What you get from a local-first database](docs/SideDBConsistencyGuide.md) has each of these in full, how to design for
them, and a table of MySQL and DynamoDB concepts beside sidedb's.

## Use

```toml
[dependencies]
sidedb = "0.9"
```

```rust
use sidedb::{
    Change, FieldType, GitRepository, Kind, KindSchema, Repository, RepositoryOptions, SchemaChange,
};

let schema = SchemaChange::first().kind(
    "task",
    KindSchema::new().field("title", FieldType::Scalar).field("description", FieldType::Text).search("description"),
);
// The databases of this git repository: sidedb keeps them, out of the working tree, and syncs them through its remote
let repo = GitRepository::open(&RepositoryOptions::new("."))?;
let db = repo.create_with("tasks").schema(&schema).build()?; // later: repo.database("tasks")?
let id = db.items().create(
    &Kind::new("task"),
    &Change::new().set("title", "Sign-in page").message("add the sign-in task"),
)?;
```

A repository keeps databases by name, and a database's items, clashes, schema and events are handles of their own:
`db.items()`, `db.clashes()`, `db.schema()`, `db.events()` ([ADR-006](docs/adr/ADR-006-one-shape-for-the-api-and-the-command.md)).
For unit tests, `InMemoryRepository` hands out the same database with nothing on disk.

An application names a repository, never a file. Where sidedb keeps the items, and in what form, is its own business
and changes between releases ([ADR-002](docs/adr/ADR-002-sidedb-keeps-the-store.md)): read them through the API or
the `sidedb` command.

A list comes as a `Page`: as many entries as the query's limit, and where the rest starts
([ADR-009](docs/adr/ADR-009-pagination.md)). Each page costs the same wherever it starts:

```rust
let query = Query::kind("task").order(Order::LastUpdateNewestFirst).limit(50);
let page = db.items().list(&query)?;
// page.entries, and the page after them, when page.next is there: text a "next" link can hold
let next = page.next.map(|next| db.items().list(&query.after(next))).transpose()?;
```

The model, the merge, trimming and the encoding caveat are in the [crate's docs](https://docs.rs/sidedb).
A whole application is in [`examples/tasks`](examples/tasks/README.md): a task manager as a CLI and as a
[web app](examples/tasks_web/README.md) on the same tasks, with demo tasks to try, and two clones syncing through git.

The `sidedb` command (`cargo install sidedb-cli`) is the same tree as the API: a group is a handle, a subcommand its
method ([its README](crates/sidedb-cli/README.md)). It lists a clone's databases (`sidedb db list`), deletes and
restores them (`sidedb db delete`, `sidedb db restore`: changes like any other, which sync carries everywhere;
[ADR-003](docs/adr/ADR-003-deleting-and-restoring-a-database.md)), reads and writes items (`sidedb item list --json`,
`sidedb item create task --set title=…`), changes the schema (`sidedb schema update lens.json`), and syncs
(`sidedb sync`) with no application running: every command syncs first when a sync is due, and in a new clone
`sidedb sync` brings the databases its remote shares. A deletion sets items aside and never removes them, so it can be
undone; nothing in sidedb purges data, which only rewriting the git history of every replica and remote could.

## Updating an item someone else may have changed

An update names the version of the item it was made from: what its writer read, and decided from
([ADR-016](docs/adr/ADR-016-an-update-is-written-on-the-revision-it-read.md)). There are no locks, and nothing is
overwritten unseen.

```rust
let task = db.items().show(&[id])?.next().unwrap()?;
// … a person edits it, and meanwhile another process writes
match db.items().update(id, task.version(), &Change::new().set("owner", "ada")) {
    Ok(version) => { /* written, and merged with what changed since */ }
    Err(Error::Conflict { clashes, .. }) => { /* someone gave the owner another value: read it again, and decide */ }
    Err(other) => return Err(other),
}
```

- **Being late is no failure.** A change of another field, elsewhere in a text or to a list is merged.
- **Only a disagreement is refused:** one field given two values. Then nothing is written.
- **A version is text** (`Display`, `FromStr`), so a web page can keep it in a form and send it back.

## Syncing, and knowing what changed

Sync is sidedb's. Every method syncs first when a sync is due by the database's schedule (every minute, soon after a
write, backing off while offline), so an application needn't, and a short command's write is pushed before it exits.

A batch runs several operations with no sync between them, then syncs once if one is due. It isn't a transaction: each
write is saved by itself.

```rust
let left = db.batch(|db| {
    for task in db.items().show(&ids)? {
        let task = task?;
        db.items().update(task.id(), task.version(), &Change::new().set("status", "done"))?;
    }
    db.items().count(&Query::kind("task").eq("status", "todo"))
})?;
```

To decide yourself when a sync runs, open the database so:

```rust
use sidedb::{SyncControl, SyncOptions};

let db = repo.database_with("tasks").sync(SyncControl::Manual).build()?; // this handle syncs only when asked
db.sync()?;                                                             // if a sync is due
db.sync_with(&SyncOptions::new().now())?;                               // due or not, for a "sync" button
```

A call that syncs waits for the remote, and so does dropping a database with writes not pushed yet. An application that
can't wait, such as a server or an editor, opens the databases it reads and writes as `Manual`, and follows the changes
feed below with a managed one on a thread of its own: that one syncs for all of them.

Other handles and processes sync the same database as before. `db.update(&Settings::new().sync(SyncMode::Manual))` makes
the database itself sync only when asked, for all of them.

What changed, whoever changed it (a write here, one another process made, one a sync pulled), comes from one feed:

```rust
use sidedb::{ChangesQuery, Update};

// A long-running application (a server, an editor), on a thread of its own: this is the whole loop
for update in db.changes(&ChangesQuery::new().follow())? {
    match update? {
        Update::Reset { .. } => page.clear(), // first, and when the feed lost track: every item follows
        Update::Item { item, .. } => page.put(item), // new or changed; a deleted one has its tombstone
        Update::Removed { id, .. } => page.remove(id), // set aside by the database's deletion
        Update::Clashes { item, clashes, .. } => page.flag(item, &clashes), // its unsettled clashes now, or none
        Update::Refused { refused, .. } => page.banner(&refused), // a document a sync didn't take, and why
        Update::SyncFailed { failure, .. } => page.status(&failure), // offline, until a sync succeeds
        Update::SyncRecovered { time, .. } => page.synced_at(time), // back online
        _ => {}
    }
}
```

- **Items come already read and checked:** every item arrives in the shape this application's version knows, whichever
  version wrote it.
- **Each update has a cursor** (`update.cursor()`): an application that keeps the last one starts where it left off
  with `ChangesQuery::new().since(cursor)`.
- **It waits, and syncs while it waits:** with `follow`, the feed waits for each next change, syncing whenever one is
  due; another process's write is seen within 100 ms. `timeout` bounds each wait; without `follow` the feed reads what
  is there and ends. sidedb starts no threads: the caller's thread waits.
- **Two people wrote one field:** the merge keeps one value, and unless a rule in the schema settles it, every replica
  lists the clash with both values and who wrote them (`db.clashes().list(..)`, `sidedb clash list`) until someone
  decides (`db.clashes().settle(&clash.id, value)`) or writes the field again.
- **A failed sync isn't an error:** it arrives as `SyncFailed`, whose `failure.kind` tells being offline from a remote that
  refuses, the next try backs off, and `SyncRecovered` says when one
  works.

When something seems wrong, `sidedb doctor` checks each database, and so does an application:

```rust
let report = repo.check("tasks")?; // its file, documents, index, links, syncing and clashes, as they are
if !report.is_sound() {
    eprintln!("{report}");
}
```

It opens, repairs and syncs nothing, and reads every document, so it isn't for every start.

The web app in [`examples/tasks_web`](examples/tasks_web/README.md) follows the feed on its own thread to keep its page
current. The [design](docs/design.md#35-what-changed-and-when-to-sync) has the details: the cursor, the change log and
the schedule.

## Changing the schema

The schema lives in the database ([the schema guide](docs/SideDBSchemaGuide.md)). Its first version
is the kinds the database is created with; each later version is a **lens**: a list of changes from the version
before it. Say version 1 of a task manager gives a task one owner, and version 2 lets it have several, and a priority.
Some people upgrade today, some next week.

```rust
use sidedb::{FieldType, Lens, Mapping, Scalar, SchemaChange};

let version_2 = SchemaChange::new(
    Lens::new()
        // One owner becomes a list of them: an owner reads as a list of one, a list as its first owner
        .convert_field("task", "owner", FieldType::List, Mapping::Wrap, Mapping::Head)
        .rename_field("task", "owner", "owners")
        .add_field("task", "priority", FieldType::Scalar, Some(Scalar::Int(4))),
);
let v2 = db.schema().update(&version_2)?; // the new head; an older build opens at its own: db.at_schema(&v1)?
```

What happens, machine by machine:
- **Alice upgrades her laptop.** Adding version 2 rewrites nothing: every task reads at version 2 as it is, through
  the lens, and the index answers by version 2's names. Her next sync shares the version.
- **Her desktop still runs version 1.** It reads every task at version 1, those the laptop wrote too, and goes on
  writing them: it sets the owner, the only shape it knows. The laptop reads that owner as the list of one.
- **The laptop adds a second owner;** the desktop reads the first. Each write goes under the version that made it, and
  the reader translates; no write of either is lost, and both machines converge, as any two replicas do.
- **A field one version drops** reads, at an older version, as what it last held, or as the default the drop gives
  for an item written without it: `drop_field("task", "estimate", Some(Scalar::Int(0)))`.

A lens may add, drop and rename kinds and fields, add and drop links, change what is indexed, searched and derived, and
convert a field from one type to another with a mapping each way (a scalar and a list, or a table of values).
It needn't only add: nothing is rewritten, so an older version reads the data as it always did. A lens that doesn't
apply to the version before it is refused when it is set.

Without an application, `sidedb schema update change.json` adds a version: `{"lens": [{"op": "rename_field",
"kind": "task", "from": "owner", "to": "assignee"}]}`, or `{"kinds": {...}}` for a database with no schema yet.

[The schema guide](docs/SideDBSchemaGuide.md) has the rest:
- how to define a schema, and every way to change it, in Rust and in JSON;
- what each reader sees;
- the errors;
- recommendations, and worked examples.

## Derived data

A task manager shows each task's open subtasks, and a timeline of completions. Neither is stored in a task: both
follow from the tasks, so the schema says how, in [CEL](https://cel.dev), and sidedb derives them after every write
and every merge, for each item that changed and the items linked to it.

```rust
use sidedb::{EventQuery, EventRule, FieldType, KindSchema, Query, Repository, SchemaChange};

let schema = SchemaChange::first().kind(
    "task",
    KindSchema::new()
        .field("title", FieldType::Scalar)
        .field("done", FieldType::Scalar)
        .field("completed_at", FieldType::Scalar)
        .link("subtask_of", ["task"])
        // A field of the index: the subtasks linking here that aren't done
        .derived(
            "open_subtasks",
            "size(neighbors.filter(n, n.edge.rel == 'subtask_of' && n.edge.to == item.id \
             && !n.item.deleted && !(has(n.item.fields.done) && n.item.fields.done)))",
        )
        // An event when a task is done, at the time it was, saying which
        .event(
            "completed",
            EventRule::new("has(item.fields.done) && item.fields.done", "item.fields.completed_at")
                .subject("item.fields.title"),
        ),
);
let db = repo.create_with("tasks").schema(&schema).build()?;

let open = parent.derived_field("open_subtasks");                       // Some(Int(1)), on an item read
let finished = db.items().list(&Query::kind("task").eq("open_subtasks", 0))?;
let timeline = db.events().list(&EventQuery::new().kind("completed"))?; // (task, Event { time, subject, … })
```

- **What an expression reads:** `item` (its `id`, `kind`, `deleted` and `fields`, by the schema's names) and
  `neighbors`, the items one link away either way, each with its link (`edge.rel`, `edge.from`, `edge.to`).
- **What it gives:** a field keeps a boolean, a number or a string; anything else, or an error, leaves the field out.
  An event is derived when `when` is true, at `time`, an integer.
- **The same everywhere:** expressions have no clock, no randomness and no I/O, and they're synced with the schema,
  so every replica, every rebuild of the index, and every program at that version derives the same.
- **Checked where they're set:** an expression that doesn't compile, reads a name that isn't `item`, `neighbors` or
  CEL's, or passes a limit (its size, its nesting, its running time) is refused when the schema is set
  (`Error::ExpressionRefused`, or `LensRefused` in a lens), before it reaches anyone.

Without an application, a lens adds one; `sidedb schema update subtasks.json` with:

```json
{"lens": [{"op": "derive", "kind": "task", "field": "subtasks",
  "expression": "size(neighbors.filter(n, n.edge.rel == 'subtask_of' && n.edge.to == item.id && !n.item.deleted))"}]}
```

Changing an expression is `underive`, then `derive` with the new one, in one lens; an event's is `drop_event`, then
`add_event`. Derived values travel in each item's JSON, under `"derived"` (`sidedb item show --json`). The
[derived data guide](docs/SideDBDerivedDataGuide.md) has the language, every function with an
example, the results, the limits and recipes; the [task manager](examples/tasks/README.md#derived-data) shows it running, in the app and
from the command line.

## Read more

- [What you get from a local-first database](docs/SideDBConsistencyGuide.md), for those who know MySQL or DynamoDB:
  merges, local transactions, uniqueness, counting, eventual consistency, and a table of concepts side by side.
- [The schema guide](docs/SideDBSchemaGuide.md): defining a schema, and changing it.
- [The derived data guide](docs/SideDBDerivedDataGuide.md): derived fields and events, and the CEL they're written
  in, every function with an example.
- [The design](docs/design.md), for those working on sidedb: the data model, sync, storage, security, and the plan
  (S1 to S11).
- [The task manager example](examples/tasks/README.md): how to try it, and what each part of sidedb does in it.
- [The spike](https://github.com/solo-swe/agentic-task-manager/blob/main/docs/item-store-spike.md) that proved Loro
  carries it: merges, concurrent writes found, trimming, and 10,000 items written in under a quarter of a second.

## License

[Apache-2.0](LICENSE).
