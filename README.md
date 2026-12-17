# sidedb

**sidedb is a local-first database that lives inside a git repository and stays outside of your working folders.**
Its items are [Loro](https://loro.dev) CRDTs, synced over git refs beside your branches, never in them.

> **0.1, the first release.** Until 1.0 a minor release may change the API; data written by any release stays
> readable by every later one.

sidedb stores **items**: each has an ID, a kind, key/value fields and links to other items. Replicas work offline,
then push, pull and merge through a git ref or a shared folder.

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
- **Sync goes through a transport:** a **git ref** outside `refs/heads/`, so a repository's data travels with it and
  no branch rule or CI run applies, or a folder, for tests and replicas sharing a disk.
- **Every push is a commit holding the whole database,** so the ref's history is the database's: `sidedb log` lists
  it, `sidedb export --at <commit or tag>` reads any point, and `Store::revert_to` sets the data back to one with a
  forward change that syncs like any edit (moving the ref back wouldn't: every replica would merge its newer changes
  over it). One item goes back to any of its own commits, write by write, with `Store::revert_item`.

## Use

```toml
[dependencies]
sidedb = "0.1"
```

```rust
use sidedb::{Change, FieldType, GitTransport, KindSchema, Schema, Store};

let schema = Schema::new().kind(
    "task",
    KindSchema::new().field("title", FieldType::Scalar).field("description", FieldType::Text).search("description"),
);
// The items of this git repository, for the application "myapp": sidedb keeps them, out of the working tree
let mut store = Store::open_in_repository(".", "myapp", schema)?;
let id = store.put(Change::create("task").set("title", "Sign-in page").message("add the sign-in task"))?;
// Syncs the database "myapp" with every clone of the repository, through its remote
let report = store.sync(&mut GitTransport::for_database(".", "myapp")?)?;
```

An application names a repository, never a file. Where sidedb keeps the items, and in what form, is its own business
and changes between releases ([ADR-002](docs/adr/ADR-002-sidedb-keeps-the-store.md)): read them through the
application or `sidedb export`.

The model, the merge, trimming and the encoding caveat are in the [crate's docs](https://docs.rs/sidedb).
A whole application is in [`examples/tasks`](examples/tasks/README.md): a task manager as a CLI and as a
[web app](examples/tasks_web/README.md) on the same tasks, with demo tasks to try, and two clones syncing through git.
The `sidedb` command (`cargo install sidedb-cli`) lists a clone's databases by name (`sidedb listdbs`), deletes and
restores them (`sidedb deletedb tasks`, `sidedb restoredb tasks`: changes like any other, which sync carries
everywhere; [ADR-003](docs/adr/ADR-003-deleting-and-restoring-a-database.md)), changes a database's schema
(`sidedb setschema tasks lens.json`), prints its items as JSON (`sidedb export --json`, with `--derived` what its schema
derives for each), and syncs it (`sidedb sync`) with no application running: every command syncs first when a sync is
due, and in a new clone `sidedb sync` brings the databases its remote shares. A deletion sets items aside and never removes them, so it can be undone; nothing in
sidedb purges data, which only rewriting the git history of every replica and remote could.

## Syncing, and knowing what changed

sidedb syncs on a schedule and tells the application what changed: a write here, one another process made to the
same store, or one a sync pulled. It starts no threads: the application decides which thread waits.

```rust
use sidedb::{GitTransport, Store, SyncPolicy, Update};

let mut store = Store::open_in_repository(".", "myapp", schema)?;
// Every minute, 5 s after a write, backing off while offline: the defaults
store.sync_through(GitTransport::for_database(".", "myapp")?, SyncPolicy::default())?;

// A long-running application (a server, an editor), on a thread of its own: this is the whole loop
store.watch(|update| {
    match update {
        Update::Reset => page.clear(), // first, and if it lost track: every item follows as Show
        Update::Show { item, writable, from_elsewhere, conflicts } => page.put(item, writable, from_elsewhere, conflicts),
        Update::Hide(id) => page.remove(id),
        Update::Status { sync, .. } => page.status(sync), // last sync, offline since, writes not pushed yet
        Update::Notice(notice) => page.banner(&notice.to_string()), // "2 items were changed by a newer version…: update it…"
        _ => {}
    }
})?;
```

- **Items come already read and checked:** every item arrives in the shape this application's version knows, whichever
  version wrote it, and a notice says when a newer one did; a field two replicas wrote differently is in `conflicts`.
- **Writes** go through a second `Store` on the same repository, from the request or UI thread: the watching one sees them.
- **It runs until the store fails** (`Err`), or until a flag given to `store.watching().until(&stop)` is set, from
  any thread, when the application shuts down. `watching()` also takes `kinds([...])`, a `timeout` for each wait (30 s),
  and `from(cursor)`: each `Status` carries the cursor, for an application that keeps it to start where it left off.
- **It's quiet when nothing happens:** another process's write to the store is seen within 100 ms, a sync runs when
  one is due, and a `Status` comes only when the status changed.
- **A short command** (a CLI) calls `store.sync_if_due()?` before it exits: it syncs if one is due, pushing a write
  the command just made, and returns at once.
- **A failed sync isn't an error:** offline or rejected arrives as a `Status`, and the next try backs off.
  `store.sync(&mut transport)` still syncs right now, for a "sync" button.
- **For more control,** `Store::changes(since, timeout)` is what `watch` is built on: it returns the changes after a
  cursor, as soon as there are any (or when syncing starts or stops failing), and at the timeout all the same; the
  loop is the application's.

The web app in [`examples/tasks`](examples/tasks/README.md) runs `watch` on its own thread to keep its page current.

The [design](docs/design.md#35-what-changed-and-when-to-sync) has the details: the cursor, the change log, the
policy and its limits, and the loop `watch` runs, written out.

## Changing the schema

The schema lives in the database ([the schema guide](docs/SideDBSchemaGuide.md)). Its first version
is the kinds an application first opens it with; each later version is a **lens**: a list of changes from the version
before it. Say version 1 of a task manager gives a task one owner, and version 2 lets it have several, and a priority.
Some people upgrade today, some next week.

```rust
use sidedb::{FieldType, Lens, Mapping, Scalar};

let version_2 = version_1().lens(
    Lens::new()
        // One owner becomes a list of them: an owner reads as a list of one, a list as its first owner
        .convert_field("task", "owner", FieldType::List, Mapping::Wrap, Mapping::Head)
        .rename_field("task", "owner", "owners")
        .add_field("task", "priority", FieldType::Scalar, Some(Scalar::Int(4))),
);
let mut store = Store::open_in_repository(".", "myapp", version_2)?;
```

What happens, machine by machine:
- **Alice upgrades her laptop.** Opening the store rewrites nothing: every task reads at version 2 as it is, through
  the lens, and the index answers by version 2's names. Her first write adds version 2 to the database, and her next
  sync shares it.
- **Her desktop still runs version 1.** It reads every task at version 1, those the laptop wrote too, and goes on
  writing them: it sets the owner, the only shape it knows. The laptop reads that owner as the list of one.
- **The laptop adds a second owner;** the desktop reads the first. Each write goes under the version that made it, and
  the reader translates; no write of either is lost, and both machines converge, as any two replicas do.
- **A field one version drops** reads, at an older version, as what it last held, or as the default the drop gives
  for an item written without it: `drop_field("task", "estimate", Some(Scalar::Int(0)))`.

A lens may add, drop and rename kinds and fields, add and drop links, change what is indexed, searched and derived, and
convert a field from one type to another with a mapping each way (a scalar and a list, or a table of values).
It needn't only add: nothing is rewritten, so an older version reads the data as it always did. A lens that doesn't
apply to the version before it is refused when the store opens.

Without an application, `sidedb setschema tasks change.json` adds a version: `{"lens": [{"op": "rename_field",
"kind": "task", "from": "owner", "to": "assignee"}]}`, or `{"kinds": {...}}` for a database with no schema yet.
`Store::set_schema` does the same in a program.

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
use sidedb::{EventQuery, EventRule, FieldType, KindSchema, Query, Schema, Store};

let schema = Schema::new().kind(
    "task",
    KindSchema::new()
        .field("title", FieldType::Scalar)
        .field("done", FieldType::Scalar)
        .field("completed_at", FieldType::Scalar)
        .link("subtask_of", ["task"])
        // A field of the index: the subtasks linking here that aren't done
        .derived_as(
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
let store = Store::open_in_repository(".", "myapp", schema)?;

let open = store.derived(parent)?;                                 // {"open_subtasks": Int(1)}
let finished = store.query(&Query::kind("task").eq("open_subtasks", 0))?;
let timeline = store.events(&EventQuery::new().kind("completed"))?;  // (task, Event { time, subject, … })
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

Without an application, a lens adds one; `sidedb setschema tasks subtasks.json` with:

```json
{"lens": [{"op": "derive", "kind": "task", "field": "subtasks",
  "expression": "size(neighbors.filter(n, n.edge.rel == 'subtask_of' && n.edge.to == item.id && !n.item.deleted))"}]}
```

Changing an expression is `underive`, then `derive` with the new one, in one lens; an event's is `drop_event`, then
`add_event`. What CEL can't say stays the application's: a `Hook` set on the schema derives in Rust, beside the
expressions. The [derived data guide](docs/SideDBDerivedDataGuide.md) has the language, every function with an
example, the results, the limits and recipes; the [task manager](examples/tasks/README.md#derived-data) shows it running, in the app and
from the command line.

## Read more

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
