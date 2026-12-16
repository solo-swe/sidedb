# ADR-004: The schema lives in the database, and sidedb migrates by lenses

- **Status:** accepted, 2026-12-16 (Hakan, in CR-25); built in CR-25 (below, *As built*). Replaces the design's §2.6 migrations by
  application code (`Hook::migrate`, SDB-27 to SDB-30) and [ADR-001](ADR-001-the-model-sync-and-storage.md)'s
  "kinds, rules and hooks are the application's" for the schema's declarative part
- **Design:** §2.3, §2.6, §3.6, §4.4, §5, §6, §8 decision 7

## Context

sidedb has to be usable without an application: the `sidedb` command should sync, list, export, delete and restore
a database on its own. Today the schema is the application's code, passed to `Store::open_in_repository`. Without it,
sidedb can't index what a sync brings, and it can't migrate: a migration is a `Hook::migrate` step, which is code.

Replicas also run different versions for weeks: offline, or not upgraded. Code migrations (sidedb's, RxDB's) need
every replica to run the same code, and they rewrite data, so an older replica can't read what a newer one migrated.

Other databases solved this (CR-25's research):
- **Schema as data:** Datomic transacts attributes like data; TerminusDB versions the schema with the data, recording
  each commit's migration; Triplit and Jazz keep the schema in the store.
- **Migration by lenses:** Jazz v2 and Ink & Switch's Cambria describe each change between two versions as a
  declarative, bidirectional lens. Data is translated **when it's read, never rewritten**, so replicas on old and new
  versions keep reading each other's writes. Neither is additive-only: Jazz adds, drops (old readers get a
  `backwardsDefault`) and renames columns and tables, and refuses type changes; Cambria also converts types with a
  mapping each way (`convert`) and turns a value into a list and back (`wrap`, `head`).
- **Stable field identity:** Apache Iceberg, like protobuf's field numbers, keys stored data by an ID that never
  changes, so a rename touches only the schema.
- **Additive-only** is what Datomic recommends ("accretion") and what Triplit enforces, since they don't translate
  between versions. The lens-based systems drop that rule: translation in both directions is what lets them remove
  and change things safely.

## Decision

### The schema is data in the database

- **A document of its own,** under a reserved item ID, kind `sidedb.schema`, like the database's record (ADR-003): it
  syncs like an item, through any transport, and no application sees it as an item. For the git transport it is in
  the database ref's tree, so one push carries data and schema in one commit, and every past commit has the schema
  it was written against (`export --at`, `log`).
- **It holds the chain of versions.** A version is the schema's canonical JSON, named by its hash (Jazz's choice):
  kinds, their fields and types, what is indexed and searched. Each version but the first names its parent and the
  lens from it. Versions only accumulate, as the merge keeps every key.
- **Each item records the version it was written under,** in its document, replacing §2.6's per-kind `schema` map.

### Setting it

- **`sidedb setschema <name> <file>`, and `Store::set_schema`,** publish a version: a write like any other, carried by
  sync. The file is the new schema and its lens from the current version, JSON.
- **Checked when set:** the lens must lead from the parent to the new version, field by field, and use only the
  operations below. sidedb refuses anything else, saying what is missing (Jazz refuses a schema with no path the same
  way).
- **An application opens at a version:** `Store::open_in_repository(repo, name, schema)` keeps its signature. A schema
  already in the chain opens at that version; one that the chain lacks is published, when it carries a lens from the
  head; any other is refused. The `sidedb` command opens at the head.
- **Concurrent versions:** two replicas setting a schema at once make two heads, both kept (Jazz allows the same).
  Each replica writes under its own; reads between them go back to the common version and forward again, which can
  drop a value. The next `setschema` names one head as its parent; joining both is later work.

### The lens operations: not additive-only

A schema may grow, shrink and change. Fields and kinds can be added, **dropped**, **renamed** and **converted** to
another type, not only added. Datomic and Triplit keep to additive changes because they change data in place, or
because old clients would break. sidedb needs neither restriction, for two reasons:
- **Nothing is rewritten.** A dropped field's data stays in every document, so dropping loses nothing, and an older
  replica still reads and writes it.
- **Every lens runs both ways.** An older replica reads a newer one's writes through the backward direction, and a
  newer one reads an older one's through the forward direction.

Every field has a **physical key**, the name it was created with, which never changes. That makes most changes free.

| Operation | Forward | Backward (an older reader) |
|---|---|---|
| `add` a field, a kind | absent reads as its `default` | not seen |
| `drop` a field, a kind | not seen; the data stays | reads its `backwards_default` until a write |
| `rename` a field, a kind | a new name for the same physical key | the old name |
| `convert` a field's type | a mapping each way (a value to a list: `wrap`; a list to its first: `head`; a value to a value: a table) | the other mapping |
| `index`, `search`, `unindex` | the index's business: no translation | — |

