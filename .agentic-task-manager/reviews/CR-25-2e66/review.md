+++
id = "01a27fd0-cb6e-7041-a44a-f6eb26e32e66"
number = 25
title = "The tasks README: what the examples show, how to try them, two replicas through git"
status = "open"
tasks = ["SDB-26"]
author = "claude:dfa9ff76"
reviewers = []
created = 2026-12-16T17:05:19Z
updated = 2026-12-16T22:51:27Z
+++

## What changed (round 7: step 3 of 4, ADR-004 built)

The schema now lives in the database, as ADR-004 decided. Migration by application code is gone. sidedb translates
items through bidirectional lenses when it reads them, and never rewrites them.

- **The chain of versions** is in the database's record, one field per version, `schema:<id>`, each holding the
  version's JSON:
  - a first version is its kinds;
  - every later one is a parent and a lens.
  - It syncs with the record.
- **Version ids:** the id is the hash of the version's JSON. A version whose name isn't its hash is not used.
- **Resolving the chain:** `SchemaChain::of` resolves every version's kinds once, from its parent's.
- **Unreadable versions:** a version that doesn't resolve is counted as unreadable. Causes:
  - it doesn't parse;
  - its name isn't its hash;
  - its parent is missing;
  - a lens on its path doesn't apply;
  - it is part of a loop.
- **A store with an unreadable version** reads and never writes (`Error::NewerSchema`).
- **Lenses** (`src/schema/lens.rs`) are not additive-only:
  - add, drop and rename, for kinds and for fields;
  - convert a field, with a mapping each way: wrap/head between a scalar and a list, or a table each way between
    scalars;
  - add and drop links;
  - index, search and derive, and their reverses.
  - Text and counter fields can't be converted: no lens keeps how they merge.
- **Reading and writing at any version:**
  - Each field has a physical key. A converted field gets a fresh one (`name~<8 hex>`) and keeps its lineage.
  - A reader reads by its own version's keys.
  - A writer writes its key and every older key in the lineage, mapped back.
  - So two versions read each other's writes, and the last of two sequential writes wins.
- **An application's schema** is a first version plus lenses (`Schema::new().kind(..).lens(..)`).
  - The versions it adds go into the record with the store's first write or sync, not when it opens.
  - `Schema::stored()` opens at the database's head. That is what `sidedb` uses.
- **`sidedb setschema <name> <file>`** adds a version from JSON. The next sync shares it.
  - Library side: `Store::set_schema` and `set_schema_in_repository`.
- **New public API:** `Store::knows_version`, which `watch`'s `NewerVersion` notice uses.
- **Removed:**
  - `Hook::migrate`, per-kind versions, `writable_from`, `NewerItem` and `Refusal::Migration`, and `store/migrate.rs`;
  - store format 6 drops `remigrate` and the change log's `version` column;
  - index format 4 drops `item_index.version`.
- **Docs:**
  - the design's §2.6 is rewritten;
  - §3.5, §3.6, §4.5, §5 and §6 no longer describe migrations;
  - ADR-004 is marked built and has an *As built* section;
  - the README, the CLI README and the tasks example README are updated.
  - The README's *Use* now syncs with `GitTransport::for_database(".", "myapp")`: no ref names.
- **Examples:** the task example has a single first version. It cleans labels when it reads them, instead of
  migrating them.

## Please look at

1. **A fixture edit:** `tests/fixtures/loro-1.21.1/versioned.txt` lost its line `schema 2 writable from 1`.
   - The `.loro` file is unchanged.
   - Only an unreleased build ever wrote the integer versions, so no released data is affected.
   - Still, it is an edit to an encoding fixture.
2. **The version id is FNV-1a, not a cryptographic hash** (two 64-bit hashes, 32 hex digits). It needs no new
   dependency.
   - It names a version against mistakes, not against a forger.
   - Anyone who can push can add a version anyway.
   - §5 says so.
3. **Two bugs found and fixed while testing, both in this round's own code:**
   - an orphan head made an `expect` panic at open;
   - a head with a lens that didn't apply failed every `Schema::stored()` open, a denial of service any pusher could
     cause.
   - Both are now unreadable versions: the store opens, reads, and refuses to write.
   - The new `schema_record` fuzz target covers this.
4. **The design is not followed in three places** (ADR-004, *As built*):
   - Lineage instead of Lamport-latest: Loro doesn't expose a key's write time.
   - A reader reads at its own version, not through a common ancestor.
   - The versions are in the record, not in a separate document.

## Test report

| Check | Result |
|---|---|
| `cargo make dev` | green: fmt, ast-grep, clippy, unit 361 + 15 + 13 + 9, integration 4.5 s, coverage 99.02% lines, `cargo deny` |
| Unit time | 1.65 to 1.94 s against the 1.5 s budget. You accepted ~1.55 s before; this run includes 23 new schema tests |
| `cargo make proptest` (4,096 cases) | 4 pass, including `replicas_at_two_versions_converge_and_lose_no_edit` (rename and List conversion) |
| `cargo make compose-test` | 7 pass, including `replicas_at_three_versions_converge_and_each_reads_and_writes_at_its_own` (v1 owner, v2 rename to assignee, v3 a list) |
| `cargo make fuzz` (5 min a target) | clean: `import_document` 13,803 runs, `pull` 16,182, `schema_record` (new, now in `cargo make fuzz`) 10,853, its memory levelling off at 440 MB |
| `cargo make deny-fuzz` | ok |
| Integration | `tests/schema_versions.rs`: a file version 1 wrote (100 items) is read at version 2 and not rewritten; two processes at two versions share a file. `sidedb setschema` end to end on real git |

**Unit cases (new):**
- each lens operation, and each refusal at the last operation;
- conversion fits, and mappings;
- reading a converted field's lineage, and `older_values`;
- translation with defaults and unknown keys;
- version ids, and parsing entries and their size cap;
- chain states: unreadable, forged, several heads, orphan, a bad-lens cascade, a loop;
- publishing at the first write;
- `set_schema`: by name, and each refusal;
- a record that doesn't read;
- a new version reaching a store that is already open.

## Next (step 4)

`sidedb sync [name]`, and a sync-if-due before each command, with the defaults you confirmed.
