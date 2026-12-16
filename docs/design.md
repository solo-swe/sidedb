# Design: sidedb, an item store synced with Loro over git

- **Status:** draft, 2026-12-15, reviewed with Hakan in atm's CR-422, where it was split from atm's design to seed
  this repository (A0 in
  [atm on sidedb](https://github.com/solo-swe/agentic-task-manager/blob/main/docs/git-ref-store-design.md#51-atms-tasks-a0-to-a12)).
  How atm uses sidedb stays in atm's repository, in
  [atm on sidedb](https://github.com/solo-swe/agentic-task-manager/blob/main/docs/git-ref-store-design.md).
- **From:** atm's item store (atm's ATM-1061, reviewed in CR-414), and the spike that proved Loro carries it
  ([its report](https://github.com/solo-swe/agentic-task-manager/blob/main/docs/item-store-spike.md), ATM-1065,
  CR-422; its code in atm's
  [`spikes/loro-item-store/`](https://github.com/solo-swe/agentic-task-manager/tree/main/spikes/loro-item-store)).
  The ATM- and CR- numbers below are atm's tasks and reviews.
- **First user:** atm, for its tasks and reviews. The examples below are atm's, but nothing in sidedb knows
  about them.

## 1. Summary

sidedb is a data store for **items**, in a Rust crate of its own:
- **Items:** each has an ID, a kind, key/value fields and links to other items.
- **History and merging:** each item is a Loro document, so its history is kept and two replicas' changes merge.
- **Querying:** a local index answers lists, filters, link lookups and full-text search without loading every item.
- **Derived data:** the application's own rules compute it after every change and every merge, never stored in the
  documents.
- **Sync:** push, pull and merge through a transport. A git ref is the first transport, so a repository's data
  travels with it without ever being in its working tree. A folder is the second, for tests and for replicas sharing
  a disk.

```mermaid
flowchart TB
  App["an application (atm, …)<br/>its kinds, rules and hooks"] --> S
  subgraph crate["sidedb"]
    S[Store API: get, put, query, links_of, search, history] --> D[(items: one Loro document each)]
    S --> I[(local index: fields, links, text, derived)]
    S --> Y[sync: push, pull, merge]
    Y --> T1[transport: git ref]
    Y --> T2[transport: folder]
  end
  T1 -- "git push / fetch, a ref outside refs/heads/" --> O[(remote)]
```

What it gives an application:
- **No archive.** Finished items stay where they are. Lists come from the index, and a command loads only the items
  it needs, so 50,000 settled items cost what their index rows cost.
- **Two people editing one text both keep their edits:** text is Loro text, merged character by character.
- **Every item's history,** by whom and when, from its document.
- **Offline first:** every replica works on its own copy and syncs when it can.

What it costs:
- **Loro at its core** (MIT), whose binary encoding has no stated compatibility promise across 1.x (§4.3).
- **The data isn't readable with plain git tools:** sidedb reads it, and exports it as JSON (§4.4).

## 2. The data model

### 2.1 Item

| Part | What | In the Loro document as |
|---|---|---|
| `id` | a UUID v7: unique without coordination, ordered by creation | the document's identity (its file name in the transport) |
| `kind` | the application's name for what it is (atm: `task`, `review`, `comment`) | a field set once at creation, never changed |
| `fields` | key → value | a map, one entry per field |
| `links` | typed edges to other items: `(rel, target, attributes)` | a map of link ID → link, so two replicas adding links both keep theirs |
| history | who changed what, when | Loro's changes: peer, Lamport clock, dependencies, timestamp, message |

**Values,** by the field's type in the kind's schema (§2.3):
- **scalar:** a string, number, boolean, null, or a JSON object kept whole. Last writer wins (Loro's map).
- **text:** Loro text. Concurrent edits merge character by character (Fugue).
- **list:** a Loro list, for an ordered field both sides append to (atm: a task's notes).
- **counter:** a Loro counter, for something both sides increment.

An item is never deleted from history. Deleting is a `deleted` field (a tombstone) the index leaves out of lists, so a
deletion merges like any other change.

**One document per item** (settled, CR-422): small sync units, lazy loading, per-item history and trimming. Lists come
from the index, so the single import one document per kind would give isn't needed (the spike: 10,000 items load in
67 ms, and a list opens none).

### 2.2 IDs and keys

The item ID is sidedb's. A human key (atm's `ATM-12`) is the application's: a field, with its uniqueness the
application's rule, kept by its derived-data hook (§2.5) when a merge brings a clash.

### 2.3 Kinds and schemas

The application registers each kind:
- its fields, each with a type (§2.1) and whether it's indexed or searched;
- its link relations, and what a link may point to;
- its rules: validation before a write, and the derived-data hook (§2.5).

sidedb validates writes against the schema. An unknown field from a newer version is kept and carried through, never
dropped, so an older application doesn't erase a newer one's data.

Each kind has a **version**, and the application's hook migrates an item written at an earlier one (§2.6).

### 2.4 The index

A local index per replica, never synced. It's rebuilt from the documents whenever it's missing or its version is
older. It holds:
- each item's kind, its indexed fields and its tombstone, for lists and filters (atm: `kind = task and status in
  (todo, in_progress) and sprint = S`);
- links both ways, so "what depends on this item" or "the comments of this review" is one lookup;
- full-text search over the searched fields;
- the derived data (§2.5);
- each document's version, so a sync updates only what changed.

**SQLite with FTS5** (settled, CR-422), through `rusqlite` with its bundled SQLite: one file, with queries. The spike
measured queries under a millisecond at 10,000 items, and full-text in 2 ms at 50,000.

**FTS5 contentless** (decided in S4, by measuring): the search table keeps the words' index but not the text, which
the documents already hold. On 10,000 items like the spike's, the file is 15.3 MB against 21.2 MB with FTS5's own
copy, and a search is as fast once its segments are merged (0.34 ms), which a rebuild does. What it gives up is
FTS5's `snippet()` and `highlight()`: an application that wants them builds them from the item.

### 2.5 Derived data

The application's hook runs after every local write and after every merge, for each item that changed and the items
linked to it. It writes into the index, never into the documents, because derived data is a function of the data and
must never conflict. There are three levels:

1. **An item's derived fields** (atm: a task's ready or blocked, from its dependencies' statuses through links; a
   review's open comments).
2. **Events,** one row each in the index's `events` table: `(time, item, kind, actor, what)`, the facts timelines and
   statistics are built from (atm: a task created, started, done; a review opened, decided). The hook emits them from
   what changed.
3. **Aggregates over many items,** kept up to date as events arrive, or queried from the events table with its
   indexes (by time, item, actor, kind) (atm: throughput, cycle times, burndown, the project and agent timelines).

**Events come from the data, not from Loro's history.** Loro's history is trimmed (§4.2), and an index is rebuilt
from the documents whenever it's missing. A timeline read from the change log would lose its past at the first trim,
and every replica would show a different past. So everything a timeline needs is kept in the items themselves (a
status's time and actor, a list of notes), and the hook turns that into events. A rebuilt index has the same events on
every replica.

Each aggregate is the application's, registered like a kind. sidedb gives the event table, the incremental hook, and
a query over time windows and buckets.

A merge's hook also gets the merge's **concurrent writes** (§3.3), so the application can turn them into whatever its
rules say: a value a rule picks, written as a normal change, or an entry for a person to resolve (atm's `conflicts`).

**As built (S6):**
- The `Hook` is set on the `Schema`. `derive(item, neighbors)` runs in the write's or merge's transaction for each item
  it changed and every item one link away, before or after: a link removed derives its former target again too.
  Deeper chains are the application's to express through what each item holds.
- Derived fields a kind declares (`KindSchema::derived`) go into the index's field table, so `query` filters on them,
  and `Store::derived` reads them back as the index holds them (a bool as 0 or 1).
- Events are replaced whole for each item it derives again. `Store::events` and `Store::event_counts` (fixed-width
  buckets) read them.
- `resolve(concurrent_writes)` returns changes the sync writes before it pushes.
- The hook's `version()` is part of the index's signature: new rules rebuild the index, deriving every item again.

### 2.6 Schema versions and migrations

> **To be replaced ([ADR-004](adr/ADR-004-the-schema-lives-in-the-database.md), CR-25):** the schema becomes data
> in the database: a chain of versions in a document of its own, synced with the items, set with `sidedb setschema`
> or `Store::set_schema`. Each version names its parent and a declarative lens from it (`add`, `drop`, `rename`,
> `convert`; Jazz v2's and Cambria's model), not additive-only. sidedb translates an item between versions when it's
> read, never rewriting it, so replicas on any two published versions read each other. Fields keep the key they were
> created with, so a rename touches only the schema. `Hook::migrate`, `KindSchema::version`, `writable_from` and the
> `remigrate` table go. What follows is the design as built (SDB-27 to SDB-30) until ADR-004 is built.

An application changes its schema over time: it renames a field, changes how a value is written (a date as text, then
as a number), splits a kind. Its data has to follow, on every replica, while replicas still running the older
application go on editing and syncing. sidedb gives each kind a version, records which version each item and each
commit was written at, and runs the application's migrations at the two moments an item can arrive in an older shape:
when a store opens, and when a merge brings it. (Asked for in CR-11, SDB-22's review; designed in SDB-27.)

**Why sidedb and not the application:** an application can migrate on its own, by checking each item's shape or a
version field it writes. But it would scan every item on every open, since nothing records how far a replica got;
scan again after every sync, since older replicas keep pushing old shapes; and an older application couldn't tell an
item is newer than it understands, so it would edit it wrongly. Every application would also build the same loop
again.

#### The version

- **Per kind:** `KindSchema::version(n)`, a `u32`, 0 when not set. Kinds change on their own (atm's tasks and reviews
  aren't one schema), and a version per kind means a change to one kind migrates only its items.
  - *The alternative, one `Schema::version`:* simpler to state, but every bump would visit every item of every kind,
    and kinds an application shares with another (none yet) couldn't move on their own.
- **The oldest version that may still write it:** `KindSchema::writable_from(m)`, at most the version, and the
  version itself when not set (only the same version or a newer one writes the kind's items). It's the application's
  promise that its steps absorb what version `m` writes (below, *Items newer than the application*).
- **An item's version is in its document,** in a root map `schema` beside `item`, `fields` and `links`: one key per
  version the item was migrated to, its decimal number, with that version's `writable_from` as the value. The item's
  version is the highest key, and its floor that key's value. An item without the map is at version 0.
  - *Why a map of keys, not one number:* a number in the `item` map would be a last-writer-wins value, so two replicas
    migrating concurrently to 2 and to 3 could leave it at 2 when the data is at 3. Keys only accumulate, so the merge
    keeps the highest. A root map, not a map nested in `item`, because two peers creating the same nested map
    concurrently each make their own, and the merge keeps one of them whole.
- **Each commit records the version it was written at,** in its commit message: sidedb writes the message as
  `sidedb:v<n>` on a line of its own, then the application's message, if any. `Store::history` and the export split
  the two (`Commit::schema_version`, `Commit::message`). A message without that first line reads as version 0.
  - *Why the message:* it's the only per-commit field Loro keeps that sidedb writes (the other is the time). A key in
    the document can't carry it: Loro records no op when a map key is set to the value it already holds
    (`skip_if_same` in its map insert), so an unchanged key says nothing about who wrote the commit.
  - The version is the commit's kind's version in the writing application's schema.

#### The migration

```rust
pub trait Hook {
    // …version, derive, resolve, as in §2.5
    /// Brings `item` to version `to`, from `to - 1`; `None` when it already has that shape.
    fn migrate(&self, item: &Item, to: u32) -> Option<Change> { None }
}
```

- **One step at a time:** for an item at version `v` in a kind at version `n`, sidedb calls `migrate(item, v + 1)`,
  applies what it returns, reads the item again, and goes on to `n`. Then it writes the keys `v + 1` to `n` into the
  item's `schema` map. All of it is one commit, with the message `sidedb:v<n>` and, after it, the last step's message
  (or `migrate <kind> to <n>`).
- **A step reads the item as it is, which may be a mix of shapes:** after a merge, an item can hold the new shape and
  a write an older replica made concurrently to a retired field (below). A step moves what is still in the old shape
  and leaves the rest, so running it on an item already migrated returns `None`. Steps are idempotent, like `derive`
  is a function of its input (§2.5), and must not read the clock, chance or anything outside the item.
- **What a step may write:** scalar fields (`set`, `unset`), links (`link`, `unlink`) and the tombstone (`delete`,
  `restore`). A step's `set_text`, `push` or a counter's change is refused with `Error::MigrationWrite`, naming the
  item, the kind and the step.
  - *Why:* two replicas may migrate the same item before they sync, and the merge keeps both sides' writes. Two equal
    scalar writes merge into the one value; two equal text insertions merge into the text twice, two pushes into two
    entries, two increments into a double count.
  - *Links:* a link a step adds gets an ID derived from the item, the relation, the target and the step's version
    (a UUID v8 from their hash), not a random one, so the same link added by two replicas is one link.
  - *Not chosen:* a peer ID derived from the item and its version, so two replicas' identical migrations would be the
    same ops and merge into one, text included. Two replicas migrating the same item from different states would make
    different ops under one peer ID, and a shared peer corrupts a document (§3.4).
  - An application that must turn a scalar into text keeps reading the old scalar until a person's edit writes the
    text: that write is a user's, made once.
- **The kind, the ID and the version keys** aren't a step's to change: `Change` can't express the first two, and the
  third is sidedb's. A step returns `Change::update(item.id())`; a `Change::create`, or a change to another item, is
  refused with `Error::MigrationWrite` too: a step migrates its item, nothing else.
- **A step copies; only a contract step unsets** (found by SDB-30's property test): while any replica may still run
  the older version, a step writes the new field from the old one and leaves the old field alone. A step that unsets
  the old field races every older writer's edit to it made before that writer saw the migration: the edit and the
  unset are concurrent, Loro keeps one by Lamport time, and when the unset wins, the edit is gone before any step can
  read it. That holds with or without `writable_from`. Unsetting belongs in the contract version, once nobody runs
  the older one (the README's *Changing the schema*).
- **Deleted items are migrated too,** so a restored item has the new shape.
- **An invalid step** (an unknown field, a mismatched type, a write it may not make) fails the open or the sync with an
  error naming the item and the step. Nothing of that item's migration is written, and nothing else is either.

#### When it runs

```mermaid
sequenceDiagram
  participant Old as Replica A (kind at version 1)
  participant Ref as the remote
  participant New as Replica B (kind at version 2)
  Note over Old,New: both hold item X at version 1
  New->>New: open: migrate(X, 2), one commit "sidedb:v2"
  Old->>Old: edits X's old field, a commit "sidedb:v1"
  New->>Ref: push X (version 2)
  Old->>Ref: pull: merges X; X is at 2, newer than A knows; A can read X, not write it
  Old->>Ref: push X with its edit (commit "sidedb:v1")
  New->>Ref: pull: merges X; an imported commit is at v1, below X's 2
  New->>New: migrate(X, 2) again: moves A's edit into the new shape
  New->>Ref: push X
```

- **On open,** in `Store::open`: each item of a kind whose version is above the item's is migrated. The index keeps
  each item's version (a column of `item_index`), so finding them is one query, and a store already migrated does no
  work on later opens. Items are migrated in transactions of 256, each item with its index rows, so a crash leaves
  every item either migrated or not, and the next open goes on.
  - The index isn't rebuilt for a version bump: the version isn't in the index's signature. The items migrated are
    derived again, like any item written.
- **In a merge** (§3.1), in the merge's transaction, after the import and before the derive hook:
  - an item below its kind's version is migrated from its version;
  - an item at its kind's version is migrated again from the lowest version among the commits this import brought
    (those in the remote's version and not in this replica's), if that is below the item's. That finds an older
    replica's edit made concurrently with the migration, and the step moves it into the new shape; an edit already
    migrated, or a commit at the item's version, calls nothing.
  - The migration's commit is this replica's change, so the same sync pushes it.
- **Never** in `Store::open_read_only`, in `GitRepository::export`, or by the `sidedb` command: reading never writes.

#### Items newer than the application

An item whose version is above its kind's version in the application's schema was written by a newer application.
- It reads: `get`, `query`, `search`, `links_of`, `history` and the export serve it as it is; unknown fields are carried
  as before (§2.3). The derive hook runs on it as on any item, and reads what it understands.
- `put` changes it only if the application's version is at least the item's floor (its version's `writable_from`).
  Otherwise it refuses with `Error::NewerItem { item, kind, item_version, writable_from, schema_version }`: the whole
  change refused, like any other refused change.
- A sync merges it and pushes it on, never migrating it.

**What protects what.** An older application can't lose a newer one's fields: a write is operations on the fields it
names (§2.3), never a whole record, and a field its schema lacks is refused (`UnknownField`;
`fields_a_newer_schema_wrote_are_carried_through` tests it). What it can do is write a field both versions know in
the older meaning: a date as text where the newer one keeps a number, a project in a field the newer one replaced by a
link. The floor is about that:
- **By default** an older application writes no newer item: nothing it writes can mean the wrong thing.
- **`writable_from(m)`** lets version `m` on write, because the newer version's steps absorb its writes: an older
  writer's commit is stamped with its version, and the merge runs the step again on it (*When it runs*). That allows
  **expand, then contract**: version 2 adds the new shape and keeps the old one in step (`writable_from(1)`, its step
  turning a version 1 write into the new shape); version 3, once nobody runs version 1, drops the old shape without it.
- **What sidedb can't check** is whether the promise holds: it doesn't know what a field means. One way to break it:
  a scalar holding a list or an object is one value, last writer wins, so an older version rewriting it drops what a
  newer version put inside. The rule for applications: **new data goes into new fields,** never inside a value an
  older version rewrites; a version that breaks it isn't `writable_from` the older one.

**Worked through** (the README's *Changing the schema* has the code): version 1 of a task manager keeps a task's project
as a field; version 2 adds a link `in_project`, keeps the field in step, and is `writable_from(1)`.
- *One machine:* the open migrates every task once, in batches of 256; later opens find nothing. A crash between
  batches leaves the rest for the next open; a step that fails leaves the batch unwritten and the open failed.
- *A laptop at 2, a desktop at 1:* the desktop pulls the tasks at 2, reads them, and edits them through the field. Its
  commit, stamped 1, reaches the laptop, whose merge runs the step again: the link follows the field, and nothing the
  desktop did is lost. Without `writable_from(1)`, the desktop's edits to tasks at 2 are refused (`NewerItem`).
- *The desktop's edit while the laptop migrates:* the merge holds the link and the field set again; the step, run
  again for the commit stamped 1, makes the link the field's project. Both converge.
- *Two machines migrating one task before they sync:* equal scalars and the same derived link ID; one shape, no
  concurrent write reported.
- *A team on 1, 2 and 3 at once:* each item's version is its highest key, the same everywhere after a sync. A replica
  at 3 runs steps 2 and 3 on a commit stamped 1; a replica at 2 reads an item at 3, and writes it only if 3 is
  `writable_from` 2 or lower.
- *Two applications on one store file* (a command and a server, one upgraded): the upgraded one migrates the file on
  open; the other reads the migrated items, and writes them as the floor allows.
- *A bad step:* never rolled back; the next version's step repairs, from the item's history where it still has it, or
  from a tag on the data ref made before the step (§4.5: tag before a contract step; `revert_to` it).
  *A downgrade:* the items stay at their version, read, and written as the floor allows.
- An item of a kind the schema doesn't have is neither migrated nor refused by version: `put` refuses its kind
  already.

#### What else it touches

- **Concurrent writes (§3.3):** a field both sides set to the same value is no longer reported. Two replicas
  migrating one item write the same values, and so do two people making the same correction; neither is a conflict
  for the application to resolve.
- **The encoding (§4.3):** a document's `schema` map and the commit message's first line are part of the format. Items
  with neither still read, at version 0. The encoding fixtures gain items at a version, and an item migrated twice.
- **The export (§4.4):** each item gets `schema_version`, and each commit in the history summary its
  `schema_version` and the application's message without sidedb's line. The format stays `sidedb_export: 1`: the
  fields are added, none changed.
- **Untrusted input (§5):** a `schema` map's key that isn't a decimal `u32`, or whose value isn't a `u32` at most the
  key, is a malformed item: refused on import like any other. A forged commit message can claim any version; the most it does
  is skip the migration of the forger's own edits, and anyone who can push can do worse to the ref.

#### As built

- **SDB-28,** the version: `KindSchema::version` and `writable_from` (a floor above the version counts as the
  version); `Item::schema_version` and `writable_from`; `Commit::schema_version`, with `Commit::message` the
  application's alone; `Error::NewerItem`; the index's `item_index.version` column (index format 3); `schema_version`
  in the export. A kind at version 0 writes no `schema` map, so its documents are as before; every commit is stamped,
  `sidedb:v0` included. A malformed `schema` map makes the document's item unreadable, so a sync refuses it as
  `Refusal::WrongItem`. The fixture `versioned.loro` holds an item at version 2, writable from 1, and seeds the fuzz
  targets, whose schema is at version 1.
- **SDB-29,** the migration: `Hook::migrate(&self, item, to) -> Option<Change>`, `None` by default (the versions are
  still recorded); `Error::MigrationWrite` and `Error::MigrationStep` (the schema's refusal as its `cause`). In
  `store/migrate.rs`:
  - `migrate` runs the steps on the item's document, checks each step's change as a `put` would, records the version
    keys (each floor the kind's floor or the key, whichever is lower) and commits once, stamped with the kind's version.
  - A step's link gets `LinkId::of_migration(item, rel, target, step)`: two FNV-1a hashes making a UUID v8.
  - On open, `migrate_all` pages through `item_index` by kind, version and ID (the index `item_index_version`), 256
    items a transaction; an indexed item without its document is `ItemNotFound`. A store a later Loro wrote isn't
    migrated: it's never written.
  - In a merge, `lowest_stamp` reads the imported commits' versions (those beyond what this replica had, and beyond a
    trimmed document's start). A replica taking an item for the first time reads every commit, so steps an item already
    went through are called again and return `None`, writing nothing: steps must be idempotent anyway.
  - `concurrent_writes` leaves out fields both sides set to the same value. An older writer's concurrent edit to a field
    the step retires is still reported (the migration unset it, the edit set it), with the value the step left, `None`.

#### Tests (SDB-28 to SDB-30)

- **Unit,** with fakes: every case of reading the version and the message (none, each value, malformed); create and
  update writing them; each step's outcome (none, one, several, `None`, invalid, a refused write); on open (nothing to
  do, a batch, a crash between batches); in a merge (an older item, a newer item, an older replica's concurrent edit,
  two replicas migrating one item); writes to a newer item, for each floor (refused below it, made at it and above);
  equal concurrent writes not reported.
- **Property tests:** replicas at mixed versions making random edits, migrating and syncing in any order converge;
  no edit an older replica made is lost once a newer replica has migrated it; and every field a newer replica wrote
  is still there after an older one edited the item.
- **Integration:** a store file written at version 1 opened at version 2; two processes at two versions on one file.
- **Over git** (`cargo make compose-test`): three replicas, one staying at version 1, converge.
- **Fuzzing:** the import's targets with seeds holding versions and stamped messages.

As built (SDB-30):
- **Property** (`merge_props.rs`, `replicas_at_two_versions_converge_and_lose_no_edit`): an old replica (version 1,
  writing `owner`) and two new ones (version 2, a step copying `owner` into `assignee`, writable from 1 or not) edit
  and merge in any interleaving, then exchange until every replica holds the same changes (at most five rounds). They
  converge; the old replica's last `owner` is the `assignee` everywhere; the new replica's `priority` is never lost;
  the old application's write is refused exactly when version 2 isn't writable from 1. 4,096 cases in `cargo make
  proptest`. The same test with a step that unsets `owner` fails in a few cases: the rule *A step copies; only a
  contract step unsets* (above) comes from it, and its minimal case is kept in `proptest-regressions/`.
- **Integration** (`tests/migration.rs`): 300 items a version 1 application wrote, opened by version 2, each migrated
  once and found through the new index, and a second open calling no step; a version 1 process writing a migrated
  item in a file a version 2 process holds open, refused without `writable_from(1)` with the message to upgrade,
  written with it.
- **Over git** (`tests/compose.rs`, `replicas_at_three_versions_converge_and_the_old_ones_edits_survive`): one replica
  stays at 1 while two expand to 2 and later contract to 3. The old one's concurrent edit and its edit after the
  migration both reach the new shape; after the contract it reads the items and is refused writing them.
- **Fuzzing:** the fuzz schema's task is at version 2, writable from 1, with a step (`status` follows a string
  `title`), so every fuzzed item below it, and every one bringing older commits, runs the step on hostile content.
- **A gap it found,** closed by SDB-37 (below): an older application writing an item on the *same file* as a newer
  one (`writable_from` allows it) wasn't migrated again. There's no merge, so no step saw the write, and a later
  merge looks only at the commits it brings.

*As built (SDB-37):*
- **The older writer marks the item:** a write by an application whose kind's version is below the item's records
  the item in the store file's `remigrate` table, with the lowest such version since (store format 3). It's a table
  of its own, not an index column: the index is rebuilt from the documents at will, and no document says which of its
  writes are still to migrate. The mark is local: it's never synced, since a merge from elsewhere already migrates by
  the commits' stamps.
- **The newer application's open migrates marked items again:** after the items below the kind's version,
  `migrate_all` pages through the marks of each kind below its version, 256 a transaction, and runs the steps from the
  marked version, one commit per item that changed; then it clears the mark. An item above the application's version
  keeps its mark, for the newer application it's meant for. A step failing fails the open as any migration's does,
  and its batch, marks included, is rolled back.
- **`Store::changes`** (SDB-35) runs the same pass, so a long-running application needn't open the file again.
- **Tests:** unit tests for the mark (set, kept at the lowest version, not set by a writer at the item's version), the
  re-migration (one commit, the step called once, nothing on the next open), a mark left for a newer application, a
  step failing, more marks than a batch, a store opened to read, and a format 1 or 2 file upgraded. The property test
  gained the shared-file action: the old application writes through replica 1's file and replica 1 opens it again,
  its `assignee` following at once (without the mark, it fails on that one action). `tests/migration.rs` runs it as
  two processes.

## 3. Sync

### 3.1 Push, pull, merge

A replica keeps every item's document locally (§4.1). Sync with a transport is:

1. **Pull:** ask the transport for its items' versions (version vectors), fetch the updates for every item whose
   remote version has changes this replica lacks, check each blob (§3.3's last point), and import them. Loro's import
   is idempotent and order-independent, so a repeated or reordered pull converges.
2. **Merge:** importing *is* the merge: no three-way base and no merge driver. sidedb then works out the concurrent
   writes (§3.3), runs the derived-data hook, and updates the index.
3. **Push:** send every item whose local version has changes the remote lacks.

**Made to run often, in the background.** A write never waits for a sync: it is local. When to sync was the
application's to schedule until SDB-34; sidedb now schedules it inside `Store::changes` (§3.5), and `sync` stays for a
sync right now. Either way a sync with nothing new must be cheap: the git transport asks the remote for its ref's
commit first and stops there when it's the one last merged, and pushes only when there are local changes. A sync that
fails (offline, rejected) leaves the replica as it was, and the next one picks up.

### 3.2 The git-ref transport

- **The ref:** one ref outside `refs/heads/`, so CI and branch rules don't apply. **sidedb names it after the
  database,** `refs/sidedb/db/<name>`, on `origin`; `git config sidedb.<name>.remote <remote>` names another remote
  (CR-25: `GitTransport::for_database(repo, name)`). An application names its database, never a ref, as it names
  no file (ADR-002). `GitTransport::new(repo, remote, ref)` stays, for a ref chosen by hand.
- **The ref's tree:** one blob per item, each a Loro snapshot of that item, in fan-out folders:
  `items/<the ID's last two hex digits>/<id>.loro`. There is also `store.json`, holding the store's format version,
  its fan-out, the encoding's Loro version and the replicas' last known versions (§4.2).
  - **Why a fan-out:** a commit rewrites every tree on the path to each changed blob. A flat `items/` tree of 50,000
    entries is about 3 MB, rewritten on every change. With 256 folders, a change rewrites the root's 256 entries and
    one folder's roughly 200, a few KB.
  - **Why the last digits:** a UUID v7 begins with its timestamp, so its first digits would put each period's items
    in one folder. Its last 12 hex digits are random, so the last two spread items evenly without hashing, and anyone
    can tell an item's folder from its ID.
  - **Why two digits (256 folders), not three (4,096):** 256 keeps folders to a few hundred entries up to about
    100,000 items, and a commit's root tree small. A store expected to grow far past that sets three in `store.json`
    when it's created; changing it later rewrites the tree once.
  - **Alternatives:** one blob per kind (any change rewrites a large blob), or update blobs appended per change and
    compacted (smaller writes, more objects). Measure before choosing either over snapshots.
- **Pulling:**
  - `git ls-remote <remote> <ref>`, the one remote query. When the ref is still the commit last fetched, nothing else
    touches the remote. Otherwise it's `git fetch <remote> +<ref>:refs/sidedb/<remote's hash>/<ref>`, forced into that
    tracking ref, since a rewritten remote ref is merged like any other (§5).
  - `git ls-tree` lists the fetched tree's blob IDs. Each blob's version is read from its header once and cached by
    blob ID in the clone's git folder, so a listing reads only the blobs that changed since: this is the tree diff, done
    by blob ID, so it needs no last merged commit. The store then imports the items whose versions it lacks (§3.1).
- **Pushing** (S10 built it simpler than first planned):
  - The changed items' snapshots are written as blobs in one `git hash-object`, and the tree is built in an index file
    of its own from the fetched tree, so files in the tree that aren't items are kept.
  - The commit has one parent: the fetched commit. The replica's unsynced changes are in its SQLite file (§4.1), not in
    a local ref.
  - `git push <remote> <commit>:<ref>`, never forced, is the compare-and-set: a rejection, from another replica or from
    another sync in the same clone, means pull and push again (three attempts a sync; then the items wait for the next
    one). No lock is needed. A push loses either before it starts (git refuses it as not a fast-forward) or during
    it, when another push lands first at the server (`incorrect old value provided`, `cannot lock ref`); both are
    this rejection. Any other refusal, such as a server hook's, fails the sync. The compose tests (`tests/compose/`)
    run three replicas pushing at once through a git server.
  - `store.json` is written on every push. One of a later format or another fan-out is neither read nor written:
    the sync fails, saying to upgrade.
- **Who:** a commit's author is the person the application runs for (`with_author`), and its message is the
  application's (`with_message`), never item text.
- **The git command line,** not a library: no new dependency, and the user's own git configuration and credentials.

**Measured** (S10, on Linux with a local bare remote, 1,000 items; `cargo bench --bench sync` measures it again):

| A sync | Push | Listing after another replica's push (the tree diff) | Pull |
|---|---|---|---|
| 1,000 new items | 125 ms | | 67 ms, into an empty store |
| 1 item changed | 22 ms | 12 ms | 5 ms |
| 20 items changed | 27 ms | 15 ms | 6 ms |
| 1,000 items changed | 169 ms | 33 ms | 73 ms |
| Nothing new | | | 5 to 7 ms: one `ls-remote`, nothing written |

The cost follows the change, not the store. A real remote adds its round trips: one for a sync with nothing new, and a
fetch and a push otherwise.

The tests check this on what a sync writes, never on its time (`tests/git_costs.rs`): a push of `k` changed items
adds at most `2k + 4` objects to the ref (a blob per item, the trees on their paths, the commit and the replicas file)
whatever the store's size, and a sync with nothing new leaves the ref as it was. That every query is answered from an
index is checked on SQLite's query plan (`src/store/index/plan_tests.rs`); the query times are measured by
`cargo bench --bench index`.

A snapshot per item rewrites that item's whole blob on every change. git's deltas keep the pack small, and an item is
kilobytes. Storing updates as separate blobs and compacting them now and then is the alternative if measuring shows a
need.

### 3.3 Concurrent writes, found

Loro's map keeps one value when two replicas wrote the same key concurrently, and says nothing about it. It does expose
the history: each change's peer, Lamport clock and dependencies, and the version before and after an import. After a
pull, for each imported item:
- take the version this replica had (`before`) and the remote's (`theirs`);
- the changes in `theirs` but not in `before`, and those in `before` but not in `theirs`, are the two concurrent sides;
- a field written on both sides is a concurrent write: `(item, field, our value, their value, the kept value, who)`.

The spike proved it (its report, *What held*): `export_json_updates_without_peer_compression(&theirs, &before)` gives
one side's changes, swapping the two the other's, and each change's map ops name their container and key. A same-value
write on both sides is no write (Loro records none). Nor, from SDB-29, is a field both sides set to the same value
concurrently: replicas migrating one item write that (§2.6).

**The kept value is arbitrary:** Loro keeps the higher Lamport time, then the higher peer ID, and peers are random
(§3.4). So the hook (§2.5) gets every concurrent write, and the application's rules decide, never the kept value. Text
and lists have none of these: they merge.

**Every blob is checked before its import:** `LoroDoc::decode_import_blob_meta(bytes, true)` reads a blob's header and
checksum without a document, and refused every bad blob the spike gave it; an import that fails leaves the document as
it was.

### 3.4 Peers

A Loro peer ID is a random 64-bit number. Two writers sharing one corrupts a document. Each process that writes takes a
fresh random peer ID: never stored, never shared. Many short-lived peers make each document's version vector longer,
which history trimming (§4.2) shortens.

### 3.5 What changed, and when to sync

Every application needs two things sidedb didn't give it before SDB-34: to learn what changed (a page to redraw, a
command's "3 new since you last looked"), and a schedule for syncing (every so often, soon after a write, backing off
while offline). Each would rebuild both. **One call does both, for every application:**

```rust
let mut since = Since::Now;
loop {
    let changes = store.changes(since, Duration::from_secs(30))?; // returns early when something changes
    for item in &changes.items { redraw(item.id); }
    show(&changes.sync); // last sync, offline, conflicts
    since = Since::After(changes.cursor);
}
```

- **`Store::changes(&mut self, since: Since, timeout: Duration) -> Result<Changes>`** returns as soon as something
  changed after `since`, or when `timeout` has passed. Inside, it syncs whenever the policy says one is due, and waits
  in between.
- **A short-lived command calls it with a timeout of zero:** it syncs if one is due and returns at once. With a zero
  timeout, a write this store made and hasn't pushed counts as due at once (the delay after a write is for a process
  that stays), so a command pushes its own write before it exits: one push per writing command, what a person running
  it expects. A command that ran in the last minute and wrote nothing costs nothing.
- **A long-running application** calls it in a loop with a real timeout, on a thread of its choosing (or once per
  request). **sidedb starts no threads:** no `spawn`, no `stop`, no channel lifetimes. One store waits, so a server
  opens a second `Store` on the same file for its writes; the waiting one sees them (below).
- **The transport and the policy are the store's:** `Store::sync_through(transport, policy)` attaches them once, so
  `changes(since, timeout)` needs nothing else. A store without one syncs nothing and reports local changes only,
  which is also what a store opened read-only does. `Store::sync(transport)` stays for a sync right now, with the full
  `SyncReport`; its merges are in the change log too.
  - *Not chosen:* the transport as an argument of every call. A loop passes the same one each time, and a store that
    holds it can tell `SyncStatus` which remote it's about.

**`Since` and the cursor.**
- **`Since::Now`:** nothing from before this call. A command that doesn't keep a cursor uses it, and gets what its own
  sync brought.
- **`Since::After(cursor)`:** everything after the cursor a call returned.
- **`Cursor` is opaque:** this store file's replica ID and a sequence number, raised by every write, merge, migration
  and resolve, in the file. It is never a git commit ID: a local write has no commit until the next push, the folder
  transport has no commits, and one sync is many steps (a pull, merges, a migration, a push). It reads and writes as
  text (`Display`, `FromStr`), for a command that keeps it between runs; a cursor from another store file reads as
  `complete: false`.

**What a call returns.**

```rust
pub struct Changes {
    pub cursor: Cursor,
    pub items: Vec<ItemChange>,     // each item that changed, once, by its latest change
    pub refused: Vec<RefusedItem>,  // what a sync refused since `since`, and why
    pub complete: bool,             // false: `since` is older than the log keeps; read everything again
    pub sync: SyncStatus,
}

pub struct ItemChange {
    pub id: ItemId,
    pub kind: Kind,
    pub schema_version: u32,                   // above the application's kind: read it, don't write it (§2.6)
    pub deleted: bool,
    pub sources: Vec<ChangeSource>,            // Write, Pull, Migration, Resolve: each once, latest first
    pub concurrent_writes: Vec<ConcurrentWrite>, // §3.3, from the merges since `since`
}

pub struct SyncStatus {
    pub last_success: Option<i64>,          // ms
    pub last_failure: Option<SyncFailure>,  // when, and what: offline, rejected, refused by the remote
    pub failures: u32,                      // in a row; the backoff follows it
    pub next_due: Option<i64>,              // ms; None without a transport
    pub pending_writes: bool,               // this file has writes no sync has pushed
    pub last_commit: Option<String>,        // the remote's commit, with the git transport
}
```

- **IDs, not contents:** the application calls `get` for what it shows. An item may change again before it reads it,
  and contents would make a big sync's answer big.
- **One entry per item:** what to redraw, not every step. `sources` still says where a change came from, so a page can
  mark what came from elsewhere.
- **Conflicts belong to the item:** concurrent writes are kept in the log with the merge that found them, so a store
  that only waits sees conflicts from a sync another process ran on the same file.
- **A failed sync doesn't fail the call:** a `TransportError` (offline, a rejected push, a remote refusing) is recorded
  in `sync.last_failure`, and local changes are still returned. Only the store's own errors are `Err` (SQLite, a
  malformed document, a store a later Loro wrote, a migration failing).
- **When a call returns early:** when the log has an entry after `since` (a refusal included), or when syncing starts
  or stops failing (offline, back online), so a status line follows it. A sync with nothing new returns nothing early.
- **A timeout with nothing changed** returns `Ok` all the same (CR-16 c5): no items, no refusals, the cursor as it was
  (passing it again misses nothing), and the sync status as of now, so a status line stays current while nothing
  else happens. `Changes::is_empty()` says there's nothing to redraw. Never an `Option`, never a wait without end: a
  zero timeout returns at once, and a long one when it's up.
- `last_commit` is in the status, not the cursor: a page can show it, and link it to `sidedb log` or
  `GitRepository::database_at` (§4.5).

**The change log.** Two tables in the store file, written in the same transaction as the change they record:
- `change_log(seq INTEGER PRIMARY KEY AUTOINCREMENT, item, kind, version, deleted, source, reason, time)`: a row per
  item a write, a merge, a migration or a resolve wrote, and a row per refusal (`source` refused, `reason` the
  refusal). `AUTOINCREMENT`, so a number is never used twice, also after rows are trimmed. A merge that migrated what
  it pulled writes two rows: the pull, then the migration.
- `change_conflicts(seq, field, ours, theirs, kept)`: the concurrent writes a merge found, against the merge's row.
- Written where the documents are (`db::write` gets the source): nothing writes an item without its row.
- **Bounded:** past 10,000 rows, a write drops the oldest. A cursor older than the oldest row kept may have missed
  changes, so it gets what the log has and `complete: false`, and the application reads everything again. A row is
  small (an ID, a kind, a number), so 10,000 are under a megabyte.

**Seeing another process's writes.** The waiting store checks, every 100 ms while it waits, SQLite's
`PRAGMA data_version`, which changes when another connection commits to the file, and reads the log only when it has.
One pragma is a few microseconds, with no file watching and no new dependency. Its own writes it knows.

**The policy.**

```rust
SyncPolicy::default()                    // every 60 s; 5 s after a write; backoff from 60 s to 15 min; jitter 10%
    .every(Duration::from_secs(60))      // at least 5 s
    .after_write(Duration::from_secs(5)) // at most the interval
    .backoff_cap(Duration::from_secs(900)) // at least the interval
```

- **Due when:** no sync has run; or the interval has passed since the last attempt; or a write is pending and its delay
  has passed (zero for a zero timeout, above). After failures in a row, the interval doubles per failure up to the cap,
  and a pending write waits for it too: an offline command doesn't try at every run.
- **Jitter** spreads replicas that started together: each wait is lengthened by up to 10%, by a fraction derived from
  the replica ID and the attempt number, not drawn at random, so tests know it and no RNG is needed.
- **Its state is in the store file,** in a one-row table `sync_state` (last attempt, attempts, last success, last
  failure's time and message, failures in a row, the last log row pushed, the last commit), so every process on the
  file shares one schedule. A sync starts only after a process takes it in an immediate transaction (the schedule read
  and the attempt recorded in one): two processes finding it due at once make one sync, not two.
- **Pending writes come from the log:** the oldest row of this file's own (a write, a migration, a resolve) after the
  last one a sync pushed. A sync that succeeds with nothing deferred has pushed every row before it started; a write
  another process made while it ran may not be in it, so it records the row before that write's.
- **`Store::sync` counts too:** a sync by hand records its attempt and its outcome as a scheduled one does.
- An invalid policy (an interval under 5 s, a write delay over the interval, a cap under it) is refused when it's
  attached, with `Error::InvalidPolicy`.

**With migrations (§2.6)** (CR-16 c2):
- **A migration is a change like any other:** the open's migration and a merge's write `change_log` rows with the
  source `Migration`, so a waiting store, in this process or another on the file, learns of them as it learns of a
  write. An application upgraded on one machine and still old on another sees the items it can no longer write come
  through as changes.
- **`ItemChange` carries the item's `schema_version`,** so an application can tell an item newer than it (one it may
  read and not write) without reading it, and say "upgrade to edit this" before a person tries.
- **The open migrates before the first call:** `changes` from `Since::Now` doesn't report the open's migration;
  a cursor kept from before the upgrade does.
- **A step failing in a sync** (CR-16, built in SDB-35) refuses that item, as §5's "one bad item doesn't stop a sync"
  does for a bad document (`Refusal::Migration { step, error }`, in `Changes::refused` and the `SyncReport`); the other
  items merge, and the item isn't pushed over. Before, it failed the sync, and in a loop every call failed the same way
  until the application was fixed. The open still fails on a failing step: nothing there is from elsewhere, and going
  on would leave the file half migrated without a way to report it.

**The easy way: `Store::watch`** (CR-16 c9). The loop below is what most applications need, and too much to ask each
to write without a mistake, so sidedb writes it once. `watch` runs it on the caller's thread and hands a closure one
plain event at a time; `changes` stays public underneath for anyone who wants more.

```rust
use sidedb::Update;

store.watch(|update| match update {
    Update::Show { item, writable, from_elsewhere, conflicts } => page.put(item, writable, from_elsewhere, conflicts),
    Update::Hide(id) => page.remove(id),
    Update::Reset => page.clear(), // every item comes again as Show after it
    Update::Status { sync, .. } => page.status(sync),
    Update::Notice(notice) => page.banner(&notice.to_string()), // a sentence ready to show
    _ => {} // non_exhaustive: a later sidedb may add an update
})?; // Err only for the store's own errors
```

- **It runs until the store fails, or it's told to stop** (CR-16 c11): the closure returns nothing, since nearly every
  application watches for as long as it runs. One that stops (a server shutting down, a page closed) passes a flag:
  `store.watching().until(&stop).watch(...)`, an `&AtomicBool` set from any thread, checked between events and on
  every 100 ms of waiting; `watch` then returns `Ok`.
  - *Not chosen:* a `ControlFlow` returned by the closure. Every caller would write `Continue(())` for the few that
    stop, and a stop from another thread would still need a flag.

- **`Update::Show { item: &Item, writable: bool, from_elsewhere: bool, conflicts: &[ConcurrentWrite] }`:** an item
  to show, new, changed or migrated, already read. `writable` is false for an item a newer application wrote and
  this one may not write (its floor above the application's version, §2.6). `from_elsewhere` is true when a pull
  changed it, not a migration alone.
- **`Update::Hide(id)`:** the item is deleted.
- **`Update::Reset`:** the first call, and after the log lost track (`complete: false`): clear, and every item the
  store holds follows as `Show`. So an application never writes its own initial load either.
- **`Update::Status { sync: &SyncStatus, cursor: Cursor }`:** after a call to `changes`, when the status or the cursor
  differs from the last one shown. (Built as a struct variant, SDB-36: the cursor had to come with something, and a
  status line redraws rarely enough that a moved cursor showing it again costs nothing.)
- **`Update::Notice(Notice)`:** what a person should hear, with a `Display` sentence: `Notice::NewerVersion { items }`
  (items a newer version changed: "2 items were changed by a newer version of this application: update it to edit
  them"), `Notice::NotTaken { item, reason }` ("item … wasn't taken from the remote: " and the refusal, a failing
  migration step included).
- **Its options,** on a builder for those who need them: `store.watching().kinds(["task"]).timeout(..).from(cursor)`
  `.until(&stop).watch(...)`, and `Store::watch` uses the defaults (every kind, 30 s, from now with a `Reset` first). The
  builder is `Watch`. A cursor the store lost track of starts with a `Reset` all the same. The reset reads the log's end
  before it reads the items, so a change made while they are read comes again after it; it doesn't sync (a pending write
  waits for its delay, as for any store that stays).
- **A short command** doesn't watch: `store.sync_if_due()?` is the one line it calls before it exits, sugar for
  `changes(Since::Now, Duration::ZERO)` returning the `SyncStatus`.

**A whole loop, migrations included** (CR-16 c7). What `watch` does, written out, for an application that wants to
do it differently. A task list's page, kept current from its own thread; the
application's version of `task` is 2. What migrations add is one `if` and one refusal: a migrated item is a change like
any other, redrawn in its new shape.

```rust
use std::time::Duration;
use sidedb::{ChangeSource, ItemId, Refusal, Since, Store, Value};

const TASK_VERSION: u32 = 2; // what this application's schema says `task` is

pub fn watch(store: &mut Store, page: &Page) -> sidedb::Result<()> {
    let mut since = Since::Now;
    loop {
        let changes = store.changes(since, Duration::from_secs(30))?; // only the store's own errors end the loop
        if !changes.complete {
            page.replace_all(rows(store)?); // away longer than the log keeps: start over
        }
        for change in &changes.items {
            match store.get(change.id)? {
                Some(item) if !item.is_deleted() => page.put(Row {
                    id: change.id,
                    title: text(item.field("title")),
                    assignee: text(item.field("assignee")), // version 2's shape: a migration may just have made it
                    // A newer application wrote it and doesn't let this one write it: show it, don't offer to edit
                    read_only: item.writable_from() > TASK_VERSION,
                    // Highlight what came from elsewhere; a migration alone isn't someone's edit
                    from_elsewhere: change.sources.contains(&ChangeSource::Pull),
                }),
                _ => page.remove(change.id),
            }
            for conflict in &change.concurrent_writes {
                page.flag(change.id, &conflict.field); // two replicas wrote it differently: let the person look
            }
        }
        if changes.items.iter().any(|c| c.schema_version > TASK_VERSION) {
            page.banner("Some tasks were changed by a newer version of this app. Update it to edit them.");
        }
        for refused in &changes.refused {
            match &refused.reason {
                // This application's own step failed on an item from elsewhere: a bug to fix, the rest synced on
                Refusal::Migration { step, error } => page.banner(&format!(
                    "Task {} couldn't be moved to version {step} ({error}); it stays as it was until the app is fixed.",
                    refused.item
                )),
                other => page.banner(&format!("Task {} wasn't taken from the remote: {other}", refused.item)),
            }
        }
        page.status(&changes.sync); // "synced 2 min ago", "offline since 10:02, retrying", "3 changes not pushed"
        since = Since::After(changes.cursor);
    }
}

fn rows(store: &Store) -> sidedb::Result<Vec<Row>> { /* query the tasks and build each row as above */ }

fn text(value: Option<&Value>) -> String { /* a scalar string, or empty */ }
```

- **The migration itself is invisible here:** the open migrated the file before the loop started, and a merge
  migrates what a sync brings before `changes` returns, so every item the loop reads is in the shape this application
  knows, or newer.
- **Newer items** are the one new case: readable, maybe not writable. `writable_from` decides, read from the item; the
  banner uses `schema_version` from the change, without reading anything.
- **A failing step** comes as a refusal, not as the loop's end: the other items keep syncing.
- **Writes** go through another `Store` on the same file, from the request or UI thread; the loop sees them like any
  change, with the source `Write`.

**Upgrading a store file:** the three tables come with store format 4 (3 added `remigrate`, SDB-37); opening a format
1 to 3 file creates them, empty, and its first call is `complete: true` from `Since::Now`, as for a new file. A format
4 file is refused by an older sidedb (`NewerStoreFormat`), as every format change is: an older one would write without
logging.

**What stays with the application:** which transport, its credentials, whether to sync at all (no `sync_through`:
an offline mode), what to do with conflicts (the hook's `resolve`, §3.3, or the person), and which thread waits.

**Tests** (SDB-35, SDB-36): time only through the `Clock`, whose `sleep` the fake clock turns into moving its time, so
a wait of a minute runs instantly and a test steps through it; no sleeps and no time asserted. A fake transport fails
or succeeds on cue. Unit cases: each due rule, backoff and its cap, jitter's bounds, two stores on one file taking one
sync, each source, one entry per item, conflicts seen by another store, a refusal, `Since::Now`, a cursor past the
log's bound or from another file, an early return for a write, for another store's write and for going offline,
the timeout. An integration test: two stores on one file in two threads, one waiting, one writing, with the folder
transport, waiting on what `changes` returns, never on time.

**Untrusted input (§5):** nothing new is read from a remote; the log records what the merge already checked.

**Built in SDB-35:** the log, the cursor, `changes`, `sync_through`, `sync_if_due`, the policy and its schedule, a
failing step's refusal, and `Transport::last_commit` (the git transport's; `None` for the folder's). `SyncFailure` is
the failure's time and the transport's message, without a kind.

**Built in SDB-36:** the wait, `watch`, `watching` and its `Watch` builder, `Update` and `Notice`.
- **Each pass** of `changes` migrates what an older application marked, syncs when due, and reads the log. It returns
  for a row after `since`, a lost cursor, or a change in whether syncing fails; otherwise it waits until the next due
  sync or the timeout, whichever is first, looking at `data_version` (and the stop flag) every 100 ms, and passes again
  when either has moved. A store that may not write never syncs, so only the timeout and other stores' commits wake it.
- **A wake costs a read, not a lock:** the schedule is read first without the write lock, and the immediate transaction
  is taken only when that read says a sync is due, so a store woken by every commit another process makes doesn't
  contend with it.
- **Tests:** the fake clock runs actions scheduled at a time (another store's write, the stop flag) when a sleep passes
  it, so a test puts a write at 3.05 s into a wait and sees it at the 3.1 s look.

### 3.6 Deleting and restoring a database

([ADR-003](adr/ADR-003-deleting-and-restoring-a-database.md).) A person deletes a database, or restores it, as they
write to it: in their clone, by its name (`sidedb deletedb tasks`, `sidedb restoredb tasks`), and sync shares it like
any other change. Nothing is removed: a deletion sets the items aside, and a restore brings them back.

**The record.** Every database may hold one document of its own, under the nil item ID, of kind `sidedb.database`: it
syncs like an item, through any transport, and no application ever sees it (not in `get`, the index, the change log,
an export or a sync report). Its fields:
- `deletion:<D>`: a deletion `D` (a UUID v7), and when it was made;
- `restore:<D>`: a restore of it, and when;
- `deleted:<D>:<item>`: an item `D` set aside.

A deletion is **in force** when it was made and not restored. The items set aside are those any deletion in force
names. A field from a replica that doesn't read is left out.

**Set aside, never removed.** A set-aside item's document moves from the items to a table of its own
(`set_aside`, beside the record): out of the index, its rows and its derived data with it, logged as deleted. It still
syncs: pulled into the set-aside copy and merged there, pushed when it has changes the remote lacks, never trimmed.

**Applying a deletion.** A replica that finds a deletion in force it hasn't applied (it keeps the ones it has, in
`meta`) adds every item it holds to it, in one commit to the record, then sets them all aside. It does so when it
opens, at each pass of `changes`, and in a sync, where the record is pulled first (the nil ID sorts first) and applied
before any item it names is merged. So:
- **what a replica wrote and hadn't pushed** is set aside too, and pushed as set aside: deletion wins over concurrent
  writes, and loses nothing;
- **what a replica wrote after it applied the deletion** stays: a deleted database written to again holds the new
  items, and is no longer listed as deleted.

**Restoring.** A restore undoes the latest deletion in force (by its time, then its ID). Each replica brings back,
into its items and its index, every set-aside item no deletion in force names any more: migrated if it's below its
kind's version, derived again, and logged as changed. A deletion restored stays in the record.

**Without the schema.** `sidedb` changes a store without its application's schema. A deletion takes the items out of
the index itself, which needs no schema. A restore writes only the record: the application's store brings the items
back when it next opens, syncs or passes in `changes`, whose wait wakes for the command's commit as for any other
process's.

**No purge.** Data written to a sidedb database stays in the replicas, in the remote and in the history of the ref
sync shares. Erasing it means rewriting the git history of every replica and remote, which is beyond sidedb.

**As built (CR-25):** the record and its rules in `store/deletion.rs`; the command's side, on a store's folder, in
`store/databases.rs`; `Store::databases_in_repository`, `delete_in_repository` and `restore_in_repository` find the
folder and call it. The store's file is format 5. Tests: the rules on stores in memory syncing through the memory
transport (a replica with unpushed edits, one that never synced, one that writes after the deletion, a junk set-aside
document); the command's side on real folders, with an application open on the store; and the command end to end on
real git, two clones and a bare remote.

## 4. Storage and keeping it small

### 4.1 Local

Where a replica keeps its documents between commands. **sidedb chooses the place, and what is there is its own**
([ADR-002](adr/ADR-002-sidedb-keeps-the-store.md)): an application names a git repository and itself
(`Store::open_in_repository(repo, "atm", schema)`), never a file.
- **For a git repository,** in the clone's common dir (shared by every worktree), never in the working tree and never
  committed: `.git/sidedb/<16 hex digits>/`, the digits a hash of the application's name. Nothing in the path names the
  application or the format, so nothing invites a person or a tool to open it.
- **Without git** (the folder transport, tests), `Store::open(folder, schema)` takes a folder, never a file: what
  is in it is sidedb's own all the same.
- **Inside,** today one SQLite file (option C below). Its name, its tables and the files beside it are no API: a
  release may change them, migrating what an earlier one wrote (§4.3's rule, that data stays readable, holds). An
  application reads and writes through `Store` only; a person, through the application or `sidedb export` (§4.4).

| | A. One file per item | B. A file per item plus an update log | C. In the index's SQLite file (chosen) | D. No local copy: git's objects only |
|---|---|---|---|---|
| What | `items/<fan-out>/<id>.loro`, a snapshot, replaced whole on each change | the snapshot, plus each change appended to `<id>.log`, folded in now and then | a table `items(id, kind, version, snapshot)` and a table of pending updates, beside the index's tables | each command reads the item's blob from the ref with `git cat-file` |
| A write | write a temp file, then rename it; one file sync per item | an append; cheap | one transaction: documents and index together, any number of items | blobs, trees, a commit: several git processes |
| A change to several items | several files: a crash can leave some written | the same | atomic | atomic (one commit) |
| The index and the documents agreeing | two places, made to agree after a crash | the same | always: one transaction | the index rebuilt from the ref |
| 50,000 items | 50,000 files: slow to list and scan on Windows (NTFS, antivirus on every small file) | 100,000 files | one file | git's pack |
| Readable from the shell | `sidedb export` either way | the same | the same, or `sqlite3` | `git cat-file`, still Loro |
| New dependency | none | none | none beyond the index's (SQLite, §2.4) | none |

**C:** documents, pending updates and the index live in one SQLite file. A command reads only the rows it needs, and
a write is one transaction that also updates the index, so the two can never disagree. Files per item (A, B) cost the
most on Windows. D makes every command pay for git processes, and applications like atm run many short commands.

- **The change log and the sync schedule** (§3.5) are tables in the same file, written in the same transactions; so
  are the set-aside documents of a deleted database (§3.6), and the name its application opens it by, which is how
  `sidedb listdbs` finds it without a readable path.
- **With the git transport, the ref is the shared record:** the SQLite file holds what the last sync merged plus the
  changes not yet pushed (S10 dropped the plan to commit each write to a local ref: two records to keep in step, for
  nothing a sync needs). It isn't in the working tree, and is never committed.
- **Without git,** the SQLite file is the replica, and the folder transport is what replicas share.

### 4.2 No archive: history trimmed instead

- **Lists never read every item:** they read the index. A command loads the documents it touches. So the number of
  settled items no longer slows anything.
- **What still grows is history,** per item. Loro's shallow snapshot keeps an item's current state and its history
  after a version F, and drops what's before.
- **The catch:** a replica whose unsynced edits are anchored before F can never merge them afterwards. The spike
  showed it: such an edit is refused whole, and the document is unchanged.
- **So sidedb trims an item only:**
  - behind every replica's last known version: `store.json` records each replica's version at its last push;
  - and only when an item's history is large (by default over 1 MB), or on demand;
  - a replica not seen for a long time (90 days by default) is dropped from that record, which is said when it
    happens.

**As built (S7):**
- **A replica has an ID** (`ReplicaId`), drawn when its SQLite file is created and kept in it. Its Loro peer is still
  drawn each time it opens (§3.4).
- **The record is a git commit per replica,** not a version: one item's version vector says nothing about another's,
  and a version per item per replica would be too large to rewrite on every sync. A replica that merged everything it
  listed holds everything in that commit, so the ref's `replicas` file (beside `store.json`) records, per replica, the
  commit its sync built on and when.
  - The record is written with every push. A replica's first sync writes it with a commit of its own, if it can push.
    Otherwise a sync with nothing to push writes nothing, and the record stays where it was, which holds trims back
    only further than they need be.
  - On an empty remote it's the zero ID: nothing is held yet.
- **The floor:** an item may be trimmed up to the version every live record's commit holds of it (each peer's lowest
  counter). If a commit lacks the item, or the clone lacks the commit, what that replica holds can't be told, and the
  item isn't trimmed. The folder transport keeps no history, so its items are never trimmed (`Transport::trim_floor`
  says `None`).
- **When:** a document being pushed whose snapshot is over `SyncLimits::history_bytes`, or one `Store::trim` asked for.
  The trimming replica replaces its own copy with the shallow snapshot, and so does a replica that receives one and
  has nothing to add to it. A replica with changes the trimmed copy lacks merges it and keeps its own whole.
- **Too far behind:** Loro refuses, and changes nothing, when one side's changes depend on history the other trimmed
  (S7 measured both directions). The sync reports `Refusal::TooFarBehind` and doesn't push over the transport's copy.
  Both copies are kept, so nothing is lost silently. It happens only to a replica dropped from the record, or one that
  edited before its first record.
- `SyncReport::trimmed` names the items trimmed and `SyncReport::dropped_replicas` the replicas dropped.

### 4.3 Encoding

Loro's docs state no promise that 1.x stays able to read what an earlier 1.x wrote. So:
- **Pinned:** `loro` at an exact version in `Cargo.lock`, upgraded on purpose, never by a Dependabot minor bump alone.
- **Fixtures:** documents written by each pinned version are kept as test fixtures. Every upgrade must read them, and
  CI checks it.
- **Recorded:** `store.json` records the Loro version that wrote the store. A sidedb that finds a newer one refuses to
  write, says to upgrade, and still reads.

**As built (S8):**
- **Fixtures:** `tests/fixtures/loro-<version>/` holds, for each pinned Loro:
  - documents sidedb wrote: every field type with a link, a deleted item, a concurrent merge, a shallow snapshot;
  - a store file;
  - next to each, the item as sidedb read it then.
  `tests/encoding_fixtures.rs` reads every version's folder as a sync would, with the checks and the merge, and
  fails when the pinned version has none. An upgrade writes its own with the ignored
  `write_fixtures_for_the_pinned_loro`, which never rewrites a folder, and commits them.
- **The local store** records the Loro version in its `meta` table (set at open when it's this one's or earlier). One
  a later Loro wrote opens, and reads, queries and searches work. A put or a sync is refused with `Error::NewerLoro`.
  The index may still be rebuilt from the documents, since it's derived.
- **The git ref:** a `store.json` naming a later Loro (or one that doesn't parse) lets a sync pull. Its push is refused
  with `TransportError::NewerLoro`, and nothing is committed, not even the replica's record. The change stays in the
  local store.
- **The folder transport** records no version: an older sidedb that can't read a newer document refuses it as corrupt
  (§3.3) and reports it, so nothing is lost silently.
- **The application's schema versions** (§2.6) are in the documents too: the `schema` map and the commit message's
  first line. A document without them reads at version 0.

### 4.4 Readable without Loro

`sidedb export --json` writes every item as JSON: its fields, links and history summary. It's the way out, the input
for debugging, and what an application's checks read against its schema.

**As built (S11):**
- `Store::export(out)` writes the JSON, item by item in creation order, deleted ones included. The format is in the
  crate's docs and is numbered (`sidedb_export: 1`).
- `Store::open_read_only` opens a store's folder without a schema, never rebuilds the index and changes nothing in it.
  Writes and syncs are refused with `Error::ReadOnly`.
- `Store::history(id)` lists the item's commits from Loro's change metadata: peer, Lamport time, time, message,
  operation count, and whether the document was trimmed.
  - A write records its time from 0.1, to the second. Documents written before that have none.
  - Loro may fold a peer's consecutive commits without a message into one.

**The command (SDB-21; CR-25):** `sidedb`, in its own crate (`crates/sidedb-cli`, clap and anyhow), runs in a clone
and never takes a store's path. Every command names a database by the name its application opened it with, and works
on the clone's own copy, without the network: a user works with a database and its sync, never with remotes or refs.
A command that reads one takes `--db <name>`; without it the clone's only database is read, and none or several fail,
saying so.
- **The clone's databases** (§3.6): `sidedb listdbs [--include-deleted]` prints each name the clone's applications
  opened a store by, with its item count; a deleted one, only with `--include-deleted`, with how many items a restore
  brings back. `sidedb deletedb <name>` and `sidedb restoredb <name>` delete and restore one.
- `sidedb export --json [--db <name>] [ID ...]` prints a database's items, every one without IDs, from the clone's
  store (`Store::open_read_only_in_repository`, then `Store::export_items`), writes not yet synced included. An ID the
  database doesn't hold fails, naming it, before anything is printed.
- `export --at` and `log` read the database's shared history as the clone's last sync left it
  (`GitRepository::last_sync_of(repo, name)`, then `database(name)`, §3.2's ref); a database that never synced has
  none, and they say so. The database's own record (§3.6, the nil ID) is never exported, counted or logged as an item.
- **Reading never writes:** no push, no replica record, no store file, no ref. Each document read from the shared
  history gets the checks a sync gives it (§5): one that fails is left out of the export and named on stderr, and the
  command exits with 1.
- Until CR-25, `export` and `log` read the remote's refs (`--remote`, `--offline`), and `--db` named a ref. The
  library keeps that reading for an application that wants it: `GitRepository::new` with a `RefSource`,
  `databases`, `export`, and the table below.
- **Where the library reads the refs from,** and what each costs:

  | Source | How | Cost | Sees |
  |---|---|---|---|
  | The remote (the default; `--remote` names it, `origin` by default, or a URL) | `git ls-remote`, then one `git fetch` of the refs that may hold a database, with no destination ref | two round trips, and the objects the clone lacks; the fetch adds objects to the clone (pruned by git's gc while no ref holds them) and writes no ref, not even `FETCH_HEAD` | the remote as it is now, also from a clone that never synced |
  | The last sync (`--offline`) | `git for-each-ref` on the refs a `GitTransport` fetched (`refs/sidedb/<the remote's hash>/<ref>`), named back as the remote names them | no network, nothing written | the remote as the clone's last sync left it; nothing in a clone that never synced |

  The command reads the last sync: what it shows is what the clone merged, and the sync (§4.1) is what brings it up to
  date.
- A remote's refs that may hold a database are those under `refs/`, outside `refs/heads/`, `refs/tags/` and the refs
  hosts keep for reviews and builds (GitHub's `refs/pull/`; GitLab's `refs/merge-requests/`, `refs/keep-around/`,
  `refs/pipelines/`, `refs/environments/`; Gerrit's `refs/changes/`). Each is read with one `git ls-tree`.

### 4.5 Going back in time

Asked for in CR-12 (SDB-27's review): read the database as it was at a past point, and set it back to that point.

**What's there already.** Every push adds a commit to the data ref, whose parent is the commit it fetched (§3.2), so
the ref's history is the database's, one commit per push, by the author the application named. Each commit's tree is
the whole database then: a full snapshot per item, readable alone. Trimming (§4.2) only makes newer blobs smaller, so
the old commits keep their old blobs: git's history is a backup Loro's trimming never touches. A git tag on a commit
names a point and keeps it alive (a forced rewrite of the remote ref would otherwise leave it to the server's gc).
- *Granularity:* a push, not a write. Unpushed edits aren't in git. Within one item, Loro's own history has every
  write back to the last trim (`Store::history`), and one item can be set back to any of them (*One item, to one of
  its commits*, below). Loro folds a peer's consecutive writes with one message made in one second into one commit
  (as built, SDB-33).

#### Reading a past state

- `GitRepository::log(&db, limit) -> Vec<DataCommit>`: the ref's commits, newest first: the commit ID, its time, its
  author, its message (the application's `with_message`, never item text) and the IDs of the items it changed. One
  `git log --format=… -z --raw --no-renames <commit> -- items` call; `limit` caps it (100 by default in the command).
- `GitRepository::database_at(&db, rev) -> GitDatabase`: the same database at `rev`, a commit ID or a tag name.
  - The tag is resolved on the source the repository reads (§4.4's table): from the remote, fetched as
    `refs/tags/<name>` by name on stdin, with no destination ref; offline, from the clone.
  - A commit ID must be in the database's history (`git merge-base --is-ancestor`), so `--at` can't read another
    ref's data by mistake. A tag may point anywhere, since naming one is choosing it, but its tree must hold
    `store.json`, like any database.
  - The `GitDatabase` it returns works with `export` as it is: an export at a point is `export(&database_at(…))`.
- The command: `sidedb log [--db <name>] [--limit N]`, and `sidedb export --at <commit or tag>`, on the clone's last
  sync (§4.4). Both write nothing, like the rest of the command.

*As built (SDB-32):*
- **`DataCommit`** has `id`, `time` (milliseconds, from the commit time), `author`, `email`, `message` and `items`.
- **`log`'s `git log`** passes `--root`, `--no-renames`, `--no-relative`, `--no-follow` and `--no-show-signature`, so
  no configuration changes what it prints. Each field is cut at its NUL, so a message's bytes can't pass for a field.
- **A `rev` of 4 to 64 hex digits is a commit ID.** Anything else is a tag name, which reaches git only as
  `refs/tags/<rev>`.
- **A remote's tag** is found with `git ls-remote --tags`, which gives the peeled commit for an annotated tag, then
  fetched by name.
- **Refusals** are `TransportError::Revision` with a `RevisionRefusal`: `Malformed`, `Unknown`, `OutsideHistory` or
  `NoStore`.
- **`PastState`** holds the checked documents and the refused ones, and shares `export`'s batched reading and checks.
- **`sidedb log`** prints a line per commit and escapes the remote's control characters.

#### Setting the database back

Moving the ref back (`git push --force` of an old commit) doesn't work: every replica still holds the newer changes,
and its next sync merges them over the old state and pushes them back (§5: Loro never loses a change it has seen).
Going back is a **forward change**: one that makes each item what it was.

```rust
impl Store {
    /// Writes, for each item in `ids` (all when `None`), the changes that make it what it was in `past`.
    pub fn revert_to(&mut self, past: &PastState, ids: Option<&[ItemId]>) -> Result<RevertReport>;
}
impl GitRepository {
    /// Every item of the database at that point, each checked as a sync checks it (§5).
    pub fn past_state(&self, db: &GitDatabase) -> Result<PastState>;
}
```

For each item, sidedb compares the past item `P` (read from its blob, never imported into the store's document) with
the current one `C`, and writes the difference as one commit, `revert to <commit>`:
- **Scalars:** set to `P`'s value, or unset if `P` lacks it.
- **Text:** `LoroText::update` with `P`'s text, a diff that deletes and inserts only what changed, so a concurrent edit
  elsewhere in the text survives the merge.
- **Lists:** the entries `C` has and `P` lacks are deleted; `P`'s entries `C` lacks are inserted where they were, by a
  diff of the two sequences of values (a deleted Loro entry can't come back, only an equal one). `Change` gains the
  list delete this needs, for `revert_to` alone.
- **Counters:** incremented by `P − C`, so concurrent increments still count.
- **Links:** `C`'s links `P` lacks are removed; `P`'s links `C` lacks are added back under their own link IDs.
- **The tombstone:** as in `P`. An item created after `P` gets one, so the revert can itself be undone: `restore`, or
  a `revert_to` the commit the revert pushed.
- **The schema version:** never set back: versions only accumulate (§2.6). If `P` is at a lower version than the kind,
  sidedb runs the migration's steps from `P`'s version on the reverted item, in the same commit, so the result is `P`
  in today's shape. A step's idempotence (§2.6) makes this safe.
- **Fields the schema doesn't know** (a newer application's) are left as they are, and counted in the report: the
  application can't write them.
- **An item above the application's floor** (§2.6) is left alone and listed in the report (`NewerItem`).
- **An item in `P` that the store lacks** (it never synced it) is imported as it was in `P`; nothing is set back.

All of it is one transaction: the documents, the index, and the derive hook on every item changed. The application's
next sync pushes the revert like any edit. A replica that edited concurrently merges as with any edit, and a scalar
both sides wrote is a concurrent write, reported (§3.3).

`RevertReport`: the items changed, those deleted (created since), those unchanged, those left alone as newer, and those
whose unknown fields were kept.

#### One item, to one of its commits

The ref's history goes back by push; an item's own history goes back by write, the undo a person expects ("put this
task back as it was before my last two edits"), and works without git, on the folder transport too.

```rust
impl Store {
    /// Sets the item back to what it was right after `commit`, one of its history's commits.
    pub fn revert_item(&mut self, id: ItemId, commit: CommitId) -> Result<RevertReport>;
}
```

- **`Commit::id`** (a `CommitId`: its peer and its last operation's counter) names a commit in `Store::history`, so
  an application lists an item's commits and reverts to one.
- **The past item** is `LoroDoc::fork_at` the commit's frontier: the document with that commit and everything it
  depended on, and nothing after. Read from that fork, it's compared with the current item exactly as above: the same
  rules for every value type, the tombstone, the version and its steps, unknown fields and the floor. One commit,
  `revert to <peer>:<counter>`.
- **A commit a trim dropped** isn't in the history (§4.2), so it can't be named; a `CommitId` the document doesn't hold
  is `Error::UnknownCommit`.
- **Concurrent commits:** the frontier of a commit is that commit and its causal past. An edit another replica made
  concurrently with it isn't in that state, so the revert undoes it too; the application shows the commits in order
  (by Lamport time) so a person sees what they go back past.

**Not in the command:** `sidedb` writes nothing (§4.4), and a revert needs the application's schema and hook. The
application offers it (the task manager example: `tasks revert --git <clone> --to <commit or tag>`, and
`tasks undo <task> [--to <commit>]`, which sets a task back to its commit before the last, or to the one named from
`tasks history`).

**Before a contract step** (§2.6), tag the data ref: the tag is a readable backup, and `revert_to` it undoes a bad step
in data, which the next version's step can then redo correctly.

**Untrusted input:** the past blobs come from git like any other and get the same checks (§5): size, header, the item
they claim to be. A `rev` from the user reaches git after `--end-of-options`, resolved with
`git rev-parse --verify --end-of-options <rev>^{commit}`; a tag name is checked with `git check-ref-format` as
`refs/tags/<name>`.

*As built (SDB-33):*
- **`RevertReport`** lists, in ID order: `changed`, `deleted` (created since), `unchanged`, `imported` (the store
  lacked them), `newer` (above the floor), `unknown_kind`, `unknown_kept` (a field or link relation the schema doesn't
  know differed, and was left; also in `changed` or `unchanged`) and `refused`.
- **The past item is compared in today's shape:** the migration's steps run from its version on a *fork* of its
  document, and the result is diffed against the current item, so the commit holds only the difference. (The plan
  above ran the steps on the reverted item instead; on the fork, a contract step that moved a field moves the past
  value too, where the reverted item no longer has the old field to move.) A step failing fails the revert, and
  nothing is written.
- **A text, list or counter the past item didn't have** reads empty after the revert (`""`, `[]`, 0), not absent: a
  Loro container can't be removed.
- **Lists:** the common start and end are kept, and the middle diffed by a longest common subsequence. Past 2^20
  cells (the two middles' lengths multiplied), the middle is deleted and inserted whole: still the past list, with
  fewer entries kept for a concurrent insert to sit beside. `Change` gained `ListInsert` and `ListDelete`, internal.
- **A link** the past had under the same ID with other content is written again under that ID.
- **`CommitId`** is `<peer>:<counter>` as text (`Display`, `FromStr`, `MalformedCommitId`). A counter inside a commit
  Loro folded works too: `fork_at` goes by operation.
- **Commits fold less:** Loro folds a peer's consecutive commits with one message, locally within 1,000 s by default.
  sidedb turns that off on every document it loads, so a later write is a commit of its own and can be gone back past.
  Loro's import still folds those with one message written in the same second; an application that wants each write
  apart gives each its own message.
- **`refused` past items** are left alone, never deleted as if created since.
- **The task manager example:** `tasks undo <task> [--to <commit>]`, `tasks revert --git <clone> --to <commit or tag>`,
  and `tasks history` prints each commit's ID.

**Tests** (SDB-32, SDB-33): unit tests with the scripted git for `log`, `database_at` (a commit in the history, one
outside it, a tag, a tag without `store.json`, a malformed `rev`) and `past_state`; `revert_to` for each value type,
each case above, and a revert undone; `revert_item` to each commit of an item's history, to its first, to its last
(nothing changes), to one a trim dropped (refused), past a concurrent commit, and on a store without git; integration on real git: a revert synced to a second replica that edited
concurrently, both converging, and `sidedb log` and `export --at` on a real clone.

## 5. Security

- **A new place data comes from:** the remote's ref, written by anyone with push rights, without a pull request anyone
  reviews. Item text is data, never commands; an application that hands it to agents says so.
- **A rewritten or deleted remote ref** is merged and pushed back (Loro's merge never loses a change it has seen).
  A blob whose header doesn't read lists with an empty version: nothing is pulled from it, and a replica that has the
  item pushes its own copy over it (git's history keeps the old one). A file in the ref's tree that isn't
  `items/<xx>/<id>.loro` or `store.json` is ignored and kept. A `store.json` of a later format stops the sync.
- **The `replicas` file** (S7) is read from the remote too. A line that doesn't parse, or names no hex object ID, is
  left out. A forged line can hold trims back, or move a real replica's record forward so a trim goes past its edits.
  Those edits are then refused as too far behind and kept on that replica, not lost. Anyone who can push could do worse
  to the ref itself.
- **git runs with fixed arguments,** never with item text: an item ID, a blob ID or a ref name the application gave
  (checked with `git check-ref-format`, and refused under `refs/heads/` or `refs/tags/`), always after `--` where git
  takes one. Its errors carry git's stderr, never item text.
- **The `sidedb` command** (SDB-21) reads the remote's refs, all of them, not only an application's own. A ref name
  from `git ls-remote` is the remote's: one that isn't under `refs/` with only letters, digits, `-`, `_`, `.` and `/`
  (no `..`, `//`, or trailing `/` or `.lock`) is ignored, and the names kept reach git on stdin, never as arguments.
  A ref's tree is read whatever it holds: without `store.json` it isn't a database. Each exported document is checked
  as a sync checks it (its size, its header, the item it claims to be), and one that fails is left out and named.
  Blobs are read 16 at a time, at most 256 MiB with every one at the document limit; as in a sync, a blob is read
  whole before its size is checked. The command writes nothing: no ref, no store file, no push.
- **A database's history** (SDB-32, §4.5): `git log`'s commits are the remote's, and anyone who can push wrote them.
  Their author, email and message are read as data, each field cut at its NUL. `sidedb log` prints them with control
  characters escaped, so a message can't drive the terminal. A past commit's blobs get a sync's checks, in
  `export --at` and in `past_state`. The `rev` a person gives reaches git only as hex digits or as
  `refs/tags/<rev>` that `git check-ref-format` accepted, after `--end-of-options` (or as a pattern after `--`). A
  commit ID must be in the database's history, so `--at` can't read another ref's data. A tag may name any commit, but
  its tree must hold `store.json`. A remote's tag is fetched by name on stdin, with no destination ref.
- **The folder transport** (S5): a folder replicas share, written by anyone who can write to it. Its documents and
  version files get the same checks as the ref's; a file not named after an item ID is ignored.
- **Malformed input:** a corrupt or hostile document must fail to import with an error, never crash the application or
  grow without bound. Each blob is checked before its import (§3.3); sidedb caps a document's size (16 MiB by default)
  and a pull's total (256 MiB, the rest waiting for the next sync); the import is fuzzed.
  - **As built (S9):** `fuzz/` (its own crate, never published) has two `cargo fuzz` targets, run with
    `cargo make fuzz`. Both go through a transport held in memory, and the whole sync runs: the checks, the merge,
    the index and the push.
    - `import_document` takes one document of any bytes, seeded with the encoding fixtures.
    - `pull` takes up to 16 documents, each listed under any ID and version, sometimes with small limits.
    - The store already holds the fixtures, so a document claiming one of their IDs merges into real history.
    - A run fails on a panic, a crash, an allocation past libFuzzer's limit (2 GiB), or a sync that returns an
      error: every bad document must be refused, never stop the sync.
    - A run is 5 minutes a target; longer runs are by hand, never over 15 minutes.
- **Schema versions** (§2.6) come from the remote with the documents. A `schema` map whose key isn't a decimal `u32`,
  or whose value isn't a `u32` at most the key, makes the item malformed, refused like any other. A commit message
  can claim any version: a forged one at most skips the migration of the forger's own edits. A forged floor can let
  an older application write an item, or stop one, which anyone who can push can do to the item's fields anyway. Migrations are the application's code,
  run on items from the remote: a step gets the item as data, and what it writes is checked against the schema like
  any change.
- **Past states** (§4.5): `log`, `database_at` and `past_state` read old commits of the ref, and a tag the user names.
  The blobs get the same checks as a sync's; a `rev` reaches git after `--end-of-options`, and a tag name is checked
  as a ref name. A commit ID must be in the database's history. `revert_to` writes forward changes only: it never
  moves or forces a ref. A past item the store lacks is imported through the same checked merge a sync uses; one
  whose document claims another item or kind is refused (`Refusal::WrongItem`), and the migration's steps run on a
  fork of a past item, never on the store's document, each step's change checked like any change (SDB-33).
- **A document stored under another item's name** is refused: its `id` is read from the document alone before it's
  merged, since merged into ours it would be a concurrent write ours could win, unseen (found in S2).
- **One bad item doesn't stop a sync:** it's refused and reported, the others merge, and it isn't pushed over, since
  the transport's copy may hold changes this replica lacks.
- **No item text in commit messages** or in the index's file names; and no application name in the store's path,
  which is a hash of it (§4.1).
- **A database's record** (§3.6) comes from the remote like any item, with a sync's checks. Anyone who can push can
  delete a database for every replica: its items are set aside, never removed, and anyone can restore them; what a
  replica hadn't pushed is pushed set aside first. A field that doesn't read is left out, and the record's size is a
  document's, capped. A set-aside document gets a sync's checks too, and one that fails is refused and reported.
- **The schema, once in the database** (ADR-004), comes from the remote too: anyone who can push can set a version
  for every replica. Its document gets a sync's checks and a size cap; a version whose lens doesn't lead from its
  parent, or uses an operation sidedb doesn't know, is refused, and reads go on under the last good one. A version
  never rewrites data, so a bad one is undone by another. Field names and defaults in it are data, as item text is.
- **The store's folder** is in the clone's git folder, which only the clone's user writes: sidedb trusts it as it
  trusts the clone itself. It is never committed or pushed, so nothing in it reaches another replica except through
  a sync's checked documents.
- **Its dependencies:** `loro` and `rusqlite` (bundled SQLite), through `cargo deny`.
- **CI:** the ref triggers nothing.

## 6. The crate in public

- **Its own repository,** `solo-swe/sidedb`, Apache-2.0, on crates.io. Applications depend on it by version.
- **No application in it:** kinds, rules and transports beyond git ref and folder are the application's. Its tests use
  their own kinds.
- **Its API, in one breath:** `Store::open_in_repository(repo, name, schema)` (or `Store::open(folder, schema)`
  without git; §4.1, ADR-002), `get`, `put` (a change: fields, links, a message),
  `query`, `links_of`, `search`, `history`, `sync(transport)`, `export`. Plus the `Transport` trait and the hooks.
  As built (S11), also `Store::open_read_only`, `derived`, `events`, `event_counts` and `trim`; and (SDB-21)
  `GitRepository` with `databases` and `export`, which read a git ref's database without a store (§4.4). And
  (SDB-28, SDB-29) `KindSchema::version` and `writable_from`, `Hook::migrate`, `Item::schema_version`, `Commit::schema_version`, and the
  errors `NewerItem` and `MigrationWrite` (§2.6). And (SDB-32, SDB-33) `GitRepository::log`, `database_at` and
  `past_state`, `Store::revert_to` and `revert_item`, and `Commit::id` (§4.5). And (SDB-35, SDB-36)
  `Store::watch`, `watching`, `sync_if_due`, `Update` and `Notice`, over `Store::changes`, `sync_through`,
  `SyncPolicy`, `Since`, `Cursor`, `Changes`, `ItemChange`, `ChangeSource` and `SyncStatus` (§3.5). And (CR-25)
  `Store::databases_in_repository`, `delete_in_repository` and `restore_in_repository`, `DatabaseSummary`, and the
  errors `DatabaseNotFound`, `DatabaseDeleted` and `DatabaseNotDeleted` (§3.6); `GitTransport::for_database`,
  `GitRepository::last_sync_of` and `GitRepository::database`, by the database's name (§3.2).
- **Documented** for others: the model, the merge, the trimming rule and the encoding caveat (§4.3).

## 7. Implementation, in order

Step 1, the spike (ATM-1065), is done: its report says go. These tasks are this repository's task list
(`.agentic-task-manager/`, managed with atm), created with it.

### 7.1 What the spike changed in the plan

| Finding (the report's section) | Where it lands |
|---|---|
| Concurrent writes are found from Loro's history as JSON, one call per side, only for items changed on both sides (*What held*) | S5 implements exactly that, the spike's check its first test |
| The kept value of a concurrent write is arbitrary: the higher Lamport time, then the higher peer ID (*What it settles* 1) | S6's hook gets every concurrent write; the application's rules decide |
| An edit from before a trim is refused whole, the document unchanged (*What it settles* 2) | S7 trims only behind every replica's recorded version, and reports a refused import as a replica too far behind |
| `decode_import_blob_meta` refuses a bad blob before any import (*What it settles* 3) | S5 runs it on everything a pull brings, then imports; S9 fuzzes both |
| The SQLite file is twice the snapshots: the text is in the snapshot and in FTS5 (*Measured*) | S4 decides between FTS5's own copy and an external-content table, measured |
| 10,000 items: writes in 226 ms, queries under a millisecond, a 40-item sync in 7 ms (*Measured*) | No change to §4.1's option C |
| The git transport, Windows and fuzzing weren't covered (*What it didn't cover*) | S10 measures the transport's costs; S1's CI runs on Windows; S9 fuzzes |
| The five checks (*The spike's code*) | sidedb's first tests (S2, S5, S7, S9), against its API |

### 7.2 The tasks (S1 to S11)

| | Task | What it is | Done when | After |
|---|---|---|---|---|
| S1 | **The skeleton** | on A0's repository: the workspace, README with the model (§2), CI on Linux, macOS and Windows, `cargo deny`, `loro` pinned at an exact version (§4.3) | an empty crate is green on all three | A0 |
| S2 | **Items and their documents** | the item (§2.1: a UUID v7, a kind set once, fields, links), the value types (scalar, text, list, counter), kinds and schemas with unknown fields carried through (§2.3), a fresh random peer per process (§3.4); `get` and `put` | the spike's *text merged* and *a deletion merged* pass on sidedb's API | S1 |
| S3 | **The local store** | §4.1's option C: one SQLite file with the documents' snapshots and pending updates; a write is one transaction, documents and index together; `Store::open(path, schema)` | a crash between a document and its index rows can't happen (a test kills a write midway) | S2 |
| S4 | **The index** | fields, links both ways and FTS5 search (§2.4), rebuilt from the documents when missing or older; `query`, `links_of`, `search`; the FTS5 copy decided by measuring (§7.1) | 10,000 items queried under a millisecond, as in the spike | S3 |
| S5 | **Sync and the folder transport** | the `Transport` trait; pull, merge and push by version vectors (§3.1); every blob checked before its import; concurrent writes found from both sides' history (§3.3); caps on a document's size and a pull's total (§5); the folder transport | the spike's *concurrent writes found* and *a corrupt blob refused* pass between two stores sharing a folder | S4 |
| S6 | **Derived data** | the hook after every write and merge, with the merge's concurrent writes (§2.5); the `events` table; a query over time windows and buckets | a test kind's derived field and events come out the same on two replicas and after an index rebuild | S5 |
| S7 | **History trimmed** | §4.2: each replica's last version recorded, a shallow snapshot only behind all of them, over 1 MB or on demand, a replica unseen for 90 days dropped and said so | the spike's *shallow snapshot, then sync* passes, and a too-old edit is reported, not lost silently | S5 |
| S8 | **The encoding policy** | §4.3: fixtures written by each pinned Loro version, read by every upgrade in CI; the writing version recorded; a newer one refuses to write and still reads | CI reads the fixtures; a store marked by a newer Loro is read-only | S2 |
| S9 | **Fuzzing the import** | `cargo fuzz` targets for a document's import and a pull's blobs (§5) | a 5-minute run on each target without a crash or an unbounded allocation (longer runs by hand, at most 15 minutes) | S5 |
| S10 | **The git-ref transport** | §3.2: the fan-out tree and `store.json`, pull by tree diff, push by compare-and-set under the clone's lock, retries, offline, a rewritten or deleted remote ref (§5); integration tests on real git; the costs the spike didn't measure (a commit for a sync of 1, 20 and 1,000 items, the tree diff) | two clones of one bare repository converge, offline edits included, on all three platforms; a sync with nothing new costs one remote query and writes nothing | S5 |
| S11 | **Export and the first release** | `export --json` (§4.4), `history`, the docs others need (§6: the model, the merge, trimming, the encoding caveat); version 0.1 on crates.io | published, with the user's approval | S6 to S10 |

```mermaid
flowchart LR
  A0["A0 (atm's ATM-1066)<br/>the repository, sidedb 0.0.0"] --> S1[S1 skeleton] --> S2[S2 items] --> S3[S3 local store] --> S4[S4 index] --> S5[S5 sync, folder]
  S2 --> S8[S8 encoding]
  S5 --> S6[S6 derived data]
  S5 --> S7[S7 trimming]
  S5 --> S9[S9 fuzzing]
  S5 --> S10[S10 git ref]
  S6 & S7 & S8 & S9 & S10 --> S11[S11 0.1 on crates.io]
```

## 8. Decisions

1. **The name:** sidedb (Hakan, CR-422). Free on crates.io and as `solo-swe/sidedb` on 2026-12-15. Two small personal
   GitHub repositories use the name (`Viesha/sidedb`, last changed 2022, and `Parkchansik/sideDb`, 2023).
2. **One document per item** (§2.1, CR-422).
3. **The index:** SQLite with FTS5 (§2.4, CR-422).
4. **What changed, and when to sync** (§3.5; Hakan, in chat on 2026-12-16): sidedb schedules syncs, inside one
   long-polling call every application uses, short-lived or not, with no thread of its own. `Since::Now`, an opaque
   cursor, and the remote's commit reported beside it, never as it. Replaces "syncing is the application's to
   schedule" (§3.1).
5. **sidedb keeps the store** (§4.1; Hakan, in CR-25 on 2026-12-16;
   [ADR-002](adr/ADR-002-sidedb-keeps-the-store.md)): an application names a repository, never a file; the place is
   a hash in the clone's git folder, and its contents are no API. Replaces "the application's folder" of §4.1
   (`.git/atm/items.sqlite`) and `Store::open(path)` on a file.
6. **Deleting and restoring a database are changes like any other** (§3.6; Hakan, in CR-25 on 2026-12-16;
   [ADR-003](adr/ADR-003-deleting-and-restoring-a-database.md)): `sidedb deletedb` and `restoredb` by the database's
   name, carried by sync; a deletion sets items aside and never removes them, so it can be undone, and nothing in
   sidedb purges data. `sidedb listdbs` lists the clone's databases by name (`--include-deleted` the deleted ones);
   `export` and `log` keep reading the shared refs.
7. **The schema lives in the database, and sidedb migrates by lenses** (§2.6; Hakan, in CR-25 on 2026-12-16;
   [ADR-004](adr/ADR-004-the-schema-lives-in-the-database.md)): the schema is a synced chain of versions, set with
   `setschema`; each change is a declarative, bidirectional lens (add, drop, rename, convert), not additive-only;
   items are translated on read, never rewritten, so sidedb works without an application. Replaces §2.6's migrations
   by application code.

What sidedb's first ADR ([ADR-001](adr/ADR-001-the-model-sync-and-storage.md)) records:
- sidedb's model (§2) and its sync (§3), with Loro as the merge.
- Concurrent writes found from Loro's history, and handed to the application's rules (§3.3).
- No archive: history trimmed behind every replica's version instead (§4.2).
- The encoding policy (§4.3).
