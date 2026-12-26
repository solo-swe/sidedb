# ADR-006: One shape for the API and the command

- **Status:** accepted, 2026-12-18 (Hakan, in CR-39, round 10); built in SDB-56. Replaces the design's §6 (what is public) and
  narrows [ADR-001](ADR-001-the-model-sync-and-storage.md)'s "kinds, rules and hooks are the application's" to nothing:
  the rules are the schema's ([ADR-004](ADR-004-the-schema-lives-in-the-database.md),
  [ADR-005](ADR-005-derived-fields-as-expressions-in-the-schema.md)), and so is the last hook left.
  [ADR-010](ADR-010-unsettled-clashes.md) changes §5: where unsettled clashes are kept, and that a rule's choice is
  always written. [ADR-012](ADR-012-opening-creating-and-syncing-a-database.md) changes how a database is opened, created
  and synced. [ADR-014](ADR-014-the-storage-engine-is-private.md) replaces §2's traits for a database and its handles
  with types, and `LoroSqliteDatabase` with a private engine
- **Design:** §2.5, §3.3, §3.6, §6

## Context

The library and the `sidedb` command grew apart:
- **The command reaches part of the library.** It lists, deletes and restores databases, sets a schema, exports,
  shows an item's history and the log, syncs and reports sync status. It can't query, search, read one item readably,
  follow links, write an item, undo, read the schema or the events, or follow changes.
- **Its names grew one at a time:** `listdbs`, `deletedb`, `restoredb`, `setschema`, `export --json`, with no common
  pattern.
- **The library has two shapes.** Database operations are associated functions named `*_in_repository` on `Store`;
  item operations are `Store` methods; reading the past goes through a separate `GitRepository`. A plain-folder
  `Store::open` and `FolderTransport` exist beside the repository, used only by sidedb's tests and the examples.
- **Parts of it have no command form:** `Hook` (Rust that derives data and resolves concurrent writes), the in-code
  `Schema` an application opens with, `Transport`, `SyncPolicy`. Each makes a database depend on an application's
  code, which ADR-004 and ADR-005 set out to end.
- **The command holds logic of its own:** it syncs when due around commands, formats status lines and log entries,
  and parses its arguments into library calls.

What established command-line tools do (researched for SDB-56): most multi-resource tools put the noun first and the
verb second (`gcloud compute instances list`, `az group create`, `gh issue view`, `turso db create`), and keep
whole-tool workflows as top-level verbs (`git status`, `dolt log`). The verbs that recur are `list`, `show` (or
`describe`/`view`), `create`, `update`, `delete`; gcloud adds `restore`, `import`, `export`.

## Decision

### 1. The command and the API are one tree

| Command | API |
|---|---|
| a group (`sidedb item`) | a handle (`db.items()`), its trait (`Items`) |
| a subcommand (`item list`) | the handle's method of the same name (`Items::list`) |
| a subcommand's arguments and flags | the method's arguments, from the library's argument type for it (`cli::ItemListArgs` → `Query`), one flag per field, kebab-case (`--created-by` is `Query::created_by`) |
| the output | the returned value: `Display` as text, `Serialize` with `--json` |
| a failure | the library's `Error`, its message as is |

The command does three things and nothing else:
1. **Parse:** clap's derive, into the library's argument types, then the library's conversion into the domain
   type the method takes. The command calls both; it writes neither.
2. **Call:** one method per subcommand. What the command does around the call today moves into the library: the
   sync that is due runs inside the database's methods ("sync is all internal to sidedb").
