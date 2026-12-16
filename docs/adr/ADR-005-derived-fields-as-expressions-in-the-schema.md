# ADR-005: Derived fields and events are expressions in the schema

- **Status:** accepted, 2026-12-16 (Hakan, in SDB-38: "let's pick the dependency and do a quick check, if it works
  let's do it now"); built in SDB-38. Narrows [ADR-001](ADR-001-the-model-sync-and-storage.md)'s "kinds, rules and
  hooks are the application's" for derived data, as [ADR-004](ADR-004-the-schema-lives-in-the-database.md) did for
  the schema
- **Design:** §2.3, §2.5, §5, §6, §8 decision 8

## Context

A derived field (a task's open subtasks) and an event (a task completed, at its time) come from the application's
`Hook::derive`: Rust compiled into the application. So only a process running that application derives them. Since
ADR-004 the schema lives in the database, and the `sidedb` command opens any database at its own schema, with no
application: it can sync, list, export and set the schema, but it derives nothing, and neither does any other program
that opens the database. The same rule written twice, in every application, may also derive differently.

A sync must not need the application either: "app shouldn't do anything related with sync, this should be all
internal to sidedb". Whatever a sync brings has to be indexed, derived data included, by sidedb alone.

What derived data needs from a language, from the hooks written so far (the tasks example, atm's plans):
- read the item (its ID, kind, tombstone, fields) and its neighbors one link away with their links;
- field access, presence (`has`), comparison and logic, a conditional, arithmetic, `size`;
- filter, count, any and all over a list; string concatenation and `contains`/`startsWith`;
- results: an integer, a double, a string, a boolean, or none.

What it must not have: a clock, randomness, reads beyond one link, or unbounded cost. Every replica, and every rebuild
of the index, must derive the same, and an expression comes from whoever can push.

## Decision

1. **The schema holds derived fields and events as [CEL](https://cel.dev) expressions.** A kind's `derive` maps a
   field to its expression; its `events` map an event's kind to `when`, `time`, and optionally `what` and `actor`. A
   lens adds them (`derive` with an `expression`, `add_event`) and removes them (`underive`, `drop_event`); changing
   one is removing it and adding it again in the same lens. sidedb evaluates them itself, in the write's or merge's
   transaction, wherever the database is opened.
2. **The language is CEL, through the `cel` crate** (cel-rust, 0.16.1, MIT), pinned at an exact version, with its
   optional features off: no `chrono` (no timestamps or durations), no `regex`, no encoders. Its parser,
   `antlr4rust`, is BSD-3-Clause, allowed for it alone in `deny.toml`. The engine's name is in the index's signature:
   a new cel rebuilds the index.
   - **Why CEL:** it is made for this: small, side-effect free, with no loops but bounded macros, deterministic, and
     standard (Kubernetes, Envoy, Firebase rules), so the expressions are portable and documented elsewhere.
   - **Alternatives:** `cel-core-nodeve` (a fork of an older cel-rust, less maintained); `cel-interpreter` (cel-rust's
     former name, superseded); Rhai or Lua (general languages with loops, state and I/O to take away, and no standard
     to point people to); JSONLogic (JSON trees, hard to write and read); a language of sidedb's own (everything to
     build, document and fuzz).
3. **An expression is checked where it's set:** `sidedb setschema`, `Store::set_schema`, and an application's own
   schema when its store opens. A version with an expression that doesn't compile, is past a limit, or reads a name
   that is neither `item`, `neighbors` nor CEL's is refused, with which expression and why. Versions read from a
   database are not checked again (the user's decision: "we should only do this at setschema, or else user wouldn't be
   able to catch and fix it"; "if someone plays with encapsulated/private internals they are ready to take the impact
   by definition").
4. **Limits, measured in a debug build on a 2 MiB stack, the worst case sidedb runs in:** an expression is at most
   4,096 bytes; its brackets nest at most 8 deep (cel's parser overflowed such a stack at 12, before its own depth
   check); its parser goes at most 32 deep (chains of operators and members); an evaluation takes at most 100,000
   steps of the list macros. A value given to an expression nests at most 16 deep.
5. **Results:** a derived field holds a boolean, a number or a string; null, a list, a map or an error is no value. An
   event is derived when `when` is `true` and `time` an integer.
6. **`Hook` stays,** for what CEL can't say: `Hook::derive` for its own fields, and `Hook::resolve` for concurrent
   writes, which writes changes and is the application's. A field with an expression is sidedb's: the hook's value for
   it is ignored.

## Consequences

- The `sidedb` command, and any program, derives what the database's schema says: open subtasks, completions, at the
  database's version. The tasks example's version 2 moves its hook's rules into the schema, and drops the hook.
- Expressions name fields as their version has them. A rename doesn't rewrite an expression: the lens that renames a
  field an expression reads changes the expression too (`underive`, then `derive`).
- cel keeps a map as a `HashMap`: a list made from a map's keys has them in no fixed order. An expression whose result
  depends on that order derives differently on different machines; the schema guide says so.
- The same compile, with the limits of (4), runs wherever an expression is read, since it has to compile to be
  evaluated: an expression written past `setschema` that doesn't compile derives nothing, and the rest of the kind's
  derive as usual. That isn't a second check; it's the one compile there is.
- A store's derived data now changes with the schema's version as well as its documents: a version with other
  expressions rebuilds the index, as any version does.
- Two dependencies' worth of code to keep current: `cel` and `antlr4rust`, and `nom`, `typed-arena`, `murmur3` and a
  few more through them. `cargo deny` checks them; an upgrade of `cel` is a deliberate change, which rebuilds every
  index once.
