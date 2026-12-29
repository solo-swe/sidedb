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
- **Derived data:** the schema's expressions compute it after every change and every merge, never stored in the
  documents.
- **Sync:** push, pull and merge, scheduled by sidedb. A database syncs through a git ref, so a repository's data
  travels with it without ever being in its working tree. Unit tests sync replicas in memory.

```mermaid
flowchart TB
  App["an application (atm, …)<br/>its schema"] --> R
  Cmd["the sidedb command"] --> R
  subgraph crate["sidedb"]
    R["Repository: GitRepository, InMemoryRepository"] --> S["Database: items, schema, events, changes"]
    S --> D[(items: one Loro document each)]
    S --> I[(local index: fields, links, text, derived)]
    S --> Y[sync: push, pull, merge]
    Y --> T1[git ref]
    Y --> T2[in memory, for unit tests]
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
- **The data isn't readable with plain git tools:** sidedb reads it, and prints it as JSON (§4.4).

## 2. The data model

### 2.1 Item

| Part | What | In the Loro document as |
|---|---|---|
| `id` | a UUID v7: unique without coordination, ordered by creation | the document's identity (its file name in the git ref) |
| `kind` | the application's name for what it is (atm: `task`, `review`, `comment`) | a field set once at creation, never changed |
| `fields` | key → value | a map, one entry per field |
| `links` | typed edges to other items: `(rel, target, attributes)` | a map of link ID → link, so two replicas adding links both keep theirs |
| history | who changed what, when | Loro's changes: peer, Lamport clock, dependencies, timestamp, message |
| created, last updated | who wrote the item first and last, and when (SDB-39) | `created` and `updated` in the `item` map: `{at, name, email}` |

**Who wrote it, and when** (SDB-39). A database writes as an **author**, a name and maybe an email:
`Database::with_author`, `RepositoryOptions::author` (`--author`), or the clone's git `user.name` and `user.email` for
a `GitRepository`. A database whose author mode is name-only (`AuthorMode::NameOnly` in its `Settings`,
`sidedb db update --author-mode name-only`) records the name alone. Every write records it with the clock's time in
UTC milliseconds, twice:
- in the item: `created` is set once, by the write that creates it, and `updated` by every write. They are map
  values, so a merge keeps one of two concurrent writes' `updated`, the same on every replica, and a trim (§4.2) keeps
  both, being state. `Item::created_by`, `created_at`, `last_updated_by` and `last_updated_at` read them; an item
  written before SDB-39 reads none until its next write;
- in the revision: its message starts with a line `sidedb:by {"at":…,"email":…,"name":…}`, the application's
  message after it. `Items::history` reads each revision's author and time from it, and what it changed from the
  revision's own operations (`ItemRevision::changed`: the fields, named at the database's schema version, `links` and
  `deleted`; none once a trim dropped the state before it), so a history costs in proportion to its length (SDB-65). `sidedb item history <ID>` prints them.

Writes of one millisecond with one message may fold into one commit, as Loro folds them (before, it was one second).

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
application's rule, which it keeps when a merge brings a clash.

### 2.3 Kinds and schemas

The schema declares each kind (`KindSchema`):
- its fields, each with a type (§2.1) and whether it's indexed or searched;
- its link relations, and what a link may point to;
- its derived fields and events, as expressions sidedb evaluates (§2.5, ADR-005);
- its rules settling concurrent writes to a scalar field (`KindSchema::resolve`, §3.3), expressions too.

sidedb validates writes against the schema. An unknown field from a newer version is kept and carried through, never
dropped, so an older application doesn't erase a newer one's data.

The schema lives in the database as a chain of **versions**, each a lens from the one before, and an item reads at
the reader's version whichever wrote it (§2.6).

### 2.4 The index

A local index per replica, never synced. It's rebuilt from the documents whenever it's missing or its version is
older. It holds:
- each item's kind, its indexed fields and its tombstone, for lists and filters (atm: `kind = task and status in
  (todo, in_progress) and sprint = S`);
- links both ways, so "what depends on this item" or "the comments of this review" is one lookup;
- full-text search over the searched fields: a text, a string, or a list (index format 10, SDB-71). A list is one text
  of its strings, and of its maps' strings under the key the schema names (`KindSchema::search_entries`), with a
  private-use character between two entries, a word of its own to FTS5, so no phrase matches across them;
- the derived data (§2.5);
- each document's version, so a sync updates only what changed;
- for each item, the version of the document its rows were read from (index format 5, SDB-26);
- who created each item and who last updated it, and when (index format 6, SDB-39, §2.1), for
  `Query::created_by`, `last_updated_by`, `created_between` and `last_updated_between`, and to order by either time
  (`Query::order`; items that record no time come last).

**A long list is read a page at a time** ([ADR-009](adr/ADR-009-pagination.md), SDB-64): `Items::list` returns a `Page`,
the query's first items, as many as its limit, and the `Position` the rest starts after (`Query::after`), which is the
last item's time and ID. Each order seeks to it in an index of its kind's items (index format 9), so a page costs the same
wherever it starts. A list by time is two statements, the items with a time and then those without, as SQLite can't read
one order of both from an index. A search (`Items::search(&SearchQuery)`, SDB-67) returns a `Page` too, of 1,000 matches
unless its limit says another. Its position is how many matches were read, with a hash of the text, as a match's rank
moves with every write; each page ranks every match, so each costs what the first does. `SearchQuery::kind` (SDB-70)
keeps a search to one kind inside the query, so its pages are full; the kind is then in the position's hash too.

**A kind's fields are one row per item** ([ADR-011](adr/ADR-011-query-indexes.md), index format 12, SDB-78): each kind with
indexed or derived fields has a table with a column per field, each with an SQLite index. An indexed list has a row per
element in a table beside them, so `Query::eq` finds an element whole, and `Query::empty` finds the items with nothing in
a field. A query's conditions are all required; `Query::any_of` (SDB-106, [ADR-019](adr/ADR-019-or-in-queries.md)) is one
that takes several, of which any will do. **A list goes by an application's own fields** too (`Order::by`, SDB-79): the schema declares indexes over several
of them (`KindSchema::index_by`), which SQLite keeps, and a page is read from one in steps, each a seek. An order no index
fits sorts. SQLite has no statistics on a store, so `src/store/index_plan/list.rs` chooses what a list is read from: a
filter few items match, or else the order's index. **`Items::count_by`** (SDB-80) groups a query's items by a field's
values, or a list's elements, in one statement, and counts those with nothing in it in another.

**SQLite with FTS5** (settled, CR-422), through `rusqlite` with its bundled SQLite: one file, with queries. The spike
measured queries under a millisecond at 10,000 items, and full-text in 2 ms at 50,000. The store's rules reach it through
a trait of the crate's own, `Storage`, and all SQL is behind it ([ADR-013](adr/ADR-013-the-store-reaches-sqlite-through-a-storage-trait.md)).

**FTS5 contentless** (decided in S4, by measuring): the search table keeps the words' index but not the text, which
the documents already hold. On 10,000 items like the spike's, the file is 15.3 MB against 21.2 MB with FTS5's own
copy, and a search is as fast once its segments are merged (0.34 ms), which a rebuild does. What it gives up is
FTS5's `snippet()` and `highlight()`: an application that wants them builds them from the item.

### 2.5 Derived data

sidedb derives after every local write and after every merge, for each item that changed and the items linked to it,
by the schema's expressions (ADR-005). It writes into the index, never into the documents, because derived data is a
function of the data and must never conflict. There are three levels:

1. **An item's derived fields** (atm: a task's ready or blocked, from its dependencies' statuses through links; a
   review's open comments).
2. **Events,** one row each in the index's `events` table: `(time, item, kind, actor, subject, group)`, the facts
   timelines and statistics are built from (atm: a task created, started, done; a review opened, decided). The
   schema's event rules derive them (`KindSchema::event`, `EventRule`). `subject` is the text a timeline
   shows (the item's title); `group` is what they are counted and filtered by (atm: the task's sprint), a name taken
   from analytics tools (Segment's and Amplitude's group; Activity Streams and xAPI call it context). Before 0.2,
   `subject` was `what`, and atm put the sprint there, then read every event of a kind to group them itself (SDB-47).
3. **Aggregates over many items,** kept up to date as events arrive, or queried from the events table with its
   indexes (by time, item, actor, kind, group) (atm: throughput, cycle times, burndown, the project and agent
   timelines). `Events::count` counts the events a query matches in time buckets; with `EventQuery::by_group` it
   counts every group's at once, so a sprint's counts and its burndown are one indexed query each. A count or a sum
   over the items linking to an item, kept as a field of it, is an aggregate
   ([ADR-008](adr/ADR-008-aggregates-over-linking-items.md), below). Measured on Linux
   (`cargo bench --bench index`, "events"), 10,000 tasks in ten sprints, 5,000 of them done: one sprint's done a day,
   84 µs; every sprint's at once, 1.1 ms; one sprint's read whole and grouped by the caller, as before, 1.7 ms.

**Events come from the data, not from Loro's history.** Loro's history is trimmed (§4.2), and an index is rebuilt
from the documents whenever it's missing. A timeline read from the change log would lose its past at the first trim,
and every replica would show a different past. So everything a timeline needs is kept in the items themselves (a
status's time and actor, a list of notes), and the schema's event rules turn that into events. A rebuilt index has the
same events on every replica.

sidedb gives the event table, derivation after every change, and a query over time windows and buckets
(`Events::list`, `Events::count`). A long timeline is read a page at a time (`EventQuery::limit` and `after`,
[ADR-009](adr/ADR-009-pagination.md)), oldest or newest first (`EventQuery::newest_first`): a page of 50 from the middle
of 5,000 events of a kind takes 47 µs, and all of them 1.9 ms. An event's position is its time, its item and which of
the item's events at that time it is, never its row's number, which changes when the item is derived again.

A merge's **concurrent writes** (§3.3) are settled by the schema's rules (`KindSchema::resolve`), each choice written as
a normal change; one no rule settles is listed (`Database::clashes`) and comes out of the changes feed
(`Update::Clashes`, §3.5) for a person to settle (atm's `conflicts`).

**As built (S6):**
- Deriving runs in the write's or merge's transaction for each item it changed and every item one link away, before
  or after: a link removed derives its former target again too. Deeper chains are the application's to express
  through what each item holds.
- What deriving costs follows what derives (SDB-43, SDB-44). An item written or merged is always derived again. An
  item one link away is derived again only when its kind's expressions read `neighbors` and what they read of one
  changed: setting the schema analyzes each kind's expressions for the neighbor fields they read by name (followed
  through `filter`, `map`, `exists`, indexes, conditionals and concatenation), and whether they read
  `last_updated_at` or `last_updated_by`. An expression that uses a neighbor in a way the analysis doesn't follow (compares it
  whole, iterates its fields, indexes them by a computed name) reads all of it. A write's change is what its item held
  before against after, at the store's version: the fields that differ, its stamps, and its links, tombstone and
  being new here, which every neighbor reading `neighbors` sees. A neighbor's kind comes from the index, so one that
  needn't be derived is never loaded. Only the items written or merged have their neighbors derived again, never a
  former target's. So a task linked to a sprint of thousands costs a write as much as an unlinked one, unless the
  sprint reads what the write changed, and then only the sprint is derived again.
- Derived fields a kind declares (`KindSchema::derived`) go into the index's field table, so a `Query` filters on
  them, and every `Item` carries them as the index holds them (`"derived"`, a bool as 0 or 1).
- Events are replaced whole for each item derived again. `Events::list` and `Events::count` (fixed-width buckets) read
  them.
- **Aggregates (SDB-51, [ADR-008](adr/ADR-008-aggregates-over-linking-items.md)):** a kind's count or sum over the
  items of one kind linking to its items by one relation (`KindSchema::aggregate`, `Aggregate::count`,
  `Aggregate::sum`, `.when`; `"aggregates"` in a kind's JSON; `add_aggregate` and `drop_aggregate` in a lens). Each
  linking item derived gives its parts, read from it alone, into the index's `aggregate_parts` table, replacing its
  earlier ones (one per target, however many links; none when deleted). The totals of every target whose parts
  changed, before or after, are summed again in SQL from the table's index and written into the field table, where
  they read and query as derived fields; a target derived for itself has its totals too, 0 with no parts, and one
  this replica doesn't have yet waits with its parts. The target is never derived again for an aggregate. An integer
  sum too large for 64 bits is a double rather than a failed write. Measured (`cargo bench --bench index`, a sprint
  of 2,000): a task's status change with five counts, 1.17 ms; with one count over `neighbors`, 28 ms; with nothing
  kept, 0.92 ms.

**Expressions in the schema (SDB-38, [ADR-005](adr/ADR-005-derived-fields-as-expressions-in-the-schema.md)):**
- A kind's derived fields and events are [CEL](https://cel.dev) expressions the schema holds (`KindSchema::derived`,
  `KindSchema::event` with an `EventRule`; in a lens, `derive`, `add_event`, `drop_event`). sidedb evaluates them
  itself, after every write and merge, for the items above, so every program that opens the database derives them,
  the `sidedb` command included.
- An expression reads `item` (`id`, `kind`, `deleted`, `fields` by the version's names: a text as a string, a list as
  a list, a counter as a double) and `neighbors` (`edge {rel, from, to}` and `item`). A field holds the result when
  it's a boolean, a number or a string; an event is derived when `when` is true and `time` an integer.
- `Schema::update` (`sidedb schema update`) and `Repository::create` with a first schema (`sidedb db create
  --schema`) check every expression they set (§5). Every database compiles them with the same limits, once per
  version, and holds each evaluation to an iteration budget.
- The index's signature names the engine (`cel 0.16.1`) when the schema has expressions.
- The derived data guide (`docs/SideDBDerivedDataGuide.md`) is the user's reference: every function, each with an
  example a unit test runs against the guide's sample.
- `Expression::check` refuses a call to a function CEL's standard library lacks wherever it is in the expression (by
  walking the parsed expression), and a name that is neither `item`, `neighbors` nor CEL's when a trial run on an
  item with no fields reaches it.

### 2.6 Schema versions

An application changes its schema over time: it renames a field, adds one, drops one, turns one owner into a list of
them. Replicas running the older application go on editing and syncing for weeks. Since
[ADR-004](adr/ADR-004-the-schema-lives-in-the-database.md) (CR-25), the schema is data in the database, and sidedb
translates items between its versions when it reads them, never rewriting them.

#### The chain of versions

- **Where:** in the database's record (§3.6, `ItemId::DATABASE`), one field per version, `schema:<id>`, its value the
  version's JSON. The record syncs like an item, and a field only accumulates, so every replica ends up with every
  version.
- **A version** is either the first kinds, `{"kinds": {...}}` (each kind's fields and types, links, what is indexed,
  searched and derived), or a lens after a parent, `{"parent": "<id>", "lens": [...]}`. Its id is 32 hex digits:
  two 64-bit FNV-1a hashes of its JSON. A version is at most 64 KiB.
- **The application's schema** is the same chain of `SchemaChange`s: `SchemaChange::first().kind(...)` is its first
  version, and each `SchemaChange::new(lens)` one more, after its parent (`SchemaChange::parent`). An application
  ensures them at each start with `Schema::update`, which adds nothing for a version the database keeps already, and
  opens at its own with `Database::at_schema`. A database opened without a version reads and writes at its head, the
  greatest id when concurrent changes made several.
- **Adding one:** `Schema::update(&SchemaChange)`, `Repository::create` with a first schema, and
  `sidedb schema update <file>` or `sidedb db create <name> --schema <file>` (`SchemaChange::from_json`). A lens that
  doesn't apply to its parent is refused (`Error::LensRefused`, naming the operation); a lens without a parent follows
  the head (`Error::SeveralSchemaHeads` when there are several); kinds given with a lens must be what it leads to
  (`Error::SchemaMismatch`).

#### The lens

| Operation | Forward | An older reader |
|---|---|---|
| `add_kind`, `add_field` (with a default) | absent reads as its default | not seen, carried through |
| `drop_kind`, `drop_field` (with a backwards default) | not seen; the data stays | what it last held, or the backwards default for an item written without it |
| `rename_kind`, `rename_field` | a new name for the same physical key | the old name |
| `convert_field` (a mapping each way) | the other key, mapped | its own key, mapped back |
| `add_link`, `drop_link`, `index`, `unindex`, `search`, `search_entries`, `unsearch`, `derive`, `underive` | the kind's rules and the index's | — |

- **Physical keys:** a field's data is under the name it was created with, and a rename keeps it. A kind keeps its
  physical name too, recorded in each item at creation. A field added or converted under a name the kind already used
  gets a key of its own, `<name>~<the version's first 8 hex digits>`, so a new field never reads an old one's data.
