# Changelog

What each release of sidedb and sidedb-cli changed. Before 1.0, a release may break the API and the data an earlier one
wrote (the design's §4.3); each break is named here under **Breaking**.

## Unreleased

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
- **A write derives again only what it can change** (SDB-43, SDB-44). A neighbor is derived again only when its kind's
  expressions read `neighbors` and what they read of one changed: a link, its tombstone, a field they read by name, or
  when it was last written. A task's title written in a sprint of 2,000 that counts its tasks done takes as long as an
  unlinked task's (0.9 ms, down from 39 ms).

### Fixed
- Counting events with a width past half of `i64`'s range, or times near its earliest, failed with a SQLite type
  error: the bucket overflowed. A bucket that would start before the earliest `i64` now starts there.
- A write derived again every item its item linked to, not only those it no longer links to: a task's write derived
  its sprint again even when nothing the sprint reads had changed.