3. **Print:** `Display` for one line (a list's entries), the alternate form `{:#}` for one value in full (`show`),
   `Serialize` for `--json`. Today's status and log formatting moves into those impls.

**Lists return iterators:** `Result<impl Iterator<Item = Result<T>>>`. The query runs first (an error there is the
outer one); each entry loads as it is reached. The command prints each as it comes. ([ADR-009](ADR-009-pagination.md)
changed this for the lists that can be long: `items.list`, `items.ids`, `items.search`, `events.list` and `db.log` return a `Page`, and `items.history` has one.)

**Argument types and domain types are apart.** The domain types the API takes and returns (`Item`, `Query`,
`Change`, `EventQuery`, `Settings`, `SyncOptions`, `ChangesQuery`, `RepositoryOptions`) stay clean, intentional types:
typed fields (`Kind`, `Scalar`, `ItemId`, `Revision`, a time as a timestamp, `Order` and `Direction` as enums), no
clap attributes, no text left to interpret, and `Change` keeps its ordered list of operations. The command-line
form of each lives beside them in the library's `cli` module:
- one argument type per subcommand (`cli::ItemListArgs`, `cli::ItemUpdateArgs`, `cli::EventCountArgs`, …),
  deriving `clap::Args`, its fields the flags as given (`--eq status=open`, `--created-between A..B`,
  `--sync-every 5m`);
- one conversion per argument type into the domain types its method takes, `TryFrom`, which is where text becomes
  typed values and where a malformed flag fails with the library's `Error`;
- the subcommand tree itself (`cli::Command`), so the command's `main` parses it, calls the method with the
  converted arguments, and prints.

So each conversion is written once, in the library, and tested there with unit tests; an application taking the
same input from a person (a web form's `f=v`, a duration) can use it too.

**`clap` is a plain dependency of the `sidedb` crate** (decided in review): one build to test, no `cfg_attr` on every
field. It is already in the workspace, as the command's, so `cargo deny` vets nothing new.

### 2. Traits, with two repositories

```rust
pub trait Repository {
    type Database: Database;
    fn databases(&self, include_deleted: bool) -> Result<impl Iterator<Item = Result<DatabaseSummary>>>;
    fn database(&self, name: Option<&str>) -> Result<Self::Database>;   // None: the default
    fn set_default(&self, name: &str) -> Result<()>;
    fn show_default(&self) -> Result<Option<String>>;
    fn clear_default(&self) -> Result<()>;
    fn create(&self, name: &str, schema: Option<&SchemaChange>) -> Result<Self::Database>;
    fn sync(&self, options: &SyncOptions) -> Result<impl Iterator<Item = (String, Result<SyncReport>)>>;
    fn status(&self) -> Result<impl Iterator<Item = Result<DatabaseStatus>>>;
}

pub trait Database {
    fn show(&self) -> Result<DatabaseInfo>;
    fn update(&self, settings: &Settings) -> Result<DatabaseInfo>;
    fn delete(&self) -> Result<usize>;
    fn restore(&self) -> Result<usize>;
    fn revert(&self, to: &Revision) -> Result<RevertReport>;
    fn at(&self, revision: &Revision) -> Result<Self>;          // read-only, as it was
    fn at_schema(&self, version: &VersionId) -> Result<Self>;   // reads and writes at that version
    fn with_author(self, author: Author) -> Self;
    fn sync(&self, options: &SyncOptions) -> Result<SyncReport>;
    fn status(&self) -> Result<DatabaseStatus>;
    fn log(&self, limit: Option<usize>) -> Result<impl Iterator<Item = Result<DataCommit>>>;
    fn changes(&self, query: &ChangesQuery) -> Result<impl Iterator<Item = Result<Update>>>;
    fn items(&self) -> impl Items + '_;
    fn schema(&self) -> impl Schema + '_;
    fn events(&self) -> impl Events + '_;
}

pub trait Items {
    fn list(&self, query: &Query) -> Result<impl Iterator<Item = Result<Item>>>;
    fn search(&self, text: &str) -> Result<impl Iterator<Item = Result<Item>>>;
    fn show(&self, ids: &[ItemId]) -> Result<impl Iterator<Item = Result<Item>>>;
    fn links(&self, id: ItemId, rel: Option<&str>, direction: Direction) -> Result<Vec<Edge>>;
    fn history(&self, id: ItemId) -> Result<History>;
    fn create(&self, kind: &Kind, change: &Change) -> Result<ItemId>;
    fn update(&self, id: ItemId, change: &Change) -> Result<()>;
    fn delete(&self, ids: &[ItemId], message: Option<&str>) -> Result<()>;
    fn restore(&self, ids: &[ItemId], message: Option<&str>) -> Result<()>;
    fn import(&self, changes: &mut dyn std::io::Read) -> Result<Vec<ItemId>>;
    fn revert(&self, ids: &[ItemId], to: &Revision) -> Result<RevertReport>;
    fn trim(&self, id: ItemId) -> Result<()>;
}

pub trait Schema {
    fn list(&self) -> Result<impl Iterator<Item = Result<SchemaVersion>>>;
    fn show(&self, version: Option<&VersionId>) -> Result<SchemaDescription>;
    fn update(&self, change: &SchemaChange) -> Result<VersionId>;
}

pub trait Events {
    fn list(&self, query: &EventQuery) -> Result<impl Iterator<Item = Result<(ItemId, Event)>>>;
    fn count(&self, query: &EventQuery, width: Width) -> Result<Vec<EventCount>>;
}
```

Methods take `&self`: a handle opens its store on first use, read-only for a read and writable at the first write,
so no caller chooses (`--read-only` goes). A database another sidedb wrote with a newer schema or Loro opens
read-only as today, and a write fails with `Error::NewerSchema` or `Error::NewerLoro`.

**The implementations:**
- **`GitRepository`:** a git clone, opened with `GitRepository::open(&RepositoryOptions)` (`--repo`, default `.`;
  `--author`, default the clone's git user). Its databases are kept in the clone, as today (ADR-002), and sync over
  its `origin`.
- **`InMemoryRepository`:** nothing on disk. `InMemoryRepository::new()` makes one, and `repo.replica()` another that
  syncs with it, as a second clone would: tests of an application, sidedb's own included, sync replicas without git.
  It replaces `Store::in_memory`, `FolderTransport` and the folder-store tests.
- **`LoroSqliteDatabase`:** today's `Store`, renamed for what it is, a database's copy in one repository: Loro
  documents indexed in SQLite. Both repositories hand it out (`type Database = LoroSqliteDatabase`). `Items`,
  `Schema` and `Events` are implemented once, on its handles.

There is no `InMemoryDatabase`. What differs between the two repositories is where a database is kept and how it
syncs, not the database:

| | `GitRepository` | `InMemoryRepository` |
|---|---|---|
| the database | `LoroSqliteDatabase`, a SQLite file in the clone | `LoroSqliteDatabase`, an in-memory SQLite database (`Connection::open_in_memory`): no file |
| its sync | git processes, through the clone's `origin` | a shared copy held in the process's memory, which its replicas push to and pull from |
| for | applications; integration tests, through real git | unit tests |

`InMemoryRepository` is completely in memory: no file, no git, no process, no network, so it is the repository for
unit tests. It is what today's `Store::in_memory`, which sidedb's unit tests use, already is, plus an in-memory sync
between replicas. A test of git, of files shared by processes, or of the command uses a `GitRepository` on a real
clone and is an integration test, in `tests/`, as now.

Its databases are the same `LoroSqliteDatabase` as a clone's, so a unit test runs the real merge, index and
expressions. A second database implementation would repeat all of that and could behave differently from the one
applications ship with.

`Transport` becomes crate-internal: a repository owns its sync, git's or the in-memory one. AGENTS.md's "no abstraction only for a test" gets a
line: `InMemoryRepository` is a repository applications test against, not a fake of sidedb's.

### 3. The command tree, and what each calls

The global flags: `--repo <path>` and `--author 'Name <email>'` (`RepositoryOptions`), `--json`. Commands about one
database take `--db <name>`, and the reads among them `--at <rev>` (`db.at`) and `--schema-version <V>`
(`db.at_schema`).

**`--db` is required, unless the clone has a default database.** `sidedb db set-default <name>` sets one,
`show-default` shows it, `clear-default` takes it away. The default is the clone's own: kept by sidedb in the clone,
never synced, and not a git config key. Without `--db` and with no default, a command fails with an error saying to
name one or set a default; nothing is guessed, not even when the clone has one database. `set-default` refuses a
database the clone doesn't know (`db list` lists them). Deleting the default
database clears the default. In the API, `repo.database(None)` opens the default, so the command passes its `--db`
as it is and still only calls.

| Command | Today's API | New API |
|---|---|---|
| `db list [--include-deleted]` | `Store::databases_in_repository`; `databases_to_sync_in_repository` for the shared ones | `repo.databases(include_deleted)`: every database, the ones others shared but this clone hasn't synced yet too, so no `--shared` |
| `db show` | `schema_version`, `replica`, `sync_status_in_repository`, in pieces | `db.show()` → `DatabaseInfo` (items, replica, schema version, settings, sync status) |
| `db set-default <name>` | none | `repo.set_default(name)` |
| `db show-default` | none | `repo.show_default()` |
| `db clear-default` | none | `repo.clear_default()` |
| `db create <name> [--schema <file>]` | none: made at first open, or by `setschema` | `repo.create(name, schema)` |
| `db update --sync manual\|scheduled --sync-every 5m --sync-after-write 2s --backoff-cap 10m --author-mode name-only\|full` | `git config sidedb.<name>.*`; `SyncPolicy` given per call | `db.update(&Settings)`, kept in the database's local store |
| `db delete` | `Store::delete_in_repository` | `db.delete()` |
| `db restore` | `Store::restore_in_repository` | `db.restore()` |
| `db revert --to <rev>` | `GitRepository::past_state` + `Store::revert_to(past, None)` | `db.revert(&rev)` |
| `item list [--kind] [--eq f=v] [--is-in f=a,b] [--created-by] [--last-updated-by] [--created-between A..B] [--last-updated-between A..B] [--order f[:desc]] [--limit] [--include-deleted]` | `Store::query(&Query)` → IDs, then `get` each | `items.list(&query)` → items |
| `item search <text>` | `Store::search` → IDs | `items.search(text)` → items |
| `item show <id>...` | `Store::get`, `derived`, `export_items`, `export_items_derived` | `items.show(&ids)` |
| `item links <id> [--rel] [--direction in\|out\|both]` | `Store::links_of` | `items.links(id, rel, direction)` |
| `item create <kind> --set f=v --set-text f=… --push f=v --increment f=n --link rel=id [--message]` | `Store::put(Change::create(kind)…)` | `items.create(&kind, &change)` |
| `item update <id> --set … --unset f --insert-text f@N=… --delete-text f@N+L --unlink <link> [--message]` | `Store::put(Change::update(id)…)` | `items.update(id, &change)` |
| `item delete <id>... [--message]` | `Store::put(Change::update(id).delete())` | `items.delete(&ids, message)` |
| `item restore <id>... [--message]` | `Store::put(Change::update(id).restore())` | `items.restore(&ids, message)` |
| `item import <file>` | `Store::put_all` of Rust `Change`s | `items.import(reader)`: changes as JSON lines, one transaction |
| `item history <id>` | `Store::history` | `items.history(id)` |
| `item revert <id>... --to <rev>` | `Store::revert_item(id, commit)`; `Store::revert_to(past, Some(ids))` | `items.revert(&ids, &rev)` |
| `item trim <id>` | `Store::trim` | `items.trim(id)` |
| `schema list` | none: `schema_version` gives the head | `schema.list()` → each version, its parent and what it changed |
| `schema show [--version V]` | none | `schema.show(version)` → the kinds, fields, links, indexes, expressions, events and rules |
| `schema update <file>` | `Store::set_schema_in_repository`, `Store::set_schema` | `schema.update(&change)` |
| `event list [--kind] [--item] [--actor] [--group] [--from] [--until]` | `Store::events` | `events.list(&query)` |
| `event count --width 1d [--by-group] [filters]` | `Store::event_counts`, `event_counts_by_group` | `events.count(&query, width)`: `--by-group` is `EventQuery::by_group` |
| `sync [--db] [--if-due] [--message]` | `Store::sync_in_repository`, `sync_if_due_in_repository`, `databases_to_sync_in_repository`, `GitTransport::with_message` | `repo.sync(&options)`; `db.sync(&options)` |
| `status [--db]` | `Store::sync_status_in_repository` | `repo.status()`; `db.status()` |
| `log [--db] [--limit N]` | `GitRepository::last_sync_of(..).log(..)` | `db.log(limit)` |
| `changes [--since CURSOR] [--kind K] [--follow] [--timeout 30s]` | `Store::changes`; `Store::watch`, `watching()`; `sync_through` | `db.changes(&query)`: with `follow`, the iterator waits for the next change and syncs when due |

Today's `listdbs`, `deletedb`, `restoredb`, `setschema`, `export` and `history` go, with no aliases (before 1.0, a
break is made in place). `export --json` is `item list --json`: one item per line, in the export format (design
§4.4).

### 4. One way for each thing

- **The past:** `db.at(&rev)` (`--at`) gives the database as it was, read-only: every read works on it (`item
  list`, `show`, `search`, `links`, `schema show`, `event list`), and a write fails with `Error::ReadOnly`. No
  request carries its own revision, and `GitRepository::database_at`, `past_state` and `export` go.
- **A revision:** `Revision`, parsed from text: a commit or a tag (`log` lists them), or an item's history commit
  (`peer:counter`, from `item history`). `db.at` and `db.revert` take a database revision; `items.revert` takes either,
  a history commit with one item only.
- **Counting events:** one `count`; `--by-group` is a field of `EventQuery`, and each `EventCount` holds its bucket,
  its group (empty when not by group) and its count.
- **Derived fields:** part of every `Item` (from the index; for `db.at`, computed from the documents), so `--derived`
  and `Store::derived` go.
- **Changes:** one feed, `db.changes`, its `follow` field replacing `watch`, `watching()`, `sync_through` and
  `SyncPolicy` given per call. It carries what an application must not miss when sidedb syncs on its own schedule:
  item changes, sync failures, and unsettled clashes (§5), each at a cursor.
- **Settings:** each database's sync schedule and author mode are kept by sidedb, set by `db update`; the
  `sidedb.<name>.sync` and `.author` git config keys go. Which git remote a database syncs with stays the clone's
  (`origin`, or `sidedb.<name>.remote`): where it is shared is no command's business.

### 5. Nothing an application can do that the command can't

- **`Hook` goes.** Its `derive` is the schema's expressions already (ADR-005), and the tasks example uses them; no
  application implements `Hook`. Its `resolve` (choose a value for a concurrent write) becomes a rule in the schema,
  `Lens::resolve(kind, field, expression)`, which works as `Hook::resolve` did:
  - **Written, not worked out on reading.** The rule runs in the sync that finds the clash, where `Hook::resolve`
    runs, and its choice is written as the replica's own change, in the same transaction, and pushed. Every replica
    reads the value written, whatever rules it holds, so the database converges.
  - **The same on every replica.** The expression reads `item` and `values`, the concurrent values in one order
    (sorted), never "ours" and "theirs", so replicas holding the same rule choose the same value. Two replicas that
    resolve the same clash at once then write the same value, which is no clash. The rule is the one of the schema
    version the replica opens at: rules are part of the schema, which syncs, so there is no separate rule version.
    Two replicas at versions whose rules differ may write different values; that is a clash between two
    resolutions, and a resolution is never resolved again (no loop): the merge's own choice stands and it is
    reported.
  - **It may decline.** An expression that gives `null` chooses nothing: the merge's own choice stands and the
    clash is reported as unsettled, for the application to raise to a person (atm's conflicts entries, the design's
    §2.3). A rule chooses among the values written, so `null` is never a choice of "unset". With no rule for a
    field, every clash on it is unsettled, as today.
  - **Unsettled clashes are kept, not only returned.** A clash nobody settled is recorded in the database's local
    store when the sync finds it, whichever sync that is (a scheduled one inside sidedb, `sidedb sync`, another
    process), and comes out of the changes feed (`db.changes`, `sidedb changes`) as `Update::Clash`, at its place
    in the feed. An application reading from its cursor sees every clash since, with no callback. A
    `ConcurrentWrite` names its item, its field and the commits that wrote each value (`peer:counter`), so an
    application keys what it makes of it by them: two replicas reporting one clash give the same key.
- **The in-code `Schema` goes.** An application's schema is a chain of `SchemaChange`s, built with the `Lens` and
  `KindSchema` builders or read from JSON (the command's form). It ensures them with `schema.update`, a no-op for a
  version already stored, and opens at its own with `db.at_schema(&version)` (`--schema-version`), so an older build
  reads and writes at its version through the lenses, as today.
- **What stays the library's alone:** the builders (`Change::set`, `Query::kind`, `Lens::add_field`, …), which build
  the same domain types the command's arguments convert into; the value types (`Item`, `Scalar`, `Value`); and
  `InMemoryRepository`, a test's repository. The planned credential provider (SDB-53, SDB-54) will be the one
  exception: an application hands sidedb a token at run time, and the command's counterpart is git's own credential
  helper.

### 6. What goes from the public API

`Store` (now `LoroSqliteDatabase`, behind the traits), `Store::open`, `open_read_only`, `in_memory`, every
`*_in_repository` function, `GitRepository` as a reader of the remote (its job is the new `GitRepository`'s),
`GitDatabase`, `PastState`, `GitTransport`, `FolderTransport`, `Transport`, `Version`, `RemoteItem`,
`ReplicaRecord`, `sync`, `sync_with`, `sync_through`, `sync_if_due`, `SyncPolicy`, `Hook`, `DerivedData`, `Neighbor`,
`Schema` (the in-code one), `knows_version`, `put`, `put_all`, `get`, `query`, `derived`, `watch`, `watching`.

## Consequences

- One breaking release (0.3.0) changes every application's opening and writing code. The tasks example and its
  tests are rewritten against the traits, and atm moves to it when it takes 0.3.
- The command and the library can't drift: a capability is a method, and its command is a variant that calls it.
  A new method without a command, or a command doing more than parse, call and print, is a review finding.
- Tests: sidedb's own unit and integration tests open `InMemoryRepository` instead of `Store::in_memory` and
  `FolderTransport`; the command's tests stay integration tests through real git.
- Every application builds `clap` with the library, whether or not it uses `cli`: a few seconds of a clean build
  and more crates in its tree, for one build to test and argument parsing it can reuse.
- SDB-49 (undo one change, read an item at a commit) and SDB-51 (aggregates) are built in this shape: a method and
  its command together.

## Open questions for the review

1. ~~`--db` required, or the only database by default~~: decided in review, `--db` required unless the clone has
   a default set with `db set-default` (§3). No `SIDEDB_DB` variable: no use case beyond saving typing, and a
   variable left set acts on the wrong database.
2. ~~`Lens::resolve`~~: decided in review, built in this change with the kept clashes (§5).
3. ~~`item show` and `list` text~~: decided in review, one line per item for a list (`Display`: its ID, kind and
   scalar fields), the full item for `show` (`{:#}`); no title field in the schema.
4. ~~The `cli` feature, or `clap` as a plain dependency~~: decided in review, a plain dependency, with the
   argument types in `cli` and converted into clean domain types (§1).