- **Mappings:** `wrap` (a scalar to a list of it) and `head` (a list to its first), between a scalar and a list; a
  `table` of values each way between two scalars, a value it lacks kept as it is. Text and counters can't be
  converted: their merges (character by character, a sum) have no mapping.
- **A converted field** keeps its lineage: the keys it had, each with its type and mappings. Reading resolves along
  it, oldest first: a newer key holds the value when its backward mapping gives what the older keys resolved to
  (it was written after them, or with them); otherwise the newer key is stale and the value is the older one mapped
  forward. A writer first writes its own key when it's stale, then its ops, then every older key, mapped back, so an
  older reader sees the write. A `table` that isn't one-to-one can lose the difference: the lens's author chooses.
- **Refused** when the lens is built or applied, naming the operation: a kind or a field that isn't there or already
  is; a default for a field that isn't a scalar; a conversion whose mappings don't fit its types; setting an
  indexed, searched or derived name that is so already, or unsetting one that isn't.

#### Reading and writing

- **Every item records the version it was last written at,** in its document's `schema` map, `version`: the writer's
  version id. `Item::schema_version` and the item's JSON's `schema_version` read it; a value that isn't a version id
  reads as none.
- **Read:** the document's fields by physical key, translated to the reader's version: each field the
  kind has at that version, by its key or along its lineage; a missing field its default, then a dropped field's
  backwards default; a key the version doesn't know passed through as it is (§2.3). An item of a kind the version
  doesn't have reads as the document holds it.
- **Write** (`Items::create`, `Items::update`): the change is checked against the writer's version and applied to the
  physical keys. An update is made from the version of the item it names, not from the latest (§3.3).
- **The index** is built by the database's version's names; the version is part of its signature, so a database
  opened at another version rebuilds it.
- **Concurrent writes** (§3.3) are reported by the reader's names; a converted field's older keys aren't reported
  again.
- **A newer version's item** reads, and may be written, at the reader's own version; its `schema_version` names the
  version that wrote it.

#### What a remote can send

The chain comes from the remote with the record (§5). A version is left out and counted as unreadable when it doesn't
parse (an operation a later sidedb added, or a form a format change before 1.0 dropped), when its name isn't its JSON's hash, or when its kinds can't be
reached: its parent missing, or a lens on its path that doesn't apply. A database whose chain has any reads and never
writes (`Error::UnreadableSchema`), and every version it keeps has its kinds, so neither the open nor a read can fail on
the chain.

#### Tests (CR-25)

- **Unit and database** (`schema/tests.rs`, `store/database_tests.rs` and the others): every lens operation and each refusal; fresh keys;
  kind renames; every mapping; reading a converted field along its keys in each order of writes; older values written
  back; translation with defaults, dropped defaults and unknown keys; version ids and JSON in both shapes, malformed,
  too large; chains with forged names, unreadable versions, orphans, refused lenses and loops; opening, publishing
  once, refusing a schema off the chain; renamed kinds and text fields; converted fields read at either version.
- **Property** (`merge_props.rs`, `replicas_at_two_versions_converge_and_lose_no_edit`): an old replica (one owner)
  and two new ones (a list of owners, and a priority) edit, merge and share a file in any interleaving; they converge,
  read the same item, and the old replica's owner is the new list's first.
- **Integration** (`tests/schema_versions.rs`): a file version 1 wrote, read at version 2 by its new names without a
  write; two processes at two versions writing one file, each reading the other's writes by its own names.
- **Over git** (`tests/compose.rs`, `replicas_at_three_versions_converge_and_each_reads_and_writes_at_its_own`): one
  replica stays at 1 while two move to 2 (a rename) and then 3 (a list); all three go on writing.
- **Fuzzing** (`schema_record`): a record with the fuzzer's schema changes and forged versions, pulled and opened
  again at both schemas; the import targets' schema has a lens, so every fuzzed item is read through it.
- **Kept from SDB-28 to SDB-37:** a field both sides set to the same value isn't a concurrent write (§3.3). An item
  that recorded an integer version before ADR-004 (the fixture `versioned.loro`) reads as recording none, and a
  revision message's `sidedb:v<n>` line, which those builds wrote, is left out of `ItemRevision::message`.

#### Formats

Store format 6 has no `remigrate` table and no `version` column in the change log (ADR-004 has no migrations by code),
and a log's `migration` row reads as a write. A store of an earlier format opens and is moved to it.

## 3. Sync

### 3.1 Push, pull, merge

A replica keeps every item's document locally (§4.1). A sync is:

