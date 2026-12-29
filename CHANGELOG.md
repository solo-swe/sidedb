# Changelog

What each release of sidedb and sidedb-cli changed. Before 1.0, a release may break the API and the data an earlier one
wrote (the design's §4.3); each break is named here under **Breaking**.

## 0.9.0 (2026-12-29)

### Added
- **OR in queries** (ADR-019): `Query::any_of` takes `Condition`s (`eq`, `is_in`, `empty`), on one field or several, and an
  item matches at least one of them. `sidedb item list`, `ids` and `count` have `--any-of FIELD=A,B`, or `--any-of FIELD`
  for nothing in the field; given several times, any one of them will do.

### Fixed
- **`Repository::status` no longer syncs.** It pushed the writes a `SyncControl::Manual` handle had left waiting, and synced
  a database that was due. On an `InMemoryRepository`, `databases` did too.
- **`sidedb status` says that syncing fails whenever it does.** It compared the last failure's time with the last success's,
  so a clock set back could hide a failure, or keep showing one that was over.

## 0.8.0 (2026-12-28)

### Breaking
- **`Database` is a type, and what it runs on is private** (ADR-014). `Database`, `Items`, `Clashes`, `Schema` and `Events`
  were traits; they are types with the same methods. An application no longer imports them to call a method, and can't
  implement them: `InMemoryRepository` is for its tests.

  | 0.7 | 0.8 |
  |---|---|
  | `LoroSqliteDatabase` | `Database` |
  | `impl Database`, `R::Database` | `Database` |
  | `use sidedb::{Database, Items as _}` to call their methods | no import |

- `From<Scalar> for loro::LoroValue` is gone.
- **Errors no longer hold `rusqlite`'s or `loro`'s types.** `StorageError` gives the message alone.

  | 0.7 | 0.8 |
  |---|---|
  | `Error::Sqlite`, `Error::Loro`, `Error::LoroExport` | `Error::Storage` |
  | `Error::Sqlite` for a search text that can't be parsed | `Error::InvalidArgument` |
  | `Error::NewerLoro`, `TransportError::NewerLoro` | `Error::NewerDocumentFormat`, `TransportError::NewerDocumentFormat` |

- **An update names the version of the item it was made from** (ADR-016). Two processes that read an item and each set one
  field no longer overwrite one another: a late update is merged with what changed since, and refused, nothing written,
  only when the two give one field different values.

  | 0.7 | 0.8 |
  |---|---|
  | `items.update(id, &change)?` | `items.update(id, item.version(), &change)?`, which returns the version it wrote |
  | `sidedb item update <ID> --set …` | `sidedb item update <ID> --read-at <VERSION> --set …`; the version is in `item show` and `--json` |
  | `{"update": "<ID>", "ops": […]}` in an import | `{"update": "<ID>", "read_at": "<VERSION>", "ops": […]}` |

  - New: `Item::version`, `ItemVersion` (with a text form, for a page's form), `Error::Conflict`, `Error::UnknownVersion`.
  - What is stored doesn't change. An item's JSON has one more field, `version`.

- For an application's own implementation of `Repository`: it requires `check` and `check_all`.

### Added
- **A database's health is checked when you ask** (ADR-017): `sidedb doctor`, `Repository::check(name)` and `check_all`.
  The `HealthReport` has an error for a damaged file, a document that doesn't read, an index that isn't what the
  documents give, and data a later sidedb wrote; and a warning for links to items that aren't here, a sync that fails and
  clashes to settle. The database is checked as it is: not opened, changed or synced. `sidedb doctor` finds a damaged
  database that `db list` leaves out.
- **A database syncs also where the host takes only branches and tags** (ADR-018). When the remote refuses sidedb's ref, the
  same sync pushes to a branch, `sidedb/db/<name>`, and every clone follows it by itself. An application has nothing to do.
  `git config sidedb.<name>.place branch` uses the branch from the start; `ref` never makes one.
  - **Upgrade every clone of such a database:** 0.7 and older don't see the branch. What they still push to the ref is
    merged into the branch, but they see none of what others write there.
- **A sync failure has a kind:** `SyncFailure::kind`, and `TransportError::failure_kind` for a sync asked for:
  `Unreachable` (offline, or no repository there), `Refused` (the remote declined: a login, a permission, a hook)
  or `Other`. `--json` has it as `kind`.
- **The store file's format goes to 10** as it is opened: an older sidedb refuses the file after that. What syncs doesn't
  change.

### Fixed
- **A handle no longer repeats a sync another one has under way** (ADR-015): while a write was being pushed, every other
  managed handle found it still due, and its next call pushed it again and waited as long.
- **A sync fails when its connection goes silent for a minute** (ADR-015), where git, and the call that synced, waited for
  good. It is `Unreachable`, and tried again later. Your own `http.lowSpeedLimit`, `http.lowSpeedTime` or ssh command is
  used as it is; with an ssh command of your own, set its limits there.
- **`Items::revert` works on an item whose history was trimmed,** back to the oldest revision the trim kept. It refused each
  of them as unknown.

## 0.7.0 (2026-12-24)

### Breaking
- **Databases are opened and created by name** (ADR-012). An option goes through a builder:

  | 0.6 | 0.7 |
  |---|---|
  | `repo.database(Some("tasks"))` | `repo.database("tasks")` |
  | `repo.database(None)` | `repo.default_database()` |
  | `repo.create("tasks", None)` | `repo.create("tasks")` |
  | `repo.create("tasks", Some(&schema))` | `repo.create_with("tasks").schema(&schema).build()` |

- **`Database::sync` takes no options, and syncs only if a sync is due.** `sync_with` takes them, and `SyncOptions::now`
  replaces the default that `SyncOptions::if_due` turned off. `Repository::sync` has changed the same way.

  | 0.6 | 0.7 |
  |---|---|
  | `db.sync(&SyncOptions::new())` | `db.sync_with(&SyncOptions::new().now())` |
  | `db.sync(&SyncOptions::new().if_due())` | `db.sync()` |

- **A sync returns `Option<SyncReport>`,** `None` when none was due. One that was due and that the remote failed is an
  error; `if_due` gave an empty report for both.
- `SyncMode::Manual` databases are synced by `Database::sync` and `Repository::sync` when a sync is due, and so by
  `sidedb sync --if-due`, which left them out.
- For an application's own implementations: `Repository` requires `open_database`, `create_database` and `sync_with`, in
  place of `database`, `create` and `sync`; `Database` requires `cursor` and `batch`, and `sync_with` in place of `sync`.

### Added
- **A handle that syncs only when asked** (ADR-012): `repo.database_with("tasks").sync(SyncControl::Manual).build()`. None
  of its methods syncs, nor a feed it follows, nor dropping it; `db.sync()` does. The database's settings stay as they
  are, and other handles and processes sync it as before.
- **`Database::batch(|db| { … })`** (ADR-012): several operations with no sync between them, then one sync if one is due.
  It isn't a transaction: an error undoes no write.
- **`Database::cursor()`**: the cursor after the latest change, without reading any item, in microseconds whatever the
  database holds. Compare it to tell whether an answer you served still holds, or start a feed from now with
  `ChangesQuery::since`.

### Changed
- A schema change, and the deletion or restore of a database that holds nothing, move the change feed's cursor. The feed
  gives no update for them.
- A schema change is a pending write until a sync pushed it, as an item's change is: it's pushed soon after it's made, not
  with the next periodic sync.
- `sidedb sync --if-due` says on stderr when the remote failed. It still succeeds then, as before.

## 0.6.0 (2026-12-24)

### Breaking
- **`Query::eq` with null, and `is_in` with null among its values, also find the items where the field was never set.**
  They found only a null that was written.
- **A filter on an indexed scalar field finds the items whose value is a list holding the value asked for.** It found none
  of them.
- **`Order` is no longer `Copy`,** as one may hold fields: clone it to use it twice.
- `Items` has one more required method, `count_by`, for an application's own implementation of it. In `sidedb::cli`,
  `ItemCommand::Count` holds an `ItemCountArgs`, whose `items` are the `ItemListArgs` it held.
- A schema change that gives a kind more than 500 indexed and derived fields is refused (`Error::SchemaChangeRefused`).

### Added
- **Lists in the order of your own fields** (ADR-011): `Order::by([SortKey::descending("ready"), "rank".into()])` orders by
  indexed and derived fields, each its own way, with pages as in the other orders. In the command,
  `--order ready:desc,rank`.
  - `KindSchema::index_by` declares an index for such an order, so that a page is read from it, wherever it starts. In a
    schema's JSON it's `"index_by": [["ready:desc", "rank"]]`, and in a lens `Lens::index_by` and `unindex_by`.
  - Once a database's schema has `index_by`, an earlier sidedb reads the database and doesn't write to it
    (`Error::UnreadableSchema`): upgrade every replica first.
- **Counts by value** (ADR-011): `Items::count_by(&CountQuery::new(query, "labels"))` gives how many of the query's items
  have each label, or each value of any indexed or derived field, and last how many have none: a `Page<ValueCount>`. In
  the command, `sidedb item count --kind task --by labels`.
- **Lists are indexed by their elements** (ADR-011): with a list in `KindSchema::index`, `Query::eq("labels", "ui")` finds
  the items labeled `ui`, and `is_in` those with any of several labels. It works for a list field, and for a scalar
  holding a list. A list that a schema already named in `index`, which did nothing, is indexed from now on.
- **`Query::empty`**, and `--empty` in the command: the items with nothing in a field, that is no value, null or an empty
  list.

### Changed
- The index keeps a kind's indexed and derived fields in one row per item. Each database's index is rebuilt once, the
  first time it's opened. Documents are unchanged.
- **Reads and writes of items written several times are faster:** with items written 6 times each, a page of 50 takes
  0.76 ms (it was 2.4 ms) and a write 133 µs (260 µs). An item that an earlier sidedb wrote gets faster to read with its
  next write.

## 0.5.0 (2026-12-24)

### Breaking
- **A clash is a `Clash`, no longer a `ConcurrentWrite`** (below). It has `sides`, two or more, each with its value, its
  revision, its author and its time, in place of `ours`, `theirs`, `our_revision` and `their_revision`.
  - `SyncReport::concurrent_writes` is `SyncReport::clashes`: the clashes the sync brought to this replica, whichever
    replica merged them, that no rule settled.
  - `Update::Clash { clash }` is `Update::Clashes { item, clashes }`: all of the item's unsettled clashes as they are now,
    none once the last is settled. Replace what you show for the item. A feed read from the start gives them after
    the items. `sidedb changes` prints `clashes`, and with `--json` `"update": "clashes"`.
  - `Database` has one more required method, `clashes`.
- **The store's file is in format 8.** A file in an earlier format is upgraded when the database is first opened; an
  earlier sidedb refuses it (`Error::NewerStoreFormat`). Documents are unchanged, and replicas of 0.4 and 0.5 sync.

### Added
- **Unsettled clashes are listed and settled** (ADR-010). When two replicas write one scalar field apart and no rule
  settles it, every replica lists the clash, with each value and who wrote it, until someone settles it:
  `db.clashes().list(&ClashQuery::new())?`, and `db.clashes().settle(&clash.id, Some(value))?`. In the command,
  `sidedb clash list` and `sidedb clash settle <CLASH> --value <VALUE>` or `--unset`.
  - Any later write of the field settles it too, by a replica that held both values. A field saved with the value it has
    writes nothing, and settles nothing.
  - A settlement is refused (`Error::ClashChanged`) when another value arrived since, or someone settled the clash.
  - A clash is no longer forgotten with the change log, or by a trim, unless its document is over 8 MiB.
  - Clashes made before the upgrade are listed too: a database without rules may list many at first.
- **A search of one kind:** `SearchQuery::kind`, and `--kind` on `sidedb item search`. The filter is part of the
  search, so a page holds as many of that kind as its limit. A position is good for the text and the kind it was made
  with; one from a search without a kind is as before.
- **Lists are searched:** a field in `KindSchema::search` may be a list, or a scalar holding one, and its strings are
  found. For a list whose entries are maps, `KindSchema::search_entries("notes", "text")` names the one value of an
  entry to search. In a schema's JSON it's `"search_entries": {"notes": "text"}`, and in a lens
  `Lens::search_entries`, the operation `search_entries`.
  - A list that a schema already named in `search`, which did nothing, is searched from now on.
  - Once a database's schema has `search_entries`, an earlier sidedb reads the database and doesn't write to it
    (`Error::UnreadableSchema`): upgrade every replica first.
- **The changes feed says when syncing works again:** `Update::SyncRecovered`, with the time of the sync that
  succeeded, once after an `Update::SyncFailed`. `sidedb changes` prints `sync recovered`, and with `--json`
  `"update": "sync_recovered"`.

### Fixed
- A followed feed says at once that its own sync failed. It said so only when its next sync was due, a minute or more
  later, or at the next change.

### Changed
- **A rule's choice is always written,** also when the merge kept that value already, since only a write settles a clash
  for every replica. `values` holds each value once, and more than two when more than two replicas wrote the field.
- A rule added later settles an older clash the next time a sync pulls its item.
- Each database's index is rebuilt once, the first time it's opened. Documents are unchanged.

## 0.4.0 (2026-12-23)

### Breaking
- **`Items::list`, `Items::ids` and `Events::list` return a `Page`** (below), its entries loaded, in place of an iterator
  or a `Vec`. `for item in db.items().list(&query)?` gives each item, no longer a `Result`; the IDs are in
  `ids(&query)?.entries`; `.count()` is `.entries.len()`, or `Items::count`, which loads nothing. A list without a limit
  holds every item in memory.
- **`Items::search` takes a `SearchQuery`** in place of its text, and returns a `Page`:
  `db.items().search(&SearchQuery::new("loro AND page"))?`. `sidedb item search` prints the `next` line (below) when
  there are more than 1,000 matches.
- **`Items::history` takes a `HistoryQuery`,** and `History::revisions` is a `Page`:
  `db.items().history(id, &HistoryQuery::new())?.revisions.entries`. As the library's JSON, a `History` has its
  revisions in `revisions.entries`; what `sidedb item history --json` prints of them hasn't changed.
- **`Database::log` takes a `LogQuery`** in place of its `Option<usize>`, and returns a `Page`:
  `db.log(&LogQuery::new().limit(20))?`.
- **`sidedb log` lists every sync without `--limit`,** as every list does, where it stopped at 100.
- **A list refuses a limit of 0,** which gave an empty one.
- **`sidedb item list` and `item ids` print one line more when `--limit` leaves items out:** `next` and a position,
  or `{"next": "…"}` with `--json`.
- Documents are unchanged; each database's index is rebuilt once, the first time it's opened.

### Added
- **A long list is read a page at a time** (ADR-009): with a limit, `Items::list` and `Items::ids` give that many and the
  `Position` the rest starts after, which `Query::after` takes. A position is text, so a link or a script can hold it.
  In the command: `--after` on `item list`, `item ids` and `item count`. A page of 50 from the middle of 10,000 items,
  the latest changed first, takes 1.0 ms, and 19 µs as IDs (Linux, in memory).
- **Events too, and newest first:** `EventQuery::limit` and `after`, which `Events::count` refuses, and
  `EventQuery::newest_first`. In the command: `--limit`, `--after` and `--newest-first` on `event list`. A page of 50
  from the middle of 5,000 events takes 47 µs, and all of them 1.9 ms (Linux, in memory).
- **A search past its first 1,000 matches:** `SearchQuery::limit` sets how many it gives, and `SearchQuery::after` goes
  on from there. In the command: `--limit` and `--after` on `item search`.
- **Pages of an item's history and of a database's log:** `HistoryQuery` has `newest_first`, `limit` and `after`, and
  `LogQuery` has `limit` and `after`. In the command: `--newest-first`, `--limit` and `--after` on `item history`, and
  `--after` on `log`.

### Changed
- **A list by time is read from an index, no longer sorted:** the IDs of the 50 items changed latest of 10,000 take 17 µs,
  from 1.5 ms.

### Fixed
- **An item's history costs in proportion to its length.** `Items::history`, and `sidedb item history`, compared the
  item's states before and after each revision, which replays its document for each one: a history of 1,000 revisions
  took 171 ms and one of 3,000 took 1.7 s (Linux, in memory). They now take 1.1 ms and 3.3 ms, as what a revision
  changed is read from its own operations. `ItemRevision::changed` is the same, except that a field a revision wrote and
  set back to what it was is now among them.

## 0.3.0 (2026-12-18)

### Breaking
- **`Items` has two more required methods, `ids` and `count`** (below): an application's own implementation of
  `Items` adds them. A database's data is unchanged: 0.2.0 and this release open each other's files.

### Added
- **A query's IDs and its count, without loading the items:** `Items::ids(&Query)` and `Items::count(&Query)`, and
  `sidedb item ids` and `sidedb item count` with `item list`'s filters. Each matches what `Items::list` lists, deleted
  items, the order and the limit as it does, answered from the index: 5,000 matches of 10,000 items take 2.1 ms as
  IDs and 1.8 ms counted, where listing them takes 111 ms (Linux, in memory).

### Fixed
- **A call costs the same whatever the database's size.** In 0.2.0 every call, a read of one item too, cost time in
  proportion to the database's items: what each call does first, bringing the store in line with the database's
  record and looking for a sync that's due, read every item's version, decoded the record twice, and read the sync
  schedule of a database synced only when asked. A read of one item took 2.1 ms at 10,000 items and 5.3 ms at 30,000
  (Linux, in memory); it now takes 0.04 ms at both. After a deletion and a restore, whose record names every item set
  aside, it took 12 ms and 60 ms; it now takes 0.02 ms. The record is decoded again only when it changed, the sync's
  schedule is read only when a sync can be made, and the first write a sync hasn't pushed is found from the last push
  up. A deleted database's calls still read the IDs of what it set aside.
- **A restore gives the speed back everywhere, not only to calls.** The database's record kept naming every item a
  restored deletion had set aside, so a sync, `db show`, the database list and a schema update read them all, each
  time, on every replica: 5.5 ms at 10,000 items. A restore now drops them from the record, a replica that named
  items for a deletion restored meanwhile drops those too, and the syncs trim the record's history once every replica
  holds the restore: the record of 10,000 items deleted and restored reads in 0.4 ms and takes 183 KB, from 482 KB.
  0.2.0 replicas read it as before.

## 0.2.0 (2026-12-18)

### Breaking
- **One shape for the API and the command** ([ADR-006](docs/adr/ADR-006-one-shape-for-the-api-and-the-command.md)).
  A `Repository` keeps databases by name; a `Database`'s items, schema and events are handles of their own (`Items`,
  `Schema`, `Events`). `GitRepository` (a clone) and `InMemoryRepository` (unit tests) hand out the same
  `LoroSqliteDatabase`. Everything is at the crate root: there is no `sidedb::api`.
  - `Store` and its methods are gone: `Store::open_in_repository` is `GitRepository::open` then
    `Repository::database` or `Repository::create`; `put` is `Items::create` or `Items::update`; `get`, `query`,
    `search` are `Items::show`, `Items::list`, `Items::search`; `revert_to` and `revert_item` are `Database::revert`
    and `Items::revert`; `set_schema` is `Schema::update`; `delete_in_repository` and `restore_in_repository` are
    `Database::delete` and `Database::restore`; `events` and `event_counts` are `Events::list` and `Events::count`.
  - The schema struct is gone: a first schema is `SchemaChange::first().kind(...)`, a new version
    `SchemaChange::new(lens)`; `Schema` is now the schema handle. An older build opens at its own version with
    `Database::at_schema`. `Error::SchemaNotInChain` is gone with it: a first schema for a database that has one is
    `Error::SchemaChangeRefused`.
  - Sync is sidedb's: every method syncs first when one is due, and `Database::sync` syncs now.
    `Store::sync_through`, `sync_if_due`, `changes` and `watch` are gone; `Database::changes` is one feed of
    `Update`s (items, clashes no rule settled, refused documents, sync failures), each at a cursor.
  - A database's settings (manual or scheduled sync, the schedule, the author mode) are each replica's own, kept in
    its copy of the database and never synced, and changed with `Database::update`. The git config keys `sidedb.<name>.sync` and `sidedb.<name>.author` are no longer
    read.
  - Hooks are gone. The resolve hook is a CEL rule, `KindSchema::resolve`.
  - The folder transport is gone. `Transport`, `GitTransport` and `SyncLimits` are internal.
  - The export is gone (`sidedb export`, `Store::export*`, `GitRepository::export` and the `sidedb_export` format):
    an item's JSON is the `Item`'s, what `sidedb item list --json` and `item show --json` print, one line per item. It
    has no history summary, and adds `"derived"`, what the schema derives for it (a boolean as 1 or 0).
  - The command is the same tree as the API: `sidedb db`, `item`, `schema` and `event` groups, and `sync`, `status`,
    `log` and `changes`. `listdbs`, `deletedb`, `restoredb`, `setschema` and `export` are gone; reads take
    `--at <sync or tag>` and `--schema-version <V>`.
- **Revisions, not commits** ([ADR-007](docs/adr/ADR-007-revisions-not-commits.md)): the API never says "commit".
  `Commit` is `ItemRevision`, `CommitId` is `ItemRevisionId`, `History::commits` is `History::revisions`,
  `MalformedCommitId` is `MalformedItemRevisionId`, `Error::UnknownCommit { item, commit }` is
  `Error::UnknownRevision { item, revision }`, `DataCommit` is `DatabaseRevision`, `ConcurrentWrite::our_commit` and
  `their_commit` are `our_revision` and `their_revision`, and `SyncStatus::last_commit` is `last_revision`. The JSON
  the command prints renames the same keys, and `item history` says "revisions". There are no aliases. The stored
  data doesn't change.
- **The store's file is in format 7**, which records the revisions that wrote each value of a clash. A file in an
  earlier format is upgraded when the database is first opened; an earlier sidedb refuses it
  (`Error::NewerStoreFormat`).
- **An event's `what` is now `subject`**: `Event::subject`, `EventRule::subject`, `"subject"` in a schema's JSON.
  There is no alias: a schema version that names `what` doesn't read. A database whose schema has one is read and
  never written (`Error::UnreadableSchema` on a write). The index is rebuilt from the documents at the first open.
- **`Error::NewerSchema` is now `Error::UnreadableSchema`:** a schema version this sidedb can't read may come from a
  later sidedb, from one before a format change, or from a forger, so the name no longer says which. Its message says
  both what to do for a later sidedb's (upgrade) and for one from before a format change (create the database again).

### Added
- **`sidedb status`** shows how each database's syncing goes, a line per database: when it last synced, a failure
  since (when, how many in a row, the first line of what git said), when it syncs next, and whether writes wait to be
  shared. It syncs nothing, so a failure the backoff keeps quiet shows there.
- **Guides:** [what you get from a local-first database](docs/SideDBConsistencyGuide.md), what holds across copies and
  what an application keeps right itself, and the derived data guide's *Aggregates*. `FieldType::Counter`'s docs say
  what a counter is for: facts each replica adds on its own, not counts of items' state.
- **`db show` says why writes are refused:** `DatabaseInfo::unreadable_schema_versions` counts the schema versions this
  sidedb can't read, and `db show` prints `writes: refused, …` when there are any.
- **An event's group:** `EventRule::group` (an expression), indexed. `EventQuery::group` narrows any event query to
  one group, and `EventQuery::by_group` makes `Events::count` count every group's events in time buckets at once.
- **A clash names its revisions:** `ConcurrentWrite::our_revision` and `their_revision`, so the same clash found on two
  replicas reads as the same.
- **Aggregates** ([ADR-008](docs/adr/ADR-008-aggregates-over-linking-items.md)): a count or a sum over the items
  linking to an item, kept as a field of it (`KindSchema::aggregate`, `Aggregate::count`, `Aggregate::sum`,
  `Aggregate::when`; `"aggregates"` in a kind's JSON; `add_aggregate` and `drop_aggregate` in a lens). Each linking
  item's part is read from it alone and kept in the index, so a write reads no other item, and a change two replicas
  made apart counts once. Read and queried as a derived field. The index is rebuilt once, for its new table.

### Changed
- **git never waits on anyone, on any system** (SDB-45): no console window on Windows, no terminal prompt, no askpass
  program, no Git Credential Manager dialog, and ssh in batch mode unless the user names their own ssh command. A
  credential git lacks, an unknown host key or a key's passphrase fails the sync, recorded in its status, rather than
  waits.
- **A push is one `git fast-import`** from memory (SDB-42): the documents, `store.json`, the replicas file and the
  commit in one pack, with no temporary files. A first push of 10,000 items takes about 1 s on Windows, down from 39 to
  64 s, and 0.38 s on Linux, down from 1.05 s.
- **A small sync is cheaper** (SDB-46): a push records its own blobs' versions, so the next sync reads none of what this
  replica wrote back; what it does read comes in one `git cat-file --batch`, and git's configuration is read once, not
  one key at a time. A damaged clone missing an item's blob now fails the sync instead of stopping the process.
- **A write derives again only what it can change** (SDB-43, SDB-44). A neighbor is derived again only when its kind's
  expressions read `neighbors` and what they read of one changed: a link, its tombstone, a field they read by name, or
  when it was last written. A task's title written in a sprint of 2,000 that counts its tasks done takes as long as an
  unlinked task's (0.9 ms, down from 39 ms).

### Fixed
- Counting events with a width past half of `i64`'s range, or times near its earliest, failed with a SQLite type
  error: the bucket overflowed. A bucket that would start before the earliest `i64` now starts there.
- A write derived again every item its item linked to, not only those it no longer links to: a task's write derived
  its sprint again even when nothing the sprint reads had changed.