- **A converted field gets a new physical key.** On read, of a field's keys, the latest write wins (Loro's order for
  a map key: Lamport time, then peer), translated to the reader's version. This keeps a scalar's last-writer-wins
  rule across versions.
- **Refused:** a `convert` without both mappings; converting a text or a counter field (Loro merges text character
  by character and sums a counter's changes, and no lens keeps that); optional to required without a default. Like
  Jazz, a lossy change is an `add` and a `drop`, said so when set.

### Reading and writing

- **Read:** an item written under version `v` is read under the reader's version `w` through the lenses on the path
  from `v` to `w`, backward then forward through their common version. Nothing is rewritten.
- **Write:** a write is under the writer's version, to its physical keys. A field another version renamed is the same
  key, so the merge combines them as today.
- **The index** is built at the version the store is opened at; opened at another, it's rebuilt (it is derived).

### What stays the application's

`derive` and `resolve` (§2.5, §3.3) stay hooks: they are rules, optional, and run where the application runs. Without
the application, sidedb records what they'd need (derived data to refresh, concurrent writes in the change log) and the
application catches up when it next opens. `Hook::migrate`, `KindSchema::version` and `writable_from`, the `remigrate`
table and `Error::NewerItem` go: the chain and its lenses replace them.

## Consequences

- **The `sidedb` command works without an application:** it opens a database at its schema's head, syncs, indexes,
  exports and sets the schema. Where it syncs and when are decided separately (a ref named from the database, a sync
  policy).
- **Replicas on any two published versions read each other.** An older replica sees a newer one's writes through the
  backward lenses; a new field it doesn't know reads as absent, and a write it makes keeps that field (Loro keeps the
  keys it doesn't touch).
- **Nothing is rewritten, so nothing is lost:** a dropped field's data stays, and a later version that adds it back
  under its physical key reads it again. Like ADR-003, it also means the schema can't purge data.
- **A read costs the lens path.** Most paths are renames and defaults: a lookup. A store opened at the head reads
  newest items with no translation.
- **Anyone who can push can set the schema for every replica** (§5). The schema document gets a sync's checks, its
  size is capped, an unknown operation is refused, and nothing it does rewrites data: a bad version is undone by
  another.
- **An older sidedb meets a lens operation it doesn't know:** it refuses to write under that chain and still reads up
  to the last version it understands (§4.3's rule).
- **Breaking for 0.1's API, before release:** `Hook::migrate` and the kind versions go; `Schema` gains a JSON form;
  `Store::set_schema` is new.
- **Work:** the schema document and its chain; the lens operations and their checks; translation on read; the index
  by version; `setschema`; removing §2.6's code migrations and their tests (SDB-28 to SDB-30). Then the command's sync.

## As built (CR-25)

The design's §2.6 has it in full. Where the build differs from the decision above, and why:

- **The chain is in the database's record** (ADR-003's document), one field per version, `schema:<id>`, not in a
  document of its own. The record already syncs with the items and is set aside from them; a second reserved
  document would have added nothing but another ID.
- **A version's id** is 32 hex digits from two 64-bit FNV-1a hashes of its JSON: no new dependency. It isn't a
  cryptographic hash, so it guards against mistakes, not against a forger (§5).
- **A converted field isn't read by the latest write's Lamport time:** Loro doesn't expose a map key's write time to
  compare two keys by. Instead each converted field keeps its lineage of keys, and a newer key holds the value only
  while its backward mapping gives what the older keys hold; a writer writes its own key and every older one, mapped
  back. A write at any version is read at every other, and the last of two sequential writes wins, as for a scalar.
- **Reading isn't through a common ancestor:** fields are keyed by their physical keys, so a reader reads any item
  by its own version's keys and lineages; a key its version doesn't know is carried through. Concurrent heads are
  allowed; `Schema::stored()` opens at the greatest.
- **An application's schema** is the chain in code (`Schema::new().kind(...)` then `.lens(...)`), and must start from
  the database's first version. Its versions the chain lacks are added with the store's first write or sync, not when
  it opens, so a store that only reads writes nothing.
- **A version a remote sends that can't be resolved** (it doesn't parse, its name isn't its hash, its parent is
  missing, a lens on its path doesn't apply) is counted, and the store reads and never writes
  (`Error::NewerSchema`): the decision's "refuses to write under that chain", for every such case.
- **No required fields:** sidedb has none, so "optional to required" doesn't arise.
- **A kind has a physical name too,** recorded in each item at creation, so a kind rename touches only the schema.
- **Each item records the version it was last written at,** `schema.version` in its document; the watch tells an
  application when items were written at a version its schema doesn't know (`Notice::NewerVersion`).