1. **Pull:** ask the remote for its items' versions (version vectors), fetch the updates for every item whose
   remote version has changes this replica lacks, check each blob (§3.3's last point), and import them. Loro's import
   is idempotent and order-independent, so a repeated or reordered pull converges.
2. **Merge:** importing *is* the merge: no three-way base and no merge driver. sidedb then works out the concurrent
   writes (§3.3), settles those the schema's rules settle, derives again (§2.5), and updates the index.
3. **Push:** send every item whose local version has changes the remote lacks.

**Made to run often, in the background.** A write never waits for a sync: it is local. sidedb schedules syncs inside
a database's methods (§3.5), and `Database::sync` syncs right now. Either way a sync with nothing new must be cheap:
the git sync asks the remote for its ref's
commit first and stops there when it's the one last merged, and pushes only when there are local changes. A sync that
fails (offline, rejected) leaves the replica as it was, and the next one picks up.

### 3.2 The git ref

- **The ref:** one ref outside `refs/heads/`, so CI and branch rules don't apply. **sidedb names it after the
  database,** `refs/sidedb/db/<name>`, on `origin`; `git config sidedb.<name>.remote <remote>` names another remote.
  An application names its database, never a ref, as it names no file (ADR-002). A name no git ref can hold is
  refused where a database is created (`Repository::create`).
- **A branch, when the remote refuses the ref** ([ADR-018](adr/ADR-018-a-branch-when-the-remote-refuses-the-ref.md)):
  some hosts take only branches and tags. The database is then kept on the branch `sidedb/db/<name>`, with the same tree
  and history.
  - **Once the branch is there, it is where the database is kept:** every clone finds it in its next sync, and pushes
    there. No clone is told, and no error, status or method names it.
  - **sidedb makes it** when a push of documents to the ref is `[remote rejected]` and lost no race: the same sync pushes
    to the branch. When that is refused too, the sync fails with what the remote said of the ref.
  - **`git config sidedb.<name>.place branch`** chooses it from the start, and `ref` says never to make it. Either way a
    branch that exists is followed.
  - **What the ref holds and the branch doesn't,** written by a clone older than 0.8, is pulled too, after the branch's
    documents, with the same checks and limits. The push that records it is a merge of the ref's commit. The two
    `replicas` files are read as one, the later record of each replica counting.
  - **Its commits' messages end with `[skip ci]`,** which `sidedb log` leaves out.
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
  - `git ls-remote <remote> <ref> <branch>`, the one remote query. When both are still the commits last fetched, nothing
    else touches the remote. Otherwise it's one `git fetch <remote> +<ref>:refs/sidedb/<remote's hash>/<ref>` of what
    moved, forced into that tracking ref, since a rewritten remote ref is merged like any other (§5).
  - `git ls-tree` lists the fetched tree's blob IDs. Each blob's version is read from its header once and cached by
    blob ID in the clone's git folder, so a listing reads only the blobs that changed since: this is the tree diff, done
    by blob ID, so it needs no last merged commit. The store then imports the items whose versions it lacks (§3.1).
    A push adds its own blobs' versions to that cache (SDB-46): the next sync, whichever process runs it, reads none
    of what this replica wrote back. `store.json`, the
    replicas file and the blobs not cached are read by one `git cat-file --batch`.
  - Git's configuration (the database's remote, the git user) is read whole, once
    a sync and once a commit, by `git config --list -z`, not one `git config --get` a key; a remote is one with a
    setting, `remote.<name>.*`, as `git remote` lists them.
- **Pushing** (S10 built it simpler than first planned):
  - The changed items' snapshots, `store.json`, the replicas file and the commit are written by one `git fast-import`
    (SDB-42), fed from memory: no temporary file, and one pack (below git's `fastimport.unpackLimit`, 100 objects by
    default, git unpacks a small push into loose objects instead). fast-import applies no filter, so blobs are byte for
    byte whatever conversions the clone's git config asks for (`core.autocrlf`, a filter in its attributes). The
    commit's tree is the fetched tree with the stored items replaced, so files in the tree that aren't items are kept.
    fast-import puts a commit on a ref: one of its own under `refs/sidedb/push/`, deleted as soon as the commit is
    written. Before SDB-42, each document went to a temporary file for `git hash-object --stdin-paths`, a loose object
    each: a first push of 10,000 items took 57 s on Windows.
  - The commit has one parent, the fetched commit, and a second when it takes in what the ref held beside the branch.
    The replica's unsynced changes are in its SQLite file (§4.1), not in
    a local ref.
  - `git push <remote> <commit>:<ref>`, never forced, is the compare-and-set: a rejection, from another replica or from
    another sync in the same clone, means pull and push again (three attempts a sync; then the items wait for the next
    one). No lock is needed. A push loses either before it starts (git refuses it as not a fast-forward) or during
    it, when another push lands first at the server (`incorrect old value provided`, `cannot lock ref`); both are
    this rejection. Any other refusal, such as a server hook's, fails the sync. The compose tests (`tests/compose/`)
    run three replicas pushing at once through a git server.
  - `store.json` is written on every push. One of a later format or another fan-out is neither read nor written:
    the sync fails, saying to upgrade.
- **Who:** every data commit's committer is sidedb's own identity, `sidedb <sidedb@sidedb.invalid>`, the same on
  every machine, so a sync needs no git user. Its author is who synced: the clone's git user, read as each item's
  author is (§2.1: the name alone where the database is `name-only`), read again at each commit; with no git user,
  sidedb's identity, which `sidedb log` shows as `unknown`. Who wrote an item stays the item's own record. Its message
  is the caller's (`SyncOptions::message`, `sidedb sync --message`), never item text.
- **The git command line,** not a library: no new dependency, and the user's own remotes and credentials. What a
  clone's git config could change in sidedb's own work is pinned (§5): blobs are stored unfiltered, the push
  runs none of the clone's hooks (`--no-verify`), and git never waits on anyone, at a terminal, in a dialog or in a
  console window (§5): a credential git lacks fails the sync, and a credential helper still answers from what it holds.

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

**A first sync of 10,000 items** (SDB-42; `cargo bench --bench sync`, "a first sync"), with a local bare remote:

| | Linux | Windows (the project's VM) |
|---|---|---|
| First push, one `hash-object` of temporary files (before) | 1.05 s | 39 to 64 s |
| First push, one `fast-import` from memory | 0.38 s | 0.9 to 1.1 s |
| A new clone's first pull | 0.79 s | 3.1 to 3.4 s |
| The same, with clashes looked for (SDB-76, §3.3; 0.84 s without, the same day) | 0.98 s | not measured |

The pull's git work is about 90 ms on Linux (fetch 54 ms, one `cat-file --batch` 31 ms); the rest is the store, which
merges each pulled document in a SQLite transaction of its own, 10,000 of them, slower on Windows's file locking and
writes.

The tests check this on what a sync writes, never on its time (`tests/git_costs.rs`): a push of `k` changed items
adds at most `2k + 4` objects to the ref (a blob per item, the trees on their paths, the commit and the replicas file)
whatever the store's size, and a sync with nothing new leaves the ref as it was. That every query is answered from an
index is checked on SQLite's query plan (`src/store/sqlite/index/database_tests/plan_tests.rs`); the query times are measured by
`cargo bench --bench index`.

A snapshot per item rewrites that item's whole blob on every change. git's deltas keep the pack small, and an item is
kilobytes. Storing updates as separate blobs and compacting them now and then is the alternative if measuring shows a
need.

### 3.3 Concurrent writes, found

Loro's map keeps one value when two replicas wrote the same key concurrently, and says nothing about it. It does expose
the history: each change's peer, Lamport clock and dependencies. A **clash** is read from it
([ADR-010](adr/ADR-010-unsettled-clashes.md), `src/clash.rs`), whenever a document is pulled or indexed:
- walk the item's changes, each after those it knew;
- keep, per scalar field, the writes no later write of it knew: its **sides**;
- a field whose sides hold different values has a clash: `(item, field, the kept value, each side's value, revision,
  author and time)`.

So a clash is a state of the item, not an event of one sync: every replica that holds the same changes lists the same
one, with the same `ClashId`, and one that only pulled a merged document too. Nothing about it is stored in the document.
- **Any later write of the field settles it,** made by a replica that held its sides. `Clashes::settle` writes the value
  even when the field has it already (it unsets the field, then sets it, in one revision), and is refused
  (`Error::ClashChanged`) when the clash isn't as the caller saw it.
- **Sides that agree are no clash:** two people making the same correction leave nothing to resolve (SDB-29).
- **The index keeps the clashes found,** in `clash_index` and `clash_sides` (index format 11), so a list opens no
  document. A deleted item's are hidden until it's restored. A replica's own write searches the document again only when
  the index has clashes of the item: its writer knew every change the document holds, so it can only settle one.
- **The search is bounded:** its cost grows with the square of the changes written apart from others, so an item with
  more than 2,000 of them has none listed, on any replica (§5).
- **A document whose changes were all made in a row ends the search early,** from its changes' metadata alone.

**The kept value is arbitrary:** Loro keeps the higher Lamport time, then the higher peer ID, and peers are random
(§3.4). So the schema's rules decide (`KindSchema::resolve`, ADR-006), or a person does (`Database::clashes`,
`Update::Clashes`, §3.5), never the kept value. A sync asks the rules about every clash of a document it pulls, and
writes each choice as this replica's own change, also when the merge kept that value: only a write settles a clash for
every replica. Text and lists have none of these: they merge.

**Two writers on one device** ([ADR-016](adr/ADR-016-an-update-is-written-on-the-revision-it-read.md)): an update names
the version of the item it was made from (`Item::version`, an `ItemVersion`: the last revisions of its history). When
that isn't the latest, `Items::update` checks the document out at it, writes there as a new peer, and merges, all in one
transaction, so the history says what the writer knew. The merge is searched for clashes as a pulled one is: a rule
settles what it can, and when the write is a side of any other, nothing is written and `Error::Conflict` has them. The
version an update returns knows its own write, and not what it was merged with. A version the document doesn't hold is
refused (`Error::UnknownVersion`). `create`, `delete`, `restore`, `revert` and `Clashes::settle` name none: they say what
they replace, or replace nothing.

**Every blob is checked before its import:** `LoroDoc::decode_import_blob_meta(bytes, true)` reads a blob's header and
checksum without a document, and refused every bad blob the spike gave it; an import that fails leaves the document as
it was.

### 3.4 Peers

A Loro peer ID is a random 64-bit number. Two writers sharing one corrupts a document. Each process that writes takes a
fresh random peer ID: never stored, never shared. An update made from an earlier version than the latest (§3.3) takes one
of its own: the process's may have written since that version, and one peer can't write twice from one point. Many short-lived peers make each document's version vector longer,
which history trimming (§4.2) shortens.

### 3.5 What changed, and when to sync

Every application needs two things: to learn what changed (a page to redraw, a command's "3 new since you last
looked"), and a schedule for syncing (every so often, soon after a write, backing off while offline). Each would
rebuild both. **sidedb does both, for every application** (ADR-006): a database syncs on its own schedule, inside its
methods, and one feed says what changed.

```rust
use sidedb::{ChangesQuery, Database, Update};

for update in db.changes(&ChangesQuery::new().follow())? { // waits for each next change, syncing when one is due
    match update? {
        Update::Reset { .. } => page.clear(), // every item follows, as Update::Item
        Update::Item { item, .. } => page.put(&item),
        Update::Removed { id, .. } => page.remove(id),
        Update::Clashes { item, clashes, .. } => page.flag(item, &clashes), // all it has now: let a person look
        Update::Refused { refused, .. } => page.refused(&refused),
        Update::SyncFailed { failure, .. } => page.status(&failure.message),
        Update::SyncRecovered { time, .. } => page.synced_at(time),
        _ => {} // non_exhaustive: a later sidedb may add an update
    }
}
```

- **Every method syncs first when a sync is due** by the database's schedule (`SyncPolicy`), so an application never
  needs to sync a database itself.
- **Asked to sync** ([ADR-012](adr/ADR-012-opening-creating-and-syncing-a-database.md)): `Database::sync` syncs if a
  sync is due, and `Database::sync_with` with `SyncOptions::now` whether one is or not. They return the full
  `SyncReport`, `None` when none was due, and an error when the remote fails. `Repository::sync` and `sync_with` do it
  for every database the repository keeps and every one its remote shares. A database set to sync only when asked
  (`SyncMode::Manual`, in its `Settings`) syncs only through those.
- **A handle that syncs only when asked** (ADR-012): `repo.database_with("tasks").sync(SyncControl::Manual).build()`. It
  is the handle's own choice, so no setting changes, and other handles and processes sync the database as they would. No
  method of it syncs, nor a feed it follows, nor its drop; its writes are pending until it is asked or another handle
  syncs. It still brings the database in line with its record (§3.6).
- **A batch** (ADR-012): `Database::batch` runs a closure during which no method of the handle syncs, then syncs once
  if a sync is due, also when the closure failed. Other handles aren't held back, and it isn't a transaction: each write
  is saved by itself.
- **A write no sync pushed is due at once** for `Database::sync`, and when a managed handle is dropped: a short-lived
  command pushes its own write before it exits, one push per writing command, what a person running it expects. A command
  that ran in the last minute and wrote nothing costs nothing.
- **A long-running application** follows the feed (`ChangesQuery::follow`), on a thread of its choosing. **sidedb
  starts no threads:** no `spawn`, no `stop`, no channel lifetimes; the caller's thread waits. Writes made through
  another handle or another process on the same database come through the feed like its own (below).
- **Local work that can't wait for the remote** ([ADR-015](adr/ADR-015-local-work-does-not-wait-for-a-sync.md)): the call
  that finds a sync due runs it, and waits for the fetch and the push; so does dropping a managed handle with writes no
  sync pushed. An application that can't wait follows the feed with a managed handle on a thread of its own, which
  syncs, and reads and writes through manual handles, which never do. No lock is held while a sync waits.
  A managed handle called during another one's sync goes on without a sync of its own (below).
- **A failed sync doesn't fail the call:** a `TransportError` (offline, a rejected push, a remote refusing) is recorded
  in the database's status (`Database::status`, a `DatabaseStatus` holding its `SyncStatus`) and comes out of the feed
  as `Update::SyncFailed`; local changes still come. Only the database's own errors are `Err` (SQLite, a malformed
  document, a store a later Loro wrote).

**The feed.** `Database::changes(&ChangesQuery)` returns an iterator of `Update`s, each at a `Cursor`:
- **Its query:** `ChangesQuery::new()` reads every item as it is now, then ends; `.since(cursor)` reads what changed
  after a cursor instead; `.kind(k)` only items of `k` and their clashes (refusals, and how syncing goes, come
  whatever their kind); `.follow()` goes on, waiting for each next change; `.timeout(d)` is the longest it waits.
- **`Update::Reset`:** forget what was read; every item follows as `Update::Item`, then the clashes there are. First without a cursor, and for a
  cursor the database lost track of (from another copy, or older than its log keeps). So an application never writes
  its own initial load.
- **`Update::Item { item, sources }`:** an item as it is now, new or changed, read at the database's schema version
  (§2.6); a deleted one has its tombstone. `sources` says where its changes came from (`ChangeSource`: a write, a
  pull, a resolve), each once, latest first, so a page can mark what came from elsewhere.
- **`Update::Removed { id }`:** an item the database no longer holds, set aside by its deletion (§3.6).
- **`Update::Clashes { item, clashes }`** (ADR-010): the item's unsettled clashes as they are now, all of them (§3.3),
  after the item's own update, when they changed; none once the last is settled or the item is deleted. An application
  replaces what it shows for the item. After a reset, once for each item that has some.
- **`Update::Refused { refused }`:** a document a sync didn't take from the remote, and why (§5).
- **`Update::SyncFailed { failure }`:** syncing fails: said when it starts failing, and again when it fails otherwise;
  a retry that fails as the last did says nothing.
- **`Update::SyncRecovered { time }`** (SDB-74): a sync succeeded, at `time`, after a failure this feed said; once. A
  following feed says both at once, whichever process synced: its wait ends when syncing is no longer as it last said,
  its own sync just before the wait included. A feed remembers only what it said itself, so an application that starts
  again reads `Database::status` first. A write that was pushed has no update: `SyncStatus::pending_writes` says it.
- **Updates that came together share their cursor:** an application keeps it once it handled the last of them.
- **The cursor is opaque:** the database copy's replica ID and a sequence number, raised by every write, merge and
  resolve, in its file. It is never a git commit ID: a local write has no commit until the next push, and one sync is
  many steps (a pull, merges, a push). It reads and writes as text (`Display`, `FromStr`), for a command that keeps it
  between runs (`sidedb changes --since CURSOR`).
- **`Database::cursor()`** (SDB-83) gives the cursor after the latest change, read from the end of the log with no item
  loaded: a stamp an application compares to tell whether an answer it served still holds, or where a feed starts from
  now. It is taken before what it stamps is read, so a change in between makes the stamp old, never wrong.
- **The database's own record moves the cursor too**: a schema version, set here or pulled, can rename what an answer
  shows, and a deletion of a database that holds nothing has no item's row to tell it. It has a row in the log under the
  nil item ID, for which the feed gives nothing. One set here is a write no sync pushed yet, as an item's is.
- `SyncStatus::last_revision` is in the status, not the cursor: a page can show it, and link it to `sidedb log` or
  `Database::at` (§4.5).

**The change log.** A table in the store file, written in the same transaction as the change it records:
- `change_log(seq INTEGER PRIMARY KEY AUTOINCREMENT, item, kind, deleted, source, reason, time, clashes)`: a row per item
  a write, a merge or a resolve wrote, and a row per refusal (`source` refused, `reason` the refusal). `AUTOINCREMENT`,
  so a number is never used twice, also after rows are trimmed. `clashes` (store format 8) says whether the change
  changed the item's unsettled clashes; what they are is the index's, so a clash outlives its row.
- Written where the documents are (`db::write` gets the source): nothing writes an item without its row.
- **Bounded:** past 10,000 rows, a write drops the oldest. A cursor older than the oldest row kept may have missed
  changes, so the feed starts with an `Update::Reset`, and the application reads everything again. A row is small (an
  ID, a kind, a number), so 10,000 are under a megabyte.

**Seeing another process's writes.** A following feed checks, every 100 ms while it waits, SQLite's
`PRAGMA data_version`, which changes when another connection commits to the file, and reads the log only when it has.
One pragma is a few microseconds, with no file watching and no new dependency. Its own writes it knows.

**The policy.** Each database's schedule is in its `Settings`, kept in its local store: this replica's own, never
synced, changed with `Database::update` (`sidedb db update --sync-every 5m --sync-after-write 2s --backoff-cap 10m`).

```rust
// SyncPolicy::default(): every 60 s; 5 s after a write; backoff from 60 s to 15 min; jitter 10%
db.update(&Settings::new()
    .sync_every(Duration::from_secs(60))       // at least 5 s
    .sync_after_write(Duration::from_secs(5))  // at most the interval
    .backoff_cap(Duration::from_secs(900)))?;  // at least the interval
```

- **Due when:** no sync has run; or the interval has passed since the last attempt; or a write is pending and its delay
  has passed (at once for `Database::sync`, above). After failures in a row, the interval doubles per failure up to the cap,
  and a pending write waits for it too: an offline command doesn't try at every run.
- **Jitter** spreads replicas that started together: each wait is lengthened by up to 10%, by a fraction derived from
  the replica ID and the attempt number, not drawn at random, so tests know it and no RNG is needed.
- **Its state is in the store file,** in a one-row table `sync_state` (last attempt, attempts, last success, last
  failure's time, kind (store format 9) and message, failures in a row, the last log row pushed, the last commit), so every process on the
  file shares one schedule. A sync starts only after a process takes it in an immediate transaction (the schedule read
  and the attempt recorded in one): two processes finding it due at once make one sync, not two.
- **One sync at a time** (ADR-015, SDB-100): `sync_state` also has the sync under way (store format 10): the log's last row
  when it started, and when it last showed it was alive, every 5 s, between its steps and while git runs. Meanwhile no
  method and no feed starts another; `Database::sync` and a handle's drop do only for a write logged since it started, and
  `SyncOptions::now` always does. It is cleared as the sync ends, however it ends; after 15 s of silence its process
  counts as killed, and the schedule goes on without it. The attempt's number says whose mark it is, so a sync never
  clears another's.
- **Pending writes come from the log:** the oldest row of this file's own (a write, a resolve) after the
  last one a sync pushed. A sync that succeeds with nothing deferred has pushed every row before it started; a write
  another process made while it ran may not be in it, so it records the row before that write's.
- **A sync asked for counts too:** a sync by hand records its attempt and its outcome as a scheduled one does.
- An invalid policy (an interval under 5 s, a write delay over the interval, a cap under it) is refused by
  `Database::update`, with `Error::InvalidPolicy`, nothing changed.

**With schema versions (§2.6):** nothing is rewritten for a version, so there is nothing to report but the writes
themselves; an application reads each item at its own version.

**Upgrading a store file:** the change log's tables come with store format 4; opening a format 1 to 3 file creates
them, empty, as for a new file. A format 4 file is refused by an older sidedb (`NewerStoreFormat`), as every format
change is: an older one would write without logging.

**What stays with the application:** whether its database syncs on its own (`SyncMode::Manual` for an offline mode),
what to do with a clash no rule settles (a person, §3.3), and which thread waits. Credentials are git's own.

**Tests** (SDB-35, SDB-36): time only through the `Clock`, whose `sleep` the fake clock turns into moving its time, so
a wait of a minute runs instantly and a test steps through it; no sleeps and no time asserted. A fake sync fails or
succeeds on cue. Unit cases: each due rule, backoff and its cap, jitter's bounds, two handles on one file taking one
sync, each source, a clash seen by another handle, a refusal, a cursor past the log's bound or from another copy, the
feed waking for a write, for another handle's write and for going offline, the timeout.

**Untrusted input (§5):** nothing new is read from a remote; the log records what the merge already checked.

**As built:**
- **Each pass** of a following feed syncs when due, and reads the log. It hands out what came after its cursor, a
  reset for a lost cursor, or a change in whether syncing fails; otherwise it waits until the next due sync or the
  timeout, whichever is first, looking at `data_version` every 100 ms, and passes again when either has moved. A
  database that may not write never syncs, so only the timeout and other processes' commits wake it.
- **A wake costs a read, not a lock:** the schedule is read first without the write lock, and the immediate transaction
  is taken only when that read says a sync is due, so a feed woken by every commit another process makes doesn't
  contend with it.
- `SyncFailure` is the failure's time, git's message and its kind (SDB-96, `SyncFailureKind`): **unreachable** (offline, or
  no repository there), **refused** (the remote answered and declined: a login, a permission, a hook, a host that takes
  only branches and tags) or **other**. git has one exit code for all of them, so the kind is told by what git, curl and
  ssh print, in the C locale (`failure_kind`, `src/sync/git.rs`); what isn't recognized is *other*. It changes nothing in
  how sidedb tries again: it is for the application to say. A push that lost a race is no failure, so it has none.
- **Tests:** the fake clock runs actions scheduled at a time (another handle's write) when a sleep passes it, so a test
  puts a write at 3.05 s into a wait and sees it at the 3.1 s look.

### 3.6 Deleting and restoring a database

([ADR-003](adr/ADR-003-deleting-and-restoring-a-database.md).) A person deletes a database, or restores it, as they
write to it: in their clone, by its name (`Database::delete` and `Database::restore`; `sidedb db delete --db tasks`,
`sidedb db restore --db tasks`), and sync shares it like any other change. Nothing is removed: a deletion sets the
items aside, and a restore brings them back.

**The record.** Every database may hold one document of its own, under the nil item ID, of kind `sidedb.database`: it
syncs like an item, and no application ever sees it (not among the items, in the index, the changes feed, the JSON
`--json` prints or a sync report). Its fields:
- `deletion:<D>`: a deletion `D` (a UUID v7), and when it was made;
- `restore:<D>`: a restore of it, and when;
- `deleted:<D>:<item>`: an item `D` set aside.

A deletion is **in force** when it was made and not restored. The items set aside are those any deletion in force
names. A field from a replica that doesn't read is left out.

**Set aside, never removed.** A set-aside item's document moves from the items to a table of its own
(`set_aside`, beside the record): out of the index, its rows and its derived data with it, logged as deleted. It still
syncs: pulled into the set-aside copy and merged there, pushed when it has changes the remote lacks, never trimmed
(the record is, after a restore: below).

**Applying a deletion.** A replica that finds a deletion in force it hasn't applied (it keeps the ones it has, in
`meta`) adds every item it holds to it, in one commit to the record, then sets them all aside. It does so when it
opens, at each pass of the changes feed, and in a sync, where the record is pulled first (the nil ID sorts first) and applied
before any item it names is merged. So:
- **what a replica wrote and hadn't pushed** is set aside too, and pushed as set aside: deletion wins over concurrent
  writes, and loses nothing;
- **what a replica wrote after it applied the deletion** stays: a deleted database written to again holds the new
  items, and is no longer listed as deleted.

**Restoring.** A restore undoes the latest deletion in force (by its time, then its ID). Each replica brings back,
into its items and its index, every set-aside item no deletion in force names any more: derived again, and logged as
changed. A deletion restored stays in the record, its `deletion:` and `restore:` fields, but not what it set aside:
nothing reads that once it's restored, and every read of the record would pay for it (SDB-59). So:
- **the restore drops** the deletion's `deleted:<D>:*` fields, in the same commit as `restore:<D>`;
- **a replica that finds** fields of a restored deletion in its record (one that applied the deletion before it
  learned of the restore, its fields merged in after) drops them in a commit of its own, when it brings itself in line
  with the record: every replica ends with none;
- **the record's history,** which still holds the dropped fields, is trimmed by the syncs as an item's is (§4.2), as
  far as every replica the transport recorded holds, until it is trimmed through the version they were dropped at (in
  `meta`, set by the replica that dropped them, or learned of a restore). A trimmed record another replica holds
  nothing beyond replaces that replica's copy whole, as a trimmed item does. Loro keeps a dropped field's name in the
  record's state: 10,000 items set aside and restored leave 183 KB, from 482 KB, read in 0.4 ms, from 5.5 ms.

A replica of 0.2.0 reads such a record as before: a restored deletion is in force nowhere, whatever it names.

**Another process.** A deletion or a restore made by one process (the `sidedb` command, say) reaches a database
another holds open when it next opens, syncs or passes in its changes feed, whose wait wakes for that commit as for
any other process's.

**No purge.** Data written to a sidedb database stays in the replicas, in the remote and in the history of the ref
sync shares. Erasing it means rewriting the git history of every replica and remote, which is beyond sidedb.

**As built (CR-25):** the record and its rules in `store/deletion.rs`; listing a repository's databases in
`store/databases.rs`, behind `Repository::databases`, `Database::delete` and `Database::restore`. The store's file is
format 5. Tests: the rules on replicas syncing in memory (a replica with unpushed edits, one that never synced, one
that writes after the deletion, a junk set-aside document); and the command end to end on real git, two clones and a
bare remote.

## 4. Storage and keeping it small

### 4.1 Local

Where a replica keeps its documents between commands. **sidedb chooses the place, and what is there is its own**
([ADR-002](adr/ADR-002-sidedb-keeps-the-store.md)): an application names a git repository and a database
(`GitRepository::open(&RepositoryOptions::new(repo))`, then `repo.database("tasks")`), never a file.
- **For a git repository,** in the clone's common dir (shared by every worktree), never in the working tree and never
  committed: `.git/sidedb/<16 hex digits>/`, the digits a hash of the database's name. Nothing in the path names the
  database or the format, so nothing invites a person or a tool to open it.
- **In memory** (`InMemoryRepository`, for unit tests), an in-memory SQLite database: no file at all.
- **Inside,** today one SQLite file (option C below). Its name, its tables and the files beside it are no API: a
  release may change them, migrating what an earlier one wrote (§4.3's rule, that data stays readable, holds). An
  application reads and writes through the API only; a person, through the application or the `sidedb` command
  (§4.4).

| | A. One file per item | B. A file per item plus an update log | C. In the index's SQLite file (chosen) | D. No local copy: git's objects only |
|---|---|---|---|---|
| What | `items/<fan-out>/<id>.loro`, a snapshot, replaced whole on each change | the snapshot, plus each change appended to `<id>.log`, folded in now and then | a table `items(id, kind, version, snapshot)` and a table of pending updates, beside the index's tables | each command reads the item's blob from the ref with `git cat-file` |
| A write | write a temp file, then rename it; one file sync per item | an append; cheap | one transaction: documents and index together, any number of items | blobs, trees, a commit: several git processes |
| A change to several items | several files: a crash can leave some written | the same | atomic | atomic (one commit) |
| The index and the documents agreeing | two places, made to agree after a crash | the same | always: one transaction | the index rebuilt from the ref |
| 50,000 items | 50,000 files: slow to list and scan on Windows (NTFS, antivirus on every small file) | 100,000 files | one file | git's pack |
| Readable from the shell | `sidedb item list --json` either way | the same | the same, or `sqlite3` | `git cat-file`, still Loro |
| New dependency | none | none | none beyond the index's (SQLite, §2.4) | none |

**C:** documents, pending updates and the index live in one SQLite file. A command reads only the rows it needs, and
a write is one transaction that also updates the index, so the two can never disagree. Files per item (A, B) cost the
most on Windows. D makes every command pay for git processes, and applications like atm run many short commands.

- **A small item is stored whole at every write** (SDB-81): when its stored snapshot is at most 16 KiB, a write replaces
  it. Only a larger one gets pending updates, up to 32 before they are folded in. Loro imports a small snapshot in about
  6 µs, and four pending updates took it 35 µs more, at each read and each write. *Measured* in a file, 5,000 items
  written 6 times each, before and after: a read of one item 69 and 18.5 µs, a page of 50 2.4 and 0.76 ms, a write 260
  and 133 µs. Over 10,000 writes the median and the 95th percentile are both lower; the slowest few are the
  disk's, either way.
  - An update an earlier sidedb left pending is read as before, and folded in by the item's next write.
  - Loro never folds a change into one it read from a snapshot, so a replica's second write to an item within one
    millisecond is folded by sidedb first: its revisions are the same on every replica (ADR-007).
- **What a call costs** (SDB-81, the same file): SQLite's part is 15 to 90 µs. Each item read is another 14 µs, about
  6 to import its document and 8 to read its values, so a list costs what its items do and `ids`, `count` and `count_by`
  read none. Opening a database takes 1.5 to 2 ms, about 1.2 of it three git processes. A sync that brings nothing takes 16
  to 20 ms with a remote on the same disk, in about ten git processes.
- **The change log and the sync schedule** (§3.5) are tables in the same file, written in the same transactions; so
  are the set-aside documents of a deleted database (§3.6), its settings (§3.5), and its name, which is how
  `Repository::databases` (`sidedb db list`) finds it without a readable path.
- **The ref is the shared record:** the SQLite file holds what the last sync merged plus the changes not yet pushed
  (S10 dropped the plan to commit each write to a local ref: two records to keep in step, for nothing a sync needs).
  It isn't in the working tree, and is never committed.
- **In memory,** each replica's SQLite database is its copy, and a copy held in the process's memory is what its
  replicas share.
- **Its health is checked only when asked** ([ADR-017](adr/ADR-017-checking-a-databases-health.md)): `Repository::check`
  reads the file as it is, without opening the database, since opening upgrades it and rebuilds its index. It checks
  that SQLite finds the file intact, that every document reads and is its item's, and that the index is what the
  documents give, by building it again in memory. Links to missing items, a sync that fails and unsettled clashes are
  warnings. It writes and repairs nothing.

### 4.2 No archive: history trimmed instead

- **Lists never read every item:** they read the index. A command loads the documents it touches. So the number of
  settled items no longer slows anything.
- **What still grows is history,** per item. Loro's shallow snapshot keeps an item's current state and its history
  after a version F, and drops what's before.
- **The catch:** a replica whose unsynced edits are anchored before F can never merge them afterwards. The spike
  showed it: such an edit is refused whole, and the document is unchanged.
- **So sidedb trims an item only:**
  - behind every replica's last known version: `store.json` records each replica's version at its last push;
  - and only when an item's history is large (over 1 MiB), or on demand (`Items::trim`, `sidedb item trim`);
  - a replica not seen for 90 days is dropped from that record, which is said when it happens.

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
  item isn't trimmed.
- **When:** a document being pushed whose snapshot is over 1 MiB, or one `Items::trim` asked for.
  The trimming replica replaces its own copy with the shallow snapshot, and so does a replica that receives one and
  has nothing to add to it. A replica with changes the trimmed copy lacks merges it and keeps its own whole.
- **Too far behind:** Loro refuses, and changes nothing, when one side's changes depend on history the other trimmed
  (S7 measured both directions). The sync reports `Refusal::TooFarBehind` and doesn't push over the remote's copy.
  Both copies are kept, so nothing is lost silently. It happens only to a replica dropped from the record, or one that
  edited before its first record.
- `SyncReport::trimmed` names the items trimmed and `SyncReport::dropped_replicas` the replicas dropped.
- **An unsettled clash is kept** (ADR-010): a trim past its sides would lose it, so one stops at what every side knew,
  until the clash is settled. A document whose snapshot is over 8 MiB, half of what a sync accepts, is trimmed all the
  same: losing the clash is better than an item that no longer syncs.

### 4.3 Encoding

Loro's docs state no promise that 1.x stays able to read what an earlier 1.x wrote. So:
- **Pinned:** `loro` at an exact version in `Cargo.lock`, upgraded on purpose, never by a Dependabot minor bump alone.
- **Fixtures:** documents written by each pinned version are kept as test fixtures. Every upgrade must read them, and
  CI checks it.
- **Recorded:** `store.json` records the Loro version that wrote the store. A sidedb that finds a newer one refuses to
  write, says to upgrade, and still reads.
- **Before 1.0, sidedb's own formats may break:** data written by a 0.x release may not be readable by a later one,
  when keeping it readable would take an alias or a lens for a name that was wrong (the maintainer's decision, at
  SDB-IN-6's triage). The release notes name each break. From 1.0 on, data a release writes stays readable by every
  later one. The Loro rule above holds either way: what Loro wrote is never left unreadable by an upgrade. The first
  break: 0.2 renamed an event rule's `what` to `subject` (SDB-47), so a schema version that names `what` doesn't read,
  and its database opens read-only, as one a later sidedb wrote.

**As built (S8):**
- **Fixtures:** `tests/fixtures/loro-<version>/` holds, for each pinned Loro:
  - documents sidedb wrote: every field type with a link, a deleted item, a concurrent merge, a shallow snapshot;
  - a store file;
  - next to each, the item as sidedb read it then.
  `tests/encoding_fixtures.rs` reads every version's folder as a sync would, with the checks and the merge, and
  fails when the pinned version has none. An upgrade writes its own with the ignored
  `write_fixtures_for_the_pinned_loro`, which never rewrites a folder, and commits them.
- **The local store** records the Loro version in its `meta` table (set at open when it's this one's or earlier). One
  a later Loro wrote opens, and reads, queries and searches work. A write or a sync is refused with
  `Error::NewerDocumentFormat`. The index may still be rebuilt from the documents, since it's derived.
- **The git ref:** a `store.json` naming a later Loro (or one that doesn't parse) lets a sync pull. Its push is refused
  with `TransportError::NewerDocumentFormat`, and nothing is committed, not even the replica's record. The change stays in the
  local store.
- **The schema versions** (§2.6) are in the documents too: the `schema` map. A document without one reads as
  recording none.

### 4.4 Readable without Loro

`sidedb item list --json` writes every item as JSON, one line per item: an `Item`'s serialization (the crate docs'
"Items as JSON"), with its fields, links, schema version, who created and last updated it and when, and `"derived"`,
what the schema derives for it (a boolean as 1 or 0). It's the way out, the input for debugging, and what an
application's checks read against its schema.

**As built (S11, ADR-006):**
- A database's handle opens its store on first use, read-only for a read and writable at the first write, so no
  caller chooses. A database read as it was (`Database::at`) refuses writes and syncs with `Error::ReadOnly`.
- `Items::history(id, &HistoryQuery)` lists the item's revisions (`ItemRevision`) from Loro's change metadata: peer,
  Lamport time, time, message, operation count, and whether the document was trimmed.
  - They come as a `Page` (ADR-009, SDB-68), oldest first or `newest_first`. Its position is the last revision's
    Lamport time and peer, and the item, as another item's is refused. The document is loaded whole for each page.
  - A write records its time from 0.1, to the second. Documents written before that have none.
  - Loro folds a peer's consecutive changes with one message into one revision (ADR-007).
  - From SDB-39 each revision also has its author and its time to the millisecond, from the stamp line its message
    starts with, and the fields it changed (§2.1). The message `history` gives is the application's alone.
- An item's JSON has `created_by` and `last_updated_by` (`{"name", "email"}`, the email `null` when the author gave
  none or the database records names only; `null` when the item records none) and `created_at` and `last_updated_at`
  (UTC milliseconds, or `null`).

**The command (SDB-21; CR-25; [ADR-006](adr/ADR-006-one-shape-for-the-api-and-the-command.md)):** `sidedb`, in its
own crate (`crates/sidedb-cli`, clap and anyhow), runs in a clone (`--repo <path>` names another) and never takes a
store's path. It is the API's tree: a group is a handle, a subcommand its method, and its flags the method's arguments,
parsed by the library's `cli` module. It prints what the method returns: a line each, one value in full for `show`, and
JSON with `--json`, a line per item or entry. A list whose `--limit` leaves some out ends with one line more, `next`
and the position `--after` takes (ADR-009). A user works with a database and its sync, never with remotes or refs.
- **Its commands:** `sidedb db list|show|create|update|delete|restore|revert|set-default|show-default|clear-default`;
  `sidedb item list|ids|count|search|show|links|create|update|delete|restore|import|history|revert|trim`;
  `sidedb clash list|settle`; `sidedb schema list|show|update`; `sidedb event list|count`; and `sidedb sync`, `status`, `doctor`, `log` and `changes`. Reads
  take `--at <sync or tag>` (`Database::at`) and `--schema-version <V>` (`Database::at_schema`).
- **A database by name:** a command about one database takes `--db <name>`, or uses the clone's default
  (`sidedb db set-default`, kept by sidedb in the clone and never synced). Without either it fails, saying to name
  one or set a default (`Error::NoDefaultDatabase`): nothing is guessed, not even when the clone has one database.
- **It syncs on its own (SDB-26):** every method syncs first when a sync is due, by the database's schedule (§3.5), so
  the command does nothing about sync but `sidedb sync`. A failure doesn't fail the command: it goes on with the
  clone's copy, the backoff keeps the next tries quiet, and `sidedb status` shows it. `sidedb db update --sync manual`
  turns it off; a clone without the database's remote (`origin`, or `sidedb.<name>.remote`) syncs nothing.
- `sidedb sync` syncs now, whatever the schedule (`Repository::sync`): every database the clone holds, and every one
  its remote shares under `refs/sidedb/db/`, so a new clone gets the shared databases this way; `--db <name>` syncs one
  (`Database::sync`). It prints a line per database (`synced tasks: 2 items in, 1 item out`).
- `sidedb status` (SDB-40; `Repository::status`, `Database::status`) shows how syncing goes, a line per database: its
  last success, a failure since (when, how many in a row, the first line of what git said, escaped as `log` escapes
  it), when it syncs next and whether writes wait. It syncs nothing: it reads what the database's file records (a
  `DatabaseStatus`: the `SyncStatus` and the database's `SyncSchedule`). A failure the backoff keeps quiet shows here.
  It names no remote, ref or path of its own; git's message may, as `sidedb sync`'s does.
- `sidedb doctor` (ADR-017; `Repository::check`, `check_all`) checks the health of every database the clone keeps, or of
  one with `--db`, and prints a `HealthReport` each: whether it is sound, a line per finding, and what was checked. It
  fails when a finding is an error, not for warnings alone.
- **The same database an application opens:** the command opens a `Database` at the database's schema head,
  as any program does, so it indexes, derives and settles clashes by the schema's rules (§2.5, §3.3). No git merge
  driver is involved: the documents merge as any sync merges them.
- **The clone's databases** (§3.6): `sidedb db list [--include-deleted]` (`Repository::databases`) prints each by
  name, with its item count, those the remote shares that the clone hasn't synced yet included; a deleted one, only
  with `--include-deleted`. `sidedb db delete` and `sidedb db restore` delete and restore one.
- `sidedb item list --json` prints a database's items, writes not yet synced included; `sidedb item show <ID>...`
  prints the items named, and an ID the database doesn't hold fails, naming it (`Error::ItemNotFound`). Each item's
  `"derived"` is what the schema derives for it (§2.5).
- `sidedb item history <ID>` (SDB-39) prints an item's revisions from the clone's copy, oldest first unless `--newest-first`, a line each: its
  ID, the time in UTC, the author (`Name <email>`, or `-`), the fields it changed (`-` for none, `?` when a trim
  left them unknown) and the message's first line, its control characters escaped as `log`'s are. A trimmed document
  says so first. An ID the database doesn't hold fails.
- `--at` and `sidedb log` read the database's shared history as far as the clone's last sync brought it in: its
  last-sync refs and its local tags, with no remote listing and no tag fetch. A database that never synced has none.
  The database's own record (§3.6, the nil ID) is never listed, counted or logged as an item.
- **Reading never writes,** beyond the sync when due. Each document read from the shared history gets the checks a
  sync gives it (§5).

### 4.5 Going back in time

Asked for in CR-12 (SDB-27's review): read the database as it was at a past point, and set it back to that point.

**What's there already.** Every push adds a commit to the data ref, whose parent is the commit it fetched (§3.2), so
the ref's history is the database's, one commit per push, by the author the application named. Each commit's tree is
the whole database then: a full snapshot per item, readable alone. Trimming (§4.2) only makes newer blobs smaller, so
the old commits keep their old blobs: git's history is a backup Loro's trimming never touches. A git tag on a commit
names a point and keeps it alive (a forced rewrite of the remote ref would otherwise leave it to the server's gc).
- *Granularity:* a push, not a write. Unpushed edits aren't in git. Within one item, Loro's own history has every
  write back to the last trim (`Items::history`), and one item can be set back to any of them (*One item, to one of
  its revisions*, below). Loro folds a peer's consecutive writes with one message into one revision; every write's
  message starts with its stamp, to the millisecond (ADR-007).

#### Reading a past state

- `Database::log(&LogQuery)`: a `Page` of the database's revisions, one per sync, newest first, as far as the clone's last sync brought
  them in (`DatabaseRevision`; in a `GitRepository`, the ref's commits: the commit ID, its time, its author, its message, never item text, and the IDs of the items it changed). One
  `git log --format=… -z --raw --no-renames <commit> -- items` call; the query's limit caps it. The next page (ADR-009,
  SDB-68) is the same call from the last commit read, which must be in the database's history: a sync since comes before
  it, so no page repeats or misses one.
- `Database::at(&revision)`: the same database at a commit ID or a tag name, read-only: every read works on it (items,
  search, links, history, the schema, events), and a write or a sync fails with `Error::ReadOnly`.
  - It reads only what the clone's last sync brought in: its last-sync refs and its local tags. No remote is listed
    and no tag is fetched for it.
  - A commit ID must be in the database's history (`git merge-base --is-ancestor`), so `--at` can't read another
    ref's data by mistake. A tag may point anywhere, since naming one is choosing it, but its tree must hold
    `store.json`, like any database.
- The command: `sidedb log [--db <name>] [--limit N] [--after POSITION]`, and `--at <sync or tag>` on every read
  (`sidedb item list --at v1.2 --json`), on the clone's last sync (§4.4). Both write nothing.

*As built (SDB-32):*
- **`DatabaseRevision`** has `id`, `time` (milliseconds, from the commit time), `author`, `message` and `items`. `author`
  is an `Option<Author>`: `None` for a commit authored by sidedb's own identity (a clone with no git user, §3.2) or
  by an empty name; an empty email is none. `sidedb log` prints `unknown` for `None`.
- **`log`'s `git log`** passes `--root`, `--no-renames`, `--no-relative`, `--no-follow` and `--no-show-signature`, so
  no configuration changes what it prints. Each field is cut at its NUL, so a message's bytes can't pass for a field.
- **A `rev` of 4 to 64 hex digits is a commit ID.** Anything else is a tag name, which reaches git only as
  `refs/tags/<rev>`.
- **Refusals** are `TransportError::Revision` with a `RevisionRefusal`: `Malformed`, `Unknown`, `OutsideHistory` or
  `NoStore`.
- **A past state** is read whole: every document of the commit, each checked as a sync checks it, the refused ones
  kept apart. Listing the commit's items reads only its `store.json` entry, then each item document.
- **`sidedb log`** prints a line per commit and escapes the remote's control characters.

#### Setting the database back

Moving the ref back (`git push --force` of an old commit) doesn't work: every replica still holds the newer changes,
and its next sync merges them over the old state and pushes them back (§5: Loro never loses a change it has seen).
Going back is a **forward change**: one that makes each item what it was.

```rust
let to: Revision = "v1.2".parse()?;      // a commit or a tag `sidedb log` lists
db.revert(&to)?;                         // every item, as it was then (`sidedb db revert --to v1.2`)
db.items().revert(&ids, &to)?;           // these items only (`sidedb item revert <ID>... --to v1.2`)
```

For each item, sidedb compares the past item `P` (read from its blob, never imported into the store's document) with
the current one `C`, and writes the difference as one commit, `revert to <commit>`:
- **Scalars:** set to `P`'s value, or unset if `P` lacks it.
- **Text:** `LoroText::update` with `P`'s text, a diff that deletes and inserts only what changed, so a concurrent edit
  elsewhere in the text survives the merge.
- **Lists:** the entries `C` has and `P` lacks are deleted; `P`'s entries `C` lacks are inserted where they were, by a
  diff of the two sequences of values (a deleted Loro entry can't come back, only an equal one). `Change` has the
  list delete this needs, for a revert alone.
- **Counters:** incremented by `P − C`, so concurrent increments still count.
- **Links:** `C`'s links `P` lacks are removed; `P`'s links `C` lacks are added back under their own link IDs.
- **The tombstone:** as in `P`. An item created after `P` gets one, so the revert can itself be undone: `restore`, or
  a revert to the commit the revert pushed.
- **The schema version:** `P` and `C` are both read at the database's version (§2.6), whichever version wrote each, and
  compared field by field by that version's names; the revert is written at it, like any write.
- **Fields the schema doesn't know** (a newer application's) are left as they are, and counted in the report: the
  application can't write them.
- **An item in `P` that the store lacks** (it never synced it) is imported as it was in `P`; nothing is set back.

All of it is one transaction: the documents, the index, and deriving every item changed. The next sync pushes the
revert like any edit. A replica that edited concurrently merges as with any edit, and a scalar
both sides wrote is a concurrent write, reported (§3.3).

`RevertReport`: the items changed, those deleted (created since), those unchanged, and those whose unknown fields were
kept.

#### One item, to one of its revisions

The database's history goes back by sync; an item's own history goes back by write ("put this task back as it was
before my last two edits"), and works without git, in memory too.

```rust
let to: Revision = "1234:56".parse()?;   // one of the item's revisions, as `sidedb item history` lists them
db.items().revert(&[id], &to)?;          // `sidedb item revert <ID> --to 1234:56`
```

- **`ItemRevision::id`** (an `ItemRevisionId`: its writer's peer and its last operation's counter) names a revision
  in `Items::history`, so an application lists an item's revisions and reverts to one (`Revision::Item`, for one item
  only).
- **The past item** is the document checked out at the revision's frontier: that revision and everything it depended on,
  and nothing after. (`LoroDoc::fork_at` doesn't take a trimmed document.) It's compared with the current item exactly as above: the same
  rules for every value type, the tombstone, the version, and unknown fields. One revision,
  `revert to <peer>:<counter>`.
- **A revision a trim dropped** isn't in the history (§4.2), so it can't be named; one the document doesn't hold is
  `Error::UnknownRevision`.
- **Concurrent revisions:** the frontier of a revision is that revision and its causal past. An edit another replica
  made concurrently with it isn't in that state, so the revert undoes it too; the application shows the revisions in
  order (by Lamport time) so a person sees what they go back past.

#### Not undoing one change (ADR-007)

sidedb goes back to revisions; it doesn't take back one change and keep the later ones. An application's undo and
redo, in its own units (a field, a burst of typing, an action over several items), are the application's to build
from `Items::history`, the item as it is, and its own writes. Two designs for it were drafted and set aside in CR-43:
undoing a commit field by field over the later changes, and reverting a commit as `git revert` does. "Commit" names
storage, git's or Loro's, and the API now speaks of revisions only. A diff algebra (`apply(r.diff(parent).revert())`)
was set aside too: a revision's parent is a set, and applying a diff over later edits is the hard part, which no
public Loro API does.

**In the command too:** `sidedb db revert --to <sync or tag>` and `sidedb item revert <ID>... --to <rev>`, since the
schema lives in the database and every program derives (§2.5). The task manager example offers `undo` and `revert`.

**Before a schema change you may want to undo** (§2.6), tag the data ref: the tag is a readable backup. A schema
version itself is never rewritten either: a bad one is followed by another lens.

**Untrusted input:** the past blobs come from git like any other and get the same checks (§5): size, header, the item
they claim to be. A `rev` from the user reaches git after `--end-of-options`, resolved with
`git rev-parse --verify --end-of-options <rev>^{commit}`; a tag name is checked with `git check-ref-format` as
`refs/tags/<name>`, and found among the clone's local tags, never fetched.

*As built (SDB-33):*
- **`RevertReport`** lists, in ID order: `changed`, `deleted` (created since), `unchanged`, `imported` (the store
  lacked them), `unknown_kind`, `unknown_kept` (a field or link relation the schema doesn't
  know differed, and was left; also in `changed` or `unchanged`) and `refused`.
- **The past item is compared at today's version:** read from its document at the store's schema version (§2.6), and
  diffed against the current item, so the revert holds only the difference. (Before ADR-004, migration steps ran on a
  fork of it.)
- **A text, list or counter the past item didn't have** reads empty after the revert (`""`, `[]`, 0), not absent: a
  Loro container can't be removed.
- **Lists:** the common start and end are kept, and the middle diffed by a longest common subsequence. Past 2^20
  cells (the two middles' lengths multiplied), the middle is deleted and inserted whole: still the past list, with
  fewer entries kept for a concurrent insert to sit beside. `Change` gained `ListInsert` and `ListDelete`, internal.
- **A link** the past had under the same ID with other content is written again under that ID.
- **`ItemRevisionId`** is `<peer>:<counter>` as text (`Display`, `FromStr`, `MalformedItemRevisionId`). A counter
  inside a revision Loro folded works too: `fork_at` goes by operation.
- **Folding:** Loro folds a peer's consecutive changes with one message into one. Every write's message starts with
  its stamp, its time to the millisecond and its author (SDB-39), so only writes by one author with one message in
  one millisecond fold, on the replica that wrote them as on every other. Until ADR-007, sidedb turned Loro's local
  folding off; since it loads the document for each write, the import folded the same writes anyway.
- **`refused` past items** are left alone, never deleted as if created since.
- **The task manager example:** `undo` and `revert`, and `history` prints each revision's ID.

**Tests** (SDB-32, SDB-33): unit tests with the scripted git for `Database::log` and `Database::at` (a commit in the
history, one outside it, a tag, a tag without `store.json`, a malformed `rev`); `Database::revert` for each value type,
each case above, and a revert undone; `Items::revert` to each commit of an item's history, to its first, to its last
(nothing changes), to one a trim dropped (refused), past a concurrent commit, and in memory, without git; integration
on real git: a revert synced to a second replica that edited concurrently, both converging, and `sidedb log` and
`--at` on a real clone.

## 5. Security

- **A new place data comes from:** the remote's ref, written by anyone with push rights, without a pull request anyone
  reviews. Item text is data, never commands; an application that hands it to agents says so.
- **The branch** (ADR-018, §3.2) is a second such place: `sidedb/db/<name>`, written by whoever can push a branch. Making it
  moves every clone's pushes there. Its documents, `store.json` and `replicas` get the ref's checks, and the two together
  the limits of one pull. A host can protect it, as it can't the ref. A branch of that name with no `store.json` isn't
  sidedb's: the sync fails, and nothing is pushed over it. No push is forced. Only `[remote rejected]` makes sidedb
  create it: never a login or a permission that fails.
- **A rewritten or deleted remote ref** is merged and pushed back (Loro's merge never loses a change it has seen).
  A blob whose header doesn't read lists with an empty version: nothing is pulled from it, and a replica that has the
  item pushes its own copy over it (git's history keeps the old one). A file in the ref's tree that isn't
  `items/<xx>/<id>.loro` or `store.json` is ignored and kept. A `store.json` of a later format stops the sync.
- **The `replicas` file** (S7) is read from the remote too. A line that doesn't parse, or names no hex object ID, is
  left out. A forged line can hold trims back, or move a real replica's record forward so a trim goes past its edits.
  Those edits are then refused as too far behind and kept on that replica, not lost. Anyone who can push could do worse
  to the ref itself. The database's record is trimmed by the same rule after a restore (§3.6), so a forged line can
  leave a replica's record too far behind, as it can an item: that replica keeps its own record and its items, and
  hears of no later deletion or restore, each sync reporting the record refused.
- **A trimmed record or set-aside document** pulled from the remote replaces a replica's own copy whole only when it
  holds every change that copy has (§3.6, as a trimmed item's does, §4.2), after the same checks as any document.
- **git runs with fixed arguments,** never with item text: an item ID, a blob ID or a database's ref,
  `refs/sidedb/db/<name>` (the name checked by git's ref-name rules where the database is created,
  `Repository::create`), always after `--` where git takes one. Its errors carry git's stderr, never item text. The
  push's `git fast-import` stream (SDB-42) carries the documents and the sync's message as data, each framed by its
  length, so no byte of them is read as a
  command; its paths are made from item IDs, and its author is the clone's git user with the angle brackets and line
  breaks git leaves out of an identity left out.
- **The clone's git config doesn't reach sidedb's own work** (§3.2): data commits are committed by sidedb's fixed
  identity, so no git user is needed; the git user, when there is one, is only the author, as the clone's own commits
  name it; blobs are stored byte for byte (fast-import applies no filter), whatever conversions or
  filters the config asks for; the clone's hooks don't run on sidedb's push (`--no-verify`), so a hook can't refuse
  or slow a sync. Remotes and credentials stay the user's. The git integration tests run each with a hostile config,
  and every test runs git with no system or global config (`Makefile.toml`), as on a clean machine.
- **git never waits on anyone** (SDB-45): a sync runs in an application's background, a service, or the `sidedb`
  command, with no one to answer. A credential git lacks, a host key ssh doesn't know, a key's passphrase: each fails
  the sync, recorded in its status, rather than waits. `GitCommandLine::run`, the one place sidedb starts git, runs it
  with:
  - **no console window** on Windows (`CREATE_NO_WINDOW`): git, and the ssh or credential helper it starts, share a
    console no one sees, so an application without one of its own doesn't flash a window for each git process;
  - **no terminal prompt** (`GIT_TERMINAL_PROMPT=0`) and **no askpass program** (`GIT_ASKPASS` empty, which git takes
    as none over `core.askPass` and `SSH_ASKPASS`);
  - **no Git Credential Manager dialog** (`GCM_INTERACTIVE=never`): it answers from what it stored, or fails;
  - **ssh in batch mode** (`ssh -o BatchMode=yes`) when the user names no ssh command of their own
    (`GIT_SSH_COMMAND`, `GIT_SSH`, `core.sshCommand`, read once, before the first command that reaches the
    remote). One the user names runs as it is, sidedb adding nothing: making it never ask is theirs.
    `SSH_ASKPASS_REQUIRE=never` keeps OpenSSH from opening a dialog either way.
- **git never waits on a silent connection** (ADR-015, SDB-101). A server, or a network that drops packets without a word,
  could otherwise hold the call that syncs for good, and with it every other handle's sync, as it shows it is alive
  meanwhile. Such a sync fails as `Unreachable`:
  - **Over HTTP:** after a minute with nothing sent or received (`http.lowSpeedLimit=1`, `http.lowSpeedTime=60`), unless the
    user's git configuration sets either. A server at work on a push or a fetch sends a sign of life every few seconds.
  - **Over ssh:** after a minute without an answer (`ConnectTimeout=60`, `ServerAliveInterval=15`, `ServerAliveCountMax=4`),
    in the ssh command above, so over what the user's ssh configuration says of these three.
  - **With the user's own ssh command** the limits are theirs to set. git may then hang for good, but it keeps other
    handles from syncing for 10 minutes at most.
  - A server that sends a byte now and then can still hold a sync as long as it likes, and so can one reached by `git://`,
    for which git has no limit.

  What sidedb can't reach: a credential helper other than Git Credential Manager that shows its own dialog (a keychain
  asking to be unlocked), and a user's own ssh command that asks. A user fixes a credential by running git themselves
  (`git fetch`), once, then sidedb's next sync uses what the helper stored.
