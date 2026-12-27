# Rust guide

sidedb's Rust rules. General Rust idioms apply on top of these; [AGENTS.md](../../AGENTS.md) has the development notes
for the whole repository. Adapted from [atm's guide](https://github.com/solo-swe/agentic-task-manager/blob/main/docs/guides/rust.md).

Written in American English, names, errors and comments alike: `labeled`, `canceled`, `license`.

## Toolchain and lints

- **Pinned toolchain** in `rust-toolchain.toml`. Upgrades happen in their own commit. `rust-version` in `Cargo.toml`
  is the oldest Rust the crate supports, for its users.
- **Edition 2024.**
- **Lints** are set in `Cargo.toml` (`[lints]`, or `[workspace.lints]` once there is a workspace):
  - `unsafe_code` is forbidden;
  - `clippy::all` and `clippy::pedantic` are on, with the few noisy pedantic lints allowed there, never in code;
  - warnings fail CI.
- `#[allow(...)]` in code needs a short reason next to it.

## Crates and modules

- **One crate** until a second earns its place (a CLI, a separate transport with heavy dependencies), then a workspace
  under `crates/`.
- **CLIs use `clap`** with its derive API, in their own crate (`crates/sidedb-cli`), so the library's users never
  build it. Arguments are a `Parser` struct with a doc comment per argument (clap's `--help` shows them); clap's usage
  errors exit with code 2, the command's own failures with 1 (an `anyhow` error returned from `main`: see Errors).
- **Module files:** `foo.rs` next to a `foo/` directory, never `foo/mod.rs`.
- **Visibility:** `pub` only for the crate's API (the design's §6); `pub(crate)` for the rest. The public API is kept
  small: what isn't public can change in any release.
- **IDs are newtypes** (`ItemId`, `PeerId`, `Kind`, …), never bare `String` or `u64` in APIs.

## Naming and types

The rules in [AGENTS.md](../../AGENTS.md) (Naming and types), as they apply in Rust:

- **Structs, enums, associated types and type aliases are concrete nouns:** what the data is, never what happened to
  it. `MergeReport`, not `Merged`; `SearchMatch`, not `Found`; `VerifiedBlob`, not `Validated`.
- **A newtype wraps a domain value** (an ID, a path, a version), never a `bool` or a status flag: a function that "did
  or didn't" returns a `Result`, an `Option`, or an enum that names the outcomes.
- **Typestate is the one place for a past participle:** a zero-sized marker used only as a generic parameter.
- **Doc comments don't restate the name:** see Documentation.

## Dependencies

- **Ask first.** A new dependency is proposed with the reason and the alternatives before it is added. A library's
  dependencies are its users' too: prefer few, well-maintained ones, with features trimmed to what is used.
- `loro` is pinned at an exact version (`=1.x.y`), upgraded in its own commit with the encoding fixtures read (§4.3).
- cargo-deny must pass: licenses, advisories, bans, sources.

## Errors

- **Libraries use `thiserror`:** typed error enums, one per area, with variants callers can act on (a refused blob, a
  replica too far behind, a conflict on push). No `anyhow` in a library.
- **Applications use `anyhow`** (the CLI): `anyhow::Result`, with `.context(…)` saying what was being done (the file,
  the step), and `main` returning it. Never a raw error printed by hand, and never a library error type extended for
  an application's needs.
- **No `unwrap`** outside tests. **`expect`** only for a proven invariant, with a message saying why it can't fail.
- Errors are safe to print and log: no item text, no file contents.

## Async

- The library is synchronous and does no hidden I/O beyond its interfaces (the store's file, a transport). An
  application that is async calls it from a blocking task.

## Logging

- Structured events and spans with `tracing`. The library never installs a subscriber.
- Never log item text; log IDs, counts, sizes and timings.

## Documentation

- Every public item gets a `///` doc comment: what it does, and its arguments where not obvious. It never restates the
  item's name as a sentence: it says the invariant, the lifecycle constraint or the non-obvious behavior.
- Public functions that can fail have an `# Errors` section; key APIs have a runnable `# Examples` doctest.
- `lib.rs` starts with a `//!` summary pointing to the design.
- No other comments unless the code can't say it: a non-obvious reason, an invariant or a link to a decision.

## Tests

- **Every case, not a coverage number** (AGENTS.md, Testing conventions). Coverage is a guardrail, not the goal: the unit
  tests alone reach 99% of the lines outside the SQLite adapter, and the database tests 99% of the adapter's.
- **Unit tests stay with the code they test,** in a `#[cfg(test)] mod tests` at the bottom of its file, while the file
  reads well as a whole; when they hurt its readability, they move to `foo/tests.rs`, declared with
  `#[cfg(test)] mod tests;`.
- **Integration tests** are in `tests/`, one file per area (`tests/sync.rs`, `tests/git_transport.rs`). One that
  opens a database and uses what isn't public stays next to the code, in `foo/database_tests.rs`, declared as
  `mod database_tests`: `cargo make` runs those with the integration suite.
- **Unit tests mock what their unit works with** (`mockall`, or a hand-written fake when simpler), and AGENTS.md
  says what counts for coverage. All of them run in about 1 s; the integration tests in 10 s at most (AGENTS.md, Testing
  conventions, has the budgets and the tasks that time them).
- **About 400 lines is a guideline for when a file reads badly, not a threshold.**
- **Property tests** with `proptest` for the merge and anything algebraic.
- **No test asserts on time,** and none waits on a timer: a test checks what code does (the query plan, the objects
  written, the commands run) or controls the clock it reads. Elapsed time depends on the machine, so such a test
  flakes.
- **Benchmarks** use `criterion`, in `benches/`, run by hand (`cargo bench`) for the design's numbers; targets are
  percentiles, computed from `iter_custom`'s samples. No test reads them.
- Test names say the behavior: `pull_refuses_a_corrupt_blob`, not `test_pull`.
