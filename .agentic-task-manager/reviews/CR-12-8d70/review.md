+++
id = "01a27d57-0142-74ea-8091-e943d4278d70"
number = 12
title = "Design: schema versions and migrations"
status = "approved"
tasks = ["SDB-27"]
author = "claude:dfa9ff76"
reviewers = []
created = 2026-12-16T05:33:03Z
updated = 2026-12-16T07:30:48Z
+++

## What this is
The design for schema versions and migrations, asked for in CR-11 c5. It's a new [§2.6](docs/design.md#26-schema-versions-and-migrations), with short pointers added in §2.3, §3.3, §4.3, §5 and §6. No code yet: SDB-28 to SDB-31 build it as written once you approve this.

## The decisions, in short
1. **One version per kind**, `KindSchema::version(n)`. A bump migrates only that kind's items.
2. **An item's version is a root map `schema` of keys `"1"`, `"2"`, …**, and the item's version is the highest key. Not one number: concurrent migrations to 2 and to 3 could leave a last-writer-wins number at 2. Keys only accumulate, so the merge keeps the highest. A root map, because two peers creating the same nested map each make their own.
3. **Each commit records its writer's version** on a first line, `sidedb:v<n>`, of the commit message. History and the export split it from the application's message. Not a key in the document: I checked the pinned Loro (`skip_if_same` in its map insert), and setting a key to the value it already holds records nothing.
4. **`Hook::migrate(item, to) -> Option<Change>`**, called one step at a time from the item's version to the kind's. A step must be **idempotent on a mix of shapes**: after a merge, an item can be in the new shape and also hold an older replica's concurrent write to a retired field.
5. **A step may write scalars, links and the tombstone only, never text, list or counter changes.** Two replicas may migrate the same item before they sync. Equal scalar writes merge into one value; equal text insertions merge into the text twice. Links a step adds get a deterministic ID, so the same link added on two replicas is one link.
6. **Migrations run on open and in a merge.**
   - On open: the index keeps each item's version, so finding what to migrate is one query, done in batches of 256 items per transaction.
   - In a merge, an item is migrated in two cases:
     - it is below its kind's version;
     - it is at its kind's version, but the import brought a commit stamped lower. That is how an older replica's concurrent edit is found and moved into the new shape (the sequence diagram in §2.6).
7. **An item newer than the application** still reads, merges and syncs. `put` refuses to change it (`Error::NewerItem`).
8. **The concurrent-write report drops a field both sides set to the same value**, so two replicas' identical migrations aren't reported as conflicts.

## Worth your attention
- **The restriction in 5 is the real limit.** A migration can't turn a scalar into text. The alternative I considered, a deterministic peer ID per migration so identical migrations become the same ops, corrupts a document when two replicas migrate the same item from different states. The design explains this and says what an application does instead.
- **3 puts a line in the commit message.** `Commit::message` stays the application's own text; the line is sidedb's.
- **Steps run on data from the remote.** §5 says what is checked: malformed `schema` keys make the item malformed and it is refused; a forged stamp at most skips migrating the forger's own edits.

## Test report
- Docs only. `cargo make dev` passes: unit tests 953 ms, integration 2327 ms, coverage 99.25%, deny ok.
- §2.6 ends with the test plan for SDB-28 to SDB-30: unit, property, integration, compose over git, and fuzzing.
