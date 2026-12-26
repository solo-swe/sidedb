# ADR-014: The storage engine is private

- **Status:** accepted, 2026-12-26 (Hakan, in the plan of SDB-92). Replaces the traits `Database`, `Items`, `Clashes`,
  `Schema` and `Events`, and the public `LoroSqliteDatabase`, of
  [ADR-006](ADR-006-one-shape-for-the-api-and-the-command.md)'s §2
- **Design:** §6

## Context

- **Applications named our implementation.** `Database` was a trait, so an application that keeps a database in a struct
  or passes it to a function had to name the type behind it, `LoroSqliteDatabase`. That it is made of Loro and SQLite is
  no business of an application's.
- **The trait had one implementation,** and ADR-006 rules out a second: both repositories hand out the same database. The
  same goes for its handles, `Items`, `Clashes`, `Schema` and `Events`.
- **The errors carried the libraries' types.** `Error::Sqlite`, `Error::Loro` and `Error::LoroExport` held a `rusqlite` or
  `loro` error, so upgrading either library could break an application.

## Decision

1. **`Database` is a type,** and so are its handles, with the methods the traits had:

   ```rust
   struct App {
       db: Database,
   }

   let db: Database = repo.database("tasks")?;
   db.items().create(&Kind::new("task"), &Change::new().set("title", "Ship it"))?;
   ```

2. **What it runs on is `StorageEngine`,** private to the crate, in a private field. No public signature names it.
3. **`Repository` stays a trait:** `GitRepository` and `InMemoryRepository` are two real ones. It has no associated type:
   each hands out a `Database`.
4. **A failure of the storage is `Error::Storage`,** holding a `StorageError` that gives its message and nothing else.
   `NewerLoro` is `NewerDocumentFormat`, in `Error` and in `TransportError`.
5. **A search text that can't be parsed is `Error::InvalidArgument`:** it's the caller's to correct, and no failure of the
   storage.

## Consequences

- One breaking release. An application replaces `LoroSqliteDatabase` with `Database`, and drops the imports of the traits.
- An application can't bring its own `Database`: its tests open one in an `InMemoryRepository`, which runs the real merge
  and index.
- An application can't tell one storage failure from another but by its message. One it has to act on gets an error of
  its own.
- The conversions from the libraries' errors are still implemented on `Error`, for sidedb's own `?`, and left out of the
  docs: Rust has no private implementation of a public trait.
- Messages still say what failed in the library's words, which may name Loro or SQLite.
