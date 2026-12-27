# ADR-013: The store's rules reach SQLite through a storage trait

- **Status:** accepted, 2026-12-25 (Hakan, in the plan of SDB-87 to SDB-91)
- **Design:** §2.4, §4.1

## Context

- **The rules and the SQL were in the same functions.** What a write, a merge, a revert or a deletion does was written
  against `rusqlite`'s transaction, so no test of a rule ran without a database.
- **A unit test opens no database** (SDB-87): SQLite is something a unit integrates with, like git. Once the tests that
  open one had moved to the integration suite, the unit tests alone reached about 68% of the lines. What was missing was
  the store's rules, the part that most needs them.
- The transport to a remote and the clock are traits already, with a fake each.

## Decision

1. **Three traits name what the store asks of its storage** (`src/store/storage.rs`). `StorageView` reads: a document, a
   list, the change log. `StorageTransaction` is a view that also writes, all or nothing. `Storage` gives both, and tells
   when another process has written. Their methods speak of items, documents and queries, never of SQL.
2. **`SqliteStorage` is the one the crate uses** (`src/store/sqlite.rs`, and the index in `src/store/sqlite/`). All SQL
   is there. The rules are in the modules beside it and take a view or a transaction.
3. **A storage stores and answers; it decides nothing.** When to fold updates into a snapshot, what a change logs, which
   totals to compute again: these are rules. What stays in the adapter is how SQLite keeps and finds things. What the
   index holds of an item, which index a query reads and in which steps are functions on values
   (`src/store/index_plan/`, SDB-90): the adapter tells them what the index has, and writes what they answer as SQL.
4. **`FakeStorage` keeps the same in memory**, for unit tests only. It answers a plain list of items and of events. For
   anything that is SQLite's to work out (an order, a filter, a search, a count) a test scripts the answer, and the fake
   fails a test that scripted none. It is not a second query engine.
5. **One contract, checked on both** (`src/store/storage/contract.rs`): a unit test runs it on the fake, a database test
   on SQLite, with two stores open on the same file. A behavior a rule relies on is added there first.
6. **A `StorageDriver` opens a storage at a location** (SDB-91), and each repository has one: `SqliteDriver`, or a test's
   `FakeDriver`, so the repositories, `Database` and the changes feed are unit tested without a database too.
7. **The traits are the crate's own.** An application can't bring a storage, and nothing public changes.

## Alternatives

- **Count both suites for coverage:** no work, but a rule's test then always pays for a database, and the unit suite says
  little about the store.
- **A fake below the SQL,** at `rusqlite`'s level: it would have to understand SQL.
- **Only pull the pure functions out of the store:** done where it fits (SDB-90, for the query plans), but most rules read,
  decide and write in turns, so what is left would still need a database.
- **SQLite in memory as the fake:** what the tests did before. It is the real thing, with its cost and its process-wide
  state.

## Consequences

- A call to the storage goes through a table of methods. On the benchmarks this can't be measured: a read of one item
  takes 13.5 µs, before and after, and a write 49 µs.
- A new thing to store is a method on a trait, written twice, with its check in the contract.
- The fake can be wrong where the contract doesn't look. The database tests of the rules stay, so each rule also runs on
  SQLite.
- SDB-89 to SDB-91 use it: unit tests of the store's rules, then coverage counted from unit tests alone, with the SQLite
  adapter measured by its database tests.
