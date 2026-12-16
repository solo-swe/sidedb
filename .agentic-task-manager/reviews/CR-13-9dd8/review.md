+++
id = "01a27dc9-78c8-70d1-b1ec-449f41d99dd8"
number = 13
title = "Schema versions: the version in each item, and refusing writes to newer items"
status = "approved"
tasks = ["SDB-28"]
author = "claude:dfa9ff76"
reviewers = []
created = 2026-12-16T07:38:05Z
updated = 2026-12-16T07:39:04Z
+++

## What changed
The first half of §2.6 (approved in CR-12): the version itself. Migration (`Hook::migrate`) is SDB-29.

- **`KindSchema::version(n)` and `writable_from(m)`**, with `schema_version()` and `floor()`. A floor above the version counts as the version.
- **The item's root map `schema`:** key is the version, value is its floor. A create writes it. A kind at version 0 writes no map, so its documents are exactly as before.
  - `Item::schema_version()` and `Item::writable_from()` read it.
  - The highest key wins, compared as numbers: `"10"` beats `"9"`.
- **Every commit's message starts with `sidedb:v<n>`**, `v0` included.
  - `Commit::schema_version` holds the version, and `Commit::message` stays the application's own text.
  - A line sidedb didn't write (leading zero, sign, past `u32`) reads as the application's message at version 0.
- **`Error::NewerItem`:** `put` refuses an item whose floor is above the application's version. The whole batch is refused. The message names both versions and says to upgrade.
- **An update doesn't change the item's version.** Moving it up is the migration's job (SDB-29). The commit is still stamped with the writer's version.
- **Untrusted input:** a malformed `schema` map makes `Item::read` fail. A sync refuses the document as `Refusal::WrongItem`, as it does for a missing ID or kind.
- **Index:** a new `item_index.version` column, with an index on (kind, version), for SDB-29's "items below the version" query. `INDEX_FORMAT` goes from 2 to 3, so every index is rebuilt once.
- **Export:** each item gets `"schema_version"`. The format stays `sidedb_export: 1` because the field is added, not changed; the crate docs say so.
- **Fixture:** `tests/fixtures/loro-1.21.1/versioned.loro`, an item at version 2 writable from 1, written once by a new ignored writer that refuses to overwrite it. The existing fixtures still read: the dump prints a version only above 0, and the old `store.sqlite` rebuilds its index.
- **Fuzz:** the versioned fixture seeds both targets, whose schema is now at version 1, so the fuzzer starts from an item newer than its schema.
- **§2.6 "As built"** records all of the above.

## Test report
- **Unit tests:** 230 in the library, 12 of them new.
  - `item.rs`:
    - versions read from the map: no map, `"0"`, one key, a floor below its key, several keys (numeric order), `u32::MAX`;
    - 12 malformed maps (non-number, empty, negative, signed, leading zero, past `u32`, bool/text/float value, negative value, value above its key, one bad key among good ones), plus a root list named `schema`;
    - `version_entry` round trip.
  - `history.rs`:
    - 12 message cases (none, plain, empty, `v0`, `v3`, with message, empty message, multi-line, `u32::MAX`, leading zero, negative, overflow) and round trips;
    - a document's commits read stamped and unstamped.
  - `schema.rs`: the floor for 6 combinations of version and `writable_from`.
  - `store/tests.rs`:
    - a create records version and floor (5 cases, plus no map at version 0, plus the index column);
    - every commit is stamped;
    - an update keeps the item's version;
    - writes for 7 combinations of item version, floor and writer version (refused below the floor, with every field of the error checked, and nothing written; allowed at and above it);
    - the refusal's exact message;
    - the whole batch refused;
    - a newer item read, queried, searched and merged by an older replica;
    - a malformed `schema` map refused on merge as `WrongItem`.
  - The two existing tests that read the raw message and the export JSON were updated for the stamp and the new field.
- **Integration:** the encoding fixtures (old and new) read, and every other integration test passes: 2244 ms.
- **`cargo make dev`:** fmt, ast-grep, clippy, unit tests 932 ms, coverage 99.30% (no new uncovered lines), deny ok. The fuzz crate builds.
- **Not run here:** the 5-minute fuzz runs with the new seeds, and the property tests. Both are SDB-30.