- **The databases a remote shares** are listed from it: `git ls-remote --refs origin refs/sidedb/db/*
  refs/heads/sidedb/db/*`, by `Repository::databases`, `Repository::database` and `Repository::sync`. Each name is the remote's: it is a valid git
  ref name by git's own rules, so it holds no control character, no space and no `..`. sidedb keeps a database in a
  folder under the clone's git folder named by a hash of its name, never the name itself; passes its ref to git only
  after `--`; and escapes the name when it prints it. Item text is never a name. A remote with very many such refs
  makes that many databases at `Repository::sync`; a person running `sidedb sync` sees a line for each.
- **The command's own sync** (SDB-26, §4.4) is a database's sync like any other: it takes in the remote's documents
  through the same checked merge, with the same limits. It runs inside every command when due, so a command reached
  through a script also pulls: what it pulls is data, as always. Which remote a database syncs with comes from the
  clone's own git configuration (`origin`, or `sidedb.<name>.remote`), which only its user writes; its schedule and
  author mode come from its `Settings`, kept in its local store, never synced.
- **The versions a push keeps** (SDB-46, §3.2): a blob ID is the hash of the blob's bytes, so the version this
  replica read from a document's header before pushing it is the version of the blob with that ID, wherever it is
  fetched from: no remote can put other bytes under it. The cache is in the clone's git folder, the user's own, as
  the versions a listing reads are. An item blob the fetched tree names that git can't give (a damaged clone) fails
  the sync; before SDB-46 it stopped the process.
