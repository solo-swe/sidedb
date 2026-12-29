# sidedb — development

sidedb is a Rust library: a local-first item store, each item a Loro document, indexed in SQLite with FTS5, synced over
git refs ([docs/design.md](docs/design.md)). It is published on crates.io as `sidedb`, Apache-2.0. Its first user is
[atm](https://github.com/solo-swe/agentic-task-manager); nothing in sidedb knows about atm, and nothing atm-specific is
added here: an application brings its kinds, rules and hooks.

sidedb is written in American English: its API, errors, docs, code and tests (color, behavior, license, canceled).

## Layout
- `src/` — the crate (one crate for now; the design's §6 says what is public)
- `docs/design.md` — the design: the data model, sync, storage, security, and the plan (§7: tasks S1 to S11)
- `docs/adr/` — architecture decisions, one per file (`ADR-NNN-<title>.md`: status, context, decision, consequences);
  a decision that changes one is a new ADR that replaces it. The first records what the design's §8 lists
- `docs/guides/rust.md` — the coding guide: follow it in new code
- `.agentic-task-manager/` — this repository's task list, managed with [atm](https://github.com/solo-swe/agentic-task-manager)
  (`atm project status`); never read or edit its files directly
- `.githooks/` — the commit-message hook (below)

## Naming and types
- **Types are concrete nouns.** Name a struct, enum, trait's associated type or type alias after **what the data is**,
  never after **what happened to it**: `VisitedSet`, not `Seen`; `MergeReport`, not `Merged`; `VerifiedBlob`, not
  `Validated`.
- **No state-wrapper newtypes.** Never wrap a boolean or a status flag in a type named after an adjective
  (`struct Synced(bool)`). Use `Result`, `Option`, or an enum that names the outcomes.
- **Past participles only for typestate markers:** zero-sized types used only as generic parameters.
- No comments other than public APIs, code explains itself: Ideally code will not have any comments, code should explain itself with good structure and names.

## Security
- **No AI attribution in a commit message:** no `Co-Authored-By` naming an assistant, no session trailer or link.
  `.githooks/commit-msg` refuses one; a clone turns it on with `git config core.hooksPath .githooks`.
- **Everything sidedb reads from a remote is untrusted** (the design's §5): a blob is checked before it is imported,
  sizes are capped, and item text is data, never commands. A change that adds a place data comes from, or loosens a
  check, updates §5 in the same change.
- **Dependencies:** a new one is proposed first, with the reason and the alternatives. `loro` is pinned at an exact
  version (§4.3); `cargo deny check` passes (licenses, advisories, bans, sources).

## Commands
From the repository root:
- `cargo make check` runs every check CI runs: fmt, the type-name rules (`ast-grep scan`, `sgconfig.yml` and `rules/`,
  from [hstack](https://github.com/hakanserce/hstack/tree/main/ast-grep)), no `mod.rs` (`module-files`), clippy, the tests and `cargo deny check`;
  `cargo make dev` formats first. Its tasks are in `Makefile.toml`
- `cargo build`, `cargo test`, `cargo clippy --all-targets -- -D warnings`, `cargo fmt --all`, `cargo deny check`
- `cargo make fuzz` fuzzes the import, 5 minutes a target (`FUZZ_SECONDS` sets it; by hand, never over 15 minutes);
  it needs a nightly toolchain and cargo-fuzz. `cargo make deny-fuzz` checks the fuzz crate's dependencies
- `cargo make compose-test`: git push, pull and merge between three replica containers through a git server
  (`tests/compose/README.md`), about 20 s. It needs Docker, uses 4 CPUs, refuses to start while another `sidedb-*`
  container runs, and removes its containers after
- `cargo bench --bench index` and `--bench sync`: criterion benchmarks for the design's numbers (§3.2), by hand; no
  test asserts on time
- `cargo make proptest` runs the merge's property tests with 4,096 cases each (the integration suite runs 16;
  `PROPTEST_CASES` sets it). A regression file proptest writes, in `proptest-regressions/`, is committed
- `cargo publish --workspace --dry-run` before a release; publishing is the maintainer's to approve, from CI only
  ([RELEASING.md](RELEASING.md))
- `cargo make macos-test <host> [--record]`: builds the last commit's tests on Linux and runs them on a Mac by SSH, for a
  release GitHub has no macOS runner for ([RELEASING.md](RELEASING.md)). By hand; `--record` only for a release
- `ci/windows/vm.sh up`, `wait`, `check`, `down`: `cargo make check` on Windows, in this project's own
  [dockur/windows](https://github.com/dockur/windows) VM (Windows 11 LTSC). It needs KVM and access to Docker, and
  about 40 GB of disk, kept in `~/.local/share/sidedb-windows`. The first `up` downloads and installs Windows and the
  build tools, an hour or more (watch it at http://127.0.0.1:18006); later starts take a minute. The machine is
  shared: the VM gets 4 CPUs, `up` refuses while another `sidedb-*` container runs, and `down` stops it when the
  checks end. A shell started before its user joined the `docker` group lacks it: `sg docker -c 'ci/windows/vm.sh up'`
- Tests that delete a file close what holds it open first: Windows doesn't delete an open file

## Testing conventions
- **Unit or integration.** A unit test tests its unit alone: what it integrates with (SQLite, git, the clock, the file
  system beyond a folder of its own, a process, the network) is replaced by a fake behind a trait that names something
  real. A test through real git or timing is an integration test, in `tests/`. So is one that opens a database, also in
  memory: it is in `tests/`, or, when it uses what isn't public, next to the code in a module named `database_tests`.
  A unit test that opens a store fails.
- **The store's rules are tested on `FakeStorage`** (ADR-013), a `Storage` in memory. All SQL is in
  `src/store/sqlite.rs` and `src/store/sqlite/`; a rule takes a `StorageView` or a `StorageTransaction`. What a rule
  relies on of the storage is checked in `src/store/storage/contract.rs`, which runs on the fake and on SQLite: a new
  storage method gets its check there. A query's answer is scripted, never worked out by the fake. A repository opens
  its storages through a `StorageDriver`: a unit test gives it `FakeDriver`
  (`InMemoryRepository::on`, `GitRepository::with_git`).
- **A clean machine, wherever the tests run:** `cargo make` runs every test with no system or global git config
  (`GIT_CONFIG_NOSYSTEM`, and `GIT_CONFIG_GLOBAL` set to `tests/global.gitconfig`): no git user, no
  credential helper, no line-ending conversion. What a test needs (a git user for its own commit, a hostile setting)
  it sets in its own repository, so a test never passes only on the developer's machine. The suites run with
  `--no-fail-fast`, so one failure doesn't hide another.
- **No flaky test.** A test passes or fails by the code alone, never by the machine's speed, the time of day or luck. One
  that failed at random is fixed at its cause and at every test with that cause, never run again until it passes.
  - In the crate's own tests a store reads the test's own clock (`default_clock`), never the machine's.
  - In `tests/`, nothing assumes how much time passes between two steps: a schedule that must not come due is set to days,
    and a time limit only keeps a broken build from hanging.
  - A program a test runs is written by `common::write_program`, and a folder is a `Scratch`.
- **Coverage is two checks,** each at least `COVERAGE_MIN_LINES` (99) percent of lines, and each listing the lines it
  finds uncovered. `cargo make coverage` runs both (cargo-llvm-cov, and the toolchain's `llvm-tools`), and `check` does
  on Linux.
  - `coverage-unit`: the unit tests alone, over everything but the SQLite adapter. A line only a database test, a test
    in `tests/`, a doctest, a property test or the fuzzer runs is uncovered.
  - `coverage-sqlite`: the adapter (`src/store/sqlite.rs` and `src/store/sqlite/`), by the `database_tests`. How it fails
    is tested on a damaged store (`src/store/sqlite/database_tests.rs`): a new statement is an operation in its table.
  - Left out of both: the tests, and `src/sync/git/command_line.rs`, the one place the git transport starts a process. A
    line left uncovered is one no test can reach without breaking an invariant sidedb keeps; anything else gets a test.
- **Time budgets:** all unit tests together run in about 1 s, and all integration tests and doctests together in
  10 s at most, 5 s as the aim. `cargo make unit` and `cargo make integration` time each suite, leaving the build out,
  and warn past `UNIT_BUDGET_MS` (1,500: cargo's own start counts) or `INTEGRATION_BUDGET_MS` (10,000); `cargo make
  test` and `check` run both. A time depends on the machine, so it never fails a check: a check passes or fails by what
  the tests assert. `BUDGET_STRICT=1` makes a warning a failure, by hand on a known machine. A warning is acted on: a
  slow case gets smaller data or a mock, never a longer budget. `.cargo/config.toml` builds this repository's SQLite
  without memory statistics, whose one lock tests running side by side would wait for.
- **Every case, not a coverage number:** happy paths, each failure and refusal, each class of input (empty, one, many;
  missing, malformed, too large; at and past each limit), each state, and where two meet. Tables of cases for one rule
  over many inputs.
- **No abstraction only for a test.** A trait earns its place when it names something real the code works with (a
  transport, a clock). `InMemoryRepository` is a repository applications test against, not a fake of sidedb's
  (ADR-006).
- **Property tests** (`proptest`) for the merge: any order of the same changes converges.
- **Fuzzing** (`cargo fuzz`) for everything that imports bytes from a remote (S9).
- CI runs on Linux, macOS and Windows (S1).

## Commits and releases
- Small commits, each green. No `/` needed in messages; a message says what changed and why.
- The crate's version follows semver; until 1.0, a minor release may break the API. The encoding policy (§4.3): data
  written before 1.0 may not be readable by a later release (a wrong name is fixed in place, with no alias and no
  lens; the release notes name the break); from 1.0 on, data written by a release stays readable by every later one.
