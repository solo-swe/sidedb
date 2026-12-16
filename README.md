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
  to move to the new shape on every machine without anyone coordinating it.

## How

- **Every item is a [Loro](https://loro.dev) document,** a CRDT: its history is kept, and two replicas' changes merge
  without a merge driver, text character by character. A field both sides wrote is reported, so the application's
  rules decide.
- **A write is a set of operations, never a whole record:** set this field, unset that one, add a link, insert text.
  Fields a write doesn't name are left alone, so an older application updating an item keeps every field a newer one
  added, and is refused when it tries to write a field it doesn't know.
- **Each kind has a version,** recorded in every item and every commit. The application's `migrate` hook moves an
  item to the new shape when a store opens and when a sync brings an older item, and again when an older replica's
  edit arrives after the item was migrated, so that edit isn't lost. An item newer than the application is read but
  not written, unless the newer version declares the older one may still write it ([below](#changing-the-schema)).
- **A local SQLite index** (with FTS5 search) answers lists, filters, link lookups and full-text search without
  loading every item, so 50,000 settled items cost what their index rows cost. Derived data comes from the
  application's own rules, after every change and merge.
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
let report = store.sync(&mut GitTransport::new(".", "origin", "refs/sidedb/items")?)?;
```

An application names a repository, never a file. Where sidedb keeps the items, and in what form, is its own business
and changes between releases ([ADR-002](docs/adr/ADR-002-sidedb-keeps-the-store.md)): read them through the
application or `sidedb export`.

The model, the merge, trimming and the encoding caveat are in the [crate's docs](https://docs.rs/sidedb).
A whole application is in [`examples/tasks`](examples/tasks/README.md): a task manager as a CLI and as a web app on
the same tasks, with demo tasks to try, and two clones syncing through git.
The `sidedb` command (`cargo install sidedb-cli`) lists a clone's databases by name (`sidedb listdbs`), deletes and
restores them (`sidedb deletedb tasks`, `sidedb restoredb tasks`: changes like any other, which sync carries
everywhere; [ADR-003](docs/adr/ADR-003-deleting-and-restoring-a-database.md)), and prints the items a sync shared as
JSON (`sidedb export --json`). A deletion sets items aside and never removes them, so it can be undone; nothing in
sidedb purges data, which only rewriting the git history of every replica and remote could.

## Syncing, and knowing what changed

sidedb syncs on a schedule and tells the application what changed: a write here, one another process made to the
same store, or one a sync pulled. It starts no threads: the application decides which thread waits.

```rust
use sidedb::{GitTransport, Store, SyncPolicy, Update};

let mut store = Store::open_in_repository(".", "myapp", schema)?;
// Every minute, 5 s after a write, backing off while offline: the defaults
store.sync_through(GitTransport::new(".", "origin", "refs/sidedb/items")?, SyncPolicy::default())?;

// A long-running application (a server, an editor), on a thread of its own: this is the whole loop
store.watch(|update| {
    match update {
        Update::Reset => page.clear(), // first, and if it lost track: every item follows as Show
        Update::Show { item, writable, from_elsewhere, conflicts } => page.put(item, writable, from_elsewhere, conflicts),
        Update::Hide(id) => page.remove(id),
        Update::Status { sync, .. } => page.status(sync), // last sync, offline since, writes not pushed yet
        Update::Notice(notice) => page.banner(&notice.to_string()), // "2 items were changed by a newer version…"
        _ => {}
    }
})?;
```

- **Items come already read and checked:** a migrated item arrives in the shape this application knows; an item a
  newer version wrote arrives with `writable: false`; a field two replicas wrote differently is in `conflicts`.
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

Say version 1 of a task manager keeps a task's project as a field holding the project's ID, and version 2 makes it a
link, so a project's tasks are one lookup. Some people upgrade today, some next week.

**Version 2, the expand step:** it adds the link and keeps the old field in step with it, so version 1 can go on
editing the task. Version 2 itself writes both when a task changes project.

```rust
use sidedb::{Change, FieldType, Hook, Item, KindSchema, Scalar, Value};

let task = KindSchema::new()
    .version(2)
    .writable_from(1) // version 1 may still write a version 2 task: this step absorbs what it writes
    .field("title", FieldType::Scalar)
    .field("project", FieldType::Scalar) // kept until version 3
    .link("in_project", ["project"]);

impl Hook for Rules {
    // … version and derive, as before
    fn migrate(&self, item: &Item, to: u32) -> Option<Change> {
        if item.kind().as_str() != "task" || to != 2 {
            return None;
        }
        let Some(Value::Scalar(Scalar::String(project))) = item.field("project") else { return None };
        let project = project.parse().ok()?;
        if item.links().any(|(_, link)| link.rel == "in_project" && link.target == project) {
            return None; // already in the new shape: a step runs on any item, migrated or not
        }
        let mut change = Change::update(item.id()).link("in_project", project);
        for (id, _) in item.links().filter(|(_, link)| link.rel == "in_project") {
            change = change.unlink(id); // the project was changed since: one link, to the field's project
        }
        Some(change.message("the project as a link"))
    }
}
```

What happens, machine by machine:
- **Alice upgrades her laptop.** Opening the store migrates every task once, in batches; later opens do nothing.
  The laptop's next sync pushes the migrated tasks.
- **Her desktop still runs version 1.** It pulls the tasks at version 2 and reads them. It can still edit them,
  because version 2 is `writable_from(1)`: it sets `project`, the only shape it knows, and never touches the link it
  doesn't know about.
- **That edit reaches the laptop** in a commit marked as version 1's. The laptop runs the step again on that task, and
  the link follows the field. Nothing Alice did on the desktop is lost, and both machines converge.
- **Two machines migrating the same task** before they sync write the same values and the same link (its ID is derived
  from the task, the relation, the target and the version), so the merge holds one, and no conflict is reported.

**Version 3, the contract step, weeks later,** once nobody runs version 1: `version(3)`, without `writable_from`,
and a step that unsets `project`. Tag the data ref first (`git tag tasks-before-v3 refs/tasks/data`): the tag is a
backup you can read (`sidedb export --at tasks-before-v3`) and set the data back to (`Store::revert_to`). From then on, a version 1 replica still reads every task but is refused
(`Error::NewerItem`) when it writes one, and says to upgrade, so it can't write a field whose meaning has gone.

The rules a step keeps:
- **It reads the item as it is,** which may be half old and half new after a merge, and returns `None` when there is
  nothing left to move. It reads nothing but the item: no clock, no randomness.
- **It writes scalars, links and the tombstone,** never text, lists or counters: two replicas migrating one item would
  both insert the text, and the merge would keep it twice.
- **It copies the old field, and never unsets it, while anyone may still run the older version.** An older replica's
  edit made before it saw the migration is concurrent with the unset, and the merge keeps only one of the two: when
  the unset wins, the edit is gone before the step can move it. Unset old fields in the contract step.
- **New data goes into new fields,** never inside a value an older version rewrites whole (a list or an object held
  in one scalar): an older version's write replaces that value, and drops what the newer version put inside. A version
  that does so isn't `writable_from` the older one.

The [design](docs/design.md#26-schema-versions-and-migrations) has the details: where versions are kept, when steps
run, and what is checked on data from a remote.

## Read more

- [The design](docs/design.md): the data model, sync, storage, security, and the plan (S1 to S11).
- [The task manager example](examples/tasks/README.md): how to try it, and what each part of sidedb does in it.
- [The spike](https://github.com/solo-swe/agentic-task-manager/blob/main/docs/item-store-spike.md) that proved Loro
  carries it: merges, concurrent writes found, trimming, and 10,000 items written in under a quarter of a second.

## License

[Apache-2.0](LICENSE).