- **A database's history** (SDB-32, §4.5): `git log`'s commits are the remote's, and anyone who can push wrote them.
  Their author, email and message are read as data, each field cut at its NUL. `sidedb log` prints them with control
  characters escaped, so a message can't drive the terminal. The past is read only from what the clone's last sync
  brought in, its last-sync refs and its local tags: no remote is listed and no tag fetched for it. The `rev` a person
  gives reaches git only as hex digits or as `refs/tags/<rev>` that `git check-ref-format` accepted, after
  `--end-of-options` (or as a pattern after `--`). A commit ID must be in the database's history, so `--at` can't read
  another ref's data. A tag may name any commit, but its tree must hold `store.json`. A log's position (SDB-68), which
  may come from a link's parameter, reaches git only as a whole object ID, 40 or 64 lowercase hex digits, and is held to
  the same history.
- **Malformed input:** a corrupt or hostile document must fail to import with an error, never crash the application or
  grow without bound. Each blob is checked before its import (§3.3); sidedb caps a document's size at 16 MiB and a
  pull's total at 256 MiB, the rest waiting for the next sync; the import is fuzzed. The limits are fixed, not
  settings.
  - **As built (S9):** `fuzz/` (its own crate, never published) has three `cargo fuzz` targets, run with
    `cargo make fuzz`. They go through a transport held in memory, and the whole sync runs: the checks, the merge,
    the index and the push. The fuzz schema has a second version whose lens renames and converts fields, so every
    item is read through it.
    - The engine's own types (the store, the schema given in code, the transport, the sync limits) are visible only to
      sidedb's tests and to the fuzzer: cargo-fuzz builds with `--cfg fuzzing`, which alone has the hidden module
      `sidedb::fuzzing`. No other build has them (§6).
    - `import_document` takes one document of any bytes, seeded with the encoding fixtures.
    - `pull` takes up to 16 documents, each listed under any ID and version, sometimes with small limits.
    - `schema_record` (CR-25) takes a database record holding the fuzzer's schema changes (made as any replica may)
      and forged versions (any name, any JSON, a real version's JSON changed or under another name, or a lens
      deriving a field and an event by any expressions under its true name: SDB-38), pulls it into a
      store on a file, and opens that again at the database's schema and the application's: both must open, every
      item must read, and a write may only be refused as `UnreadableSchema`.
    - The store already holds the fixtures, so a document claiming one of their IDs merges into real history.
    - A run fails on a panic, a crash, an allocation past libFuzzer's limit (2 GiB), or a sync that returns an
      error: every bad document must be refused, never stop the sync.
    - A run is 5 minutes a target; longer runs are by hand, never over 15 minutes.
- **An item's schema version** (§2.6) comes with its document: a value that isn't a version id reads as none, and a
  forged one changes only what `schema_version` reads; the item reads at the reader's version all the same.
- **Past states** (§4.5): `Database::log`, `Database::at` and the reverts read old commits of the ref, and a tag the
  user names, among the clone's local tags. Listing a past commit's items reads only its `store.json` entry
  (`git ls-tree -z <commit> -- store.json`), then each item document, checked as a sync checks it: its size against
  the 16 MiB limit, its header, the item it claims to be. Reading the past (`Database::at`, and `Database::revert`,
  which reads the same past state) imports every document of the commit with no limit on the total: a pull's 256 MiB
  doesn't apply. A `rev` reaches git after `--end-of-options`, and a tag name is checked as a ref name. A commit ID
  must be in the database's history. A revert writes forward changes only: it never moves or forces a ref. A past
  item the store lacks is imported through the same checked merge a sync uses; one whose document claims another
  item or kind is refused (`Refusal::WrongItem`) (SDB-33).
- **A document stored under another item's name** is refused: its `id` is read from the document alone before it's
  merged, since merged into ours it would be a concurrent write ours could win, unseen (found in S2).
- **One bad item doesn't stop a sync:** it's refused and reported, the others merge, and it isn't pushed over, since
  the remote's copy may hold changes this replica lacks.
- **No item text in commit messages** or in the index's file names; and no database name in the store's path, which
  is a hash of it (§4.1).
- **A database's record** (§3.6) comes from the remote like any item, with a sync's checks. Anyone who can push can
  delete a database for every replica: its items are set aside, never removed, and anyone can restore them; what a
  replica hadn't pushed is pushed set aside first. A field that doesn't read is left out, and the record's size is a
  document's, capped. A set-aside document gets a sync's checks too, and one that fails is refused and reported.
- **The schema's versions** (ADR-004, §2.6) come from the remote in the database's record: anyone who can push can
  add a version for every replica. Each is at most 64 KiB, parsed by a strict reader (an unknown field or operation
  is refused), and kept only when its name is its JSON's hash and its kinds can be reached (its parent there, and
  every lens on its path applying). Any other is counted, and a database whose chain has one reads and never writes
  (`Error::UnreadableSchema`): the open and every read keep working. The chain is resolved once, each version from its
  parent's, so a long one costs one pass. A version never rewrites data, so a bad one is followed by another; and an
  application opens at its own version (`Database::at_schema`), so a version added from elsewhere changes how a
  database opened at its head (the `sidedb` command's) reads, not how the application does. Field names and defaults in it are data, as item text is.
  - *What isn't checked:* the hash is FNV-1a, not a cryptographic one: a name says which JSON a version is, against
    mistakes, not against a forger, who could make another JSON with the same name. Since anyone who can push can
    add a version anyway, that forger gains only a version that looks like another.
- **The schema's expressions** (SDB-38, ADR-005, §2.5) are code from whoever set the schema, and every replica runs
  them on its items. They are CEL: no I/O, no clock, no loops but bounded macros, and nothing beyond the item and its
  neighbors. `Schema::update` and `Repository::create` (`sidedb schema update`, `sidedb db create --schema`) check
  each one where it's set: it must compile, read only `item`, `neighbors` and CEL's own names, and keep within the
  limits. Versions read from a remote aren't checked again (the user's decision: whoever writes past `Schema::update`
  takes the consequences). What holds anyway, since every database compiles an expression to evaluate it, with the
  same limits: at most 4,096 bytes;
  brackets nested at most 8 deep, counted outside strings and comments before cel's parser runs (it overflowed a debug
  build's 2 MiB stack at 12); the parser at most 32 deep; each evaluation at most 100,000 steps of the list macros;
  values given to it nested at most 16 deep. An expression that doesn't compile derives nothing; one that errors or
  runs out of steps gives no value. A long-running expression can still slow every write and every merge by up to its
  budget. The fuzz target `schema_record` forges versions holding any expression under their true name, past
  `Schema::update`.
- **The rules that settle concurrent writes** (ADR-006, §3.3) are such expressions too, with the same checks and
  limits; a rule reads `item` and `values`, never `neighbors`. A rule is set only for a scalar field the kind has
  (`Schema::update`, `Repository::create` and every lens check it). What it may do: choose one of
  the values the replicas wrote, which the replica that found the clash writes as its own change, at its version
  and as its author. It can't write any other value or field: a result that isn't one of the values declines. A
  forged version's rule on a field that isn't a scalar is skipped. A settling write is marked by its commit's message
  (`sidedb: settle a concurrent write`), which anyone who can push can write: a write so marked is never settled
  against another so marked, so a forger gains only a clash that is reported instead of settled. Two replicas whose
  rules disagree settle once each at most, then report.
- **The search for clashes** (ADR-010, §3.3) is work done on a document a remote gave, and its cost grows with the square
  of the changes written apart from others: it stops at 2,000 in one item, which then lists none. A forger who writes
  that many into an item hides its clashes, and could have written the field itself. A clash's values and a side's
  author are data, as its writer claimed. A `ClashId` may come from outside, as a command's argument: its text is parsed
  strictly, one text for each clash, and `Clashes::settle` looks it up among the clashes there are.
- **An item's version** (ADR-016, §3.3) comes from outside, as a page's form or a command's argument. Its text is parsed
  strictly, one text for each version and at most 64 KiB, and it's looked up in the item's own history: one that isn't
  there is refused. It is neither signed nor secret. Naming one that wasn't read only makes the update a later or an
  earlier one, which anyone who may write can make.
- **Aggregates' expressions** (ADR-008, §2.5) are such expressions too, with the same checks and limits; each reads
  `item`, the linking item, never `neighbors`, and `Schema::update` refuses one naming its kind, relation or name
  wrongly. Each item gives at most one part per aggregate and per item it links to, so the parts table grows with the
  links the index holds already. A sum's parts are whatever numbers the items hold: an integer sum past 64 bits is
  summed again as a double rather than failing the write, so no item can make writes fail through an aggregate.
- **Who wrote an item** (SDB-39, §2.1) is a claim, not a proof: the author is the name and email the writing replica's
  git configuration or application gave, nothing checks them, and anyone who can push can write any author, or a
  document's `created` and `updated` values or a commit's stamp line by hand. They are data, as item text is: a
  record that doesn't read (not a map, no integer `at`) is none, a name or email that isn't a string is left out, and
  each is cut at 256 characters. `sidedb item history` escapes the author and the message's control characters, as
  `log` does. An application that must know who wrote something signs it itself. An author's email syncs to every
  replica and can't be purged (§3.6): a database whose author mode is name-only (`sidedb db update --author-mode
  name-only`) keeps it out.
- **A page's position** (ADR-009) may come from outside, as a link's parameter. Its text is parsed strictly, one text for
  each position, and its time and ID are bound as SQL arguments, never written into the statement. It is neither signed
  nor secret: it only chooses where a read starts, and holds an ID and a time its reader was already given.
- **The store's folder** is in the clone's git folder, which only the clone's user writes: sidedb trusts it as it
  trusts the clone itself. It is never committed or pushed, so nothing in it reaches another replica except through
  a sync's checked documents.
- **Its dependencies:** `loro`, `rusqlite` (bundled SQLite) and `cel` (ADR-005, pinned, its optional features off),
  through `cargo deny`.
- **CI:** the ref triggers nothing. A push to the branch (ADR-018) has no workflow file and says `[skip ci]`, which GitHub
  and GitLab honor; a system that runs on every branch needs a rule of its own.

## 6. The crate in public

- **Its own repository,** `solo-swe/sidedb`, Apache-2.0, on crates.io. Applications depend on it by version.
- **No application in it:** kinds and rules are the application's, given as its schema. Its tests use their own
  kinds.
- **Its API** ([ADR-006](adr/ADR-006-one-shape-for-the-api-and-the-command.md)), all at the crate root (`sidedb::X`),
  one tree with the `sidedb` command's (§4.4):
  - **The types:** `Repository`, a trait, databases by name (`databases`, `database(name)`, `default_database`, `set_default`,
    `show_default`, `clear_default`, `create(name)`, `sync`, `sync_with(&SyncOptions)`, `status`, `check(name)`, `check_all`; and `database_with(name)`,
    `default_database_with` and `create_with(name)`, builders for `SyncControl` and the first `SchemaChange`; ADR-012);
    `Database` (`show`, `update(&Settings)`, `delete`, `restore`, `revert(&Revision)`, `at(&Revision)`,
    `at_schema(&VersionId)`, `log(&LogQuery)`, `changes(&ChangesQuery)`, `cursor()`, `with_author`, `batch(work)`, `sync`, `sync_with(&SyncOptions)`, `status`, and its
    handles `items()`, `clashes()`, `schema()` and `events()`); `Items` (`list(&Query)`; `ids(&Query)` and
    `count(&Query)`, answered from the index without loading an item; `search(&SearchQuery)`, `show(&[ItemId])`, `links`,
    `history(id, &HistoryQuery)`, `create(&Kind, &Change)`, `update(id, &ItemVersion, &Change)`, `delete`, `restore`, `import`,
    `revert(ids, &Revision)`, `trim`); `Clashes` (`list(&ClashQuery)`, `settle(&ClashId, Option<Scalar>)`; ADR-010);
    `Schema`, the schema handle (`list`, `show(Option<&VersionId>)`,
    `update(&SchemaChange)`); `Events` (`list(&EventQuery)`, `count(&EventQuery, Width)`). A list of
    items, IDs, events or clashes, a search, a history and a log come as a `Page` (ADR-009); the others as an iterator, each
    entry loading as it's reached.
  - **The repositories:** `GitRepository::open(&RepositoryOptions::new(path))`, a git clone (§4.1, ADR-002), and
    `InMemoryRepository::new()`, for unit tests (`.replica()` gives another replica syncing in memory), both handing
    out `Database`.
  - **The schema:** `SchemaChange::first().kind("task", KindSchema::new()...)` for a first schema, and
    `SchemaChange::new(Lens::new()...)` for a lens from the head (`SchemaChange::parent`, `SchemaChange::from_json`);
    `KindSchema` (`derived`, `event`, `resolve`, `aggregate`), `FieldType`, `Lens`, `Mapping`, `EventRule`,
    `Aggregate` (`count`, `sum`, `when`; ADR-008), `VersionId`,
    `SchemaVersion`, `SchemaDescription` (§2.3, §2.5, §2.6).
  - **Writes and reads:** `Change::new().set(..).set_text(..)` and the other operations, given to `Items::create` or
    `Items::update`; `Query`, `Condition`, `CountQuery`, `ValueCount`, `SearchQuery`, `Order`, `SortKey`, `Page`, `Position`, `Direction`, `Edge`; `Item`, `ItemId`, `ItemVersion`, `Kind`, `Link`, `LinkId`, `Scalar`,
    `Value`, `Author`; `History`, `HistoryQuery`, `LogQuery`, `ItemRevision`, `ItemRevisionId` and `Revision` (§2.1, §2.4, §4.5).
  - **The changes feed:** `Database::changes(&ChangesQuery)` yields `Update`s (`Reset`, `Item`, `Removed`, `Clashes`,
    `Refused`, `SyncFailed`, `SyncRecovered`), each with a `Cursor`; `ChangesQuery::new().since(cursor).kind(k).follow().timeout(d)`
    (§3.5).
  - **Settings and sync:** `Settings` (the sync mode, `SyncMode`, manual or scheduled; the `SyncPolicy` schedule;
    `AuthorMode`, full or name-only), changed with `Database::update`, each replica's own and never synced; `SyncOptions`,
    `SyncReport`, `SyncStatus`, `SyncFailure`, `SyncFailureKind`, `SyncSchedule`, `DatabaseStatus`, `DatabaseInfo`, `DatabaseSummary`,
    `Clash`, `ClashSide`, `RefusedItem`, `Refusal`, `DatabaseRevision`, `RevertReport` and `EventCount` (§3.5, §3.6, §4.5).
  - **Health:** `HealthReport`, its `HealthFinding`s (`Severity`, `HealthCheck`) and a `CheckSummary` for each check (§4.1).
  - **The command's arguments:** the `cli` module, one argument type per subcommand converted into the domain types
    the methods take.
  - **Errors:** `Error` and `TransportError`, among them `DatabaseNotFound`, `NoDefaultDatabase`, `DatabaseExists`,
    `DatabaseDeleted`, `DatabaseNotDeleted`, `NoRemote`, `ReadOnly`, `UnreadableSchema`, `NewerDocumentFormat`,
    `LensRefused`, `ExpressionRefused` and the others a schema change is refused with (§2.6), and `Storage`, whose
    `StorageError` says why a database can't be read or written, and no more.
  - **Not public** ([ADR-014](adr/ADR-014-the-storage-engine-is-private.md)): the storage engine a `Database` runs on,
    and that it is Loro and SQLite: no public type names either. The store, the transport and the sync limits are the
    engine's, visible only to sidedb's tests and to the fuzzer (§5). An application needn't sync a database itself: every method syncs first when one is due by
    the schedule, unless its handle was opened to sync only when asked (§3.5).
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
4. **What changed, and when to sync** (§3.5; Hakan, in chat on 2026-12-16): sidedb schedules syncs, with no thread
   of its own; an opaque cursor, and the remote's commit reported beside it, never as it. Replaces "syncing is the
   application's to schedule" (§3.1). ADR-006 puts the sync inside every method and the feed in `Database::changes`.
5. **sidedb keeps the store** (§4.1; Hakan, in CR-25 on 2026-12-16;
   [ADR-002](adr/ADR-002-sidedb-keeps-the-store.md)): an application names a repository, never a file; the place is
   a hash in the clone's git folder, and its contents are no API. Replaces "the application's folder" of §4.1
   (`.git/atm/items.sqlite`) and a store opened on a file.
6. **Deleting and restoring a database are changes like any other** (§3.6; Hakan, in CR-25 on 2026-12-16;
   [ADR-003](adr/ADR-003-deleting-and-restoring-a-database.md)): by the database's name (`sidedb db delete`,
   `sidedb db restore`), carried by sync; a deletion sets items aside and never removes them, so it can be undone, and
   nothing in sidedb purges data. `sidedb db list` lists the clone's databases by name (`--include-deleted` the
   deleted ones).
7. **The schema lives in the database, and sidedb migrates by lenses** (§2.6; Hakan, in CR-25 on 2026-12-16;
   [ADR-004](adr/ADR-004-the-schema-lives-in-the-database.md)): the schema is a synced chain of versions, set with
   `Schema::update` (`sidedb schema update`); each change is a declarative, bidirectional lens (add, drop, rename,
   convert), not additive-only; items are translated on read, never rewritten, so sidedb works without an application. Replaces §2.6's migrations
   by application code.
8. **Derived fields and events are expressions in the schema** (§2.5; Hakan, in SDB-38 on 2026-12-16;
   [ADR-005](adr/ADR-005-derived-fields-as-expressions-in-the-schema.md)): CEL, through the pinned `cel` crate,
   checked where a schema is set and evaluated by sidedb in every store, so any program derives what the schema says.
9. **One shape for the API and the command** (§3.5, §4.4, §6; Hakan, in CR-39 on 2026-12-18;
   [ADR-006](adr/ADR-006-one-shape-for-the-api-and-the-command.md)): a `Repository` of databases, each a `Database`
   with `Items`, `Schema` and `Events` handles, and the `sidedb` command the same tree (a group a handle, a subcommand
   its method); `GitRepository` and `InMemoryRepository`; a database's settings kept in it; one changes feed; the
   rules settling concurrent writes in the schema (`KindSchema::resolve`). Replaces §6's API and narrows ADR-001's
   "kinds, rules and hooks are the application's" to nothing: every rule is the schema's.
10. **Revisions, not commits; undoing one change is the application's** (§4.5, §6; Hakan, in CR-43 on 2026-12-18;
    [ADR-007](adr/ADR-007-revisions-not-commits.md)): sidedb goes back to a database's or an item's
    revision and takes back no single change; the API names revisions (`ItemRevision`, `ItemRevisionId`,
    `DatabaseRevision`), never commits; Loro folds a peer's changes as it does by default.
11. **Aggregates over the items linking to an item** (§2.5, §6; Hakan, in CR-46 on 2026-12-18;
    [ADR-008](adr/ADR-008-aggregates-over-linking-items.md)): a count or a sum on the linked kind, over one kind's
    items linking by one relation, each one's part read from it alone and kept in the index, the total summed from
    the parts and read and queried as a derived field; never synced.
12. **Unsettled clashes are read from an item's history** (§3.3, §3.5, §4.2; Hakan, in CR-66 on 2026-12-23;
    [ADR-010](adr/ADR-010-unsettled-clashes.md)): every replica lists the same ones (`Database::clashes`), any later
    write of the field settles one, and a trim keeps them. Replaces the concurrent writes one replica's sync logged.

What sidedb's first ADR ([ADR-001](adr/ADR-001-the-model-sync-and-storage.md)) records:
- sidedb's model (§2) and its sync (§3), with Loro as the merge.
- Concurrent writes found from Loro's history, and handed to the rules (§3.3; the schema's since ADR-006).
- No archive: history trimmed behind every replica's version instead (§4.2).
- The encoding policy (§4.3).
