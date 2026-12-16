## (the review) · round 1 · t1
- [x] **claude:dfa9ff76** · 2026-12-16T00:04:11Z · c1
  # Test report: sprint 0.1 (SDB-1 to SDB-11)

  Run on 2026-12-16 at `3f3031a`, on Linux only (x86_64, Rust 1.99.0), with `cargo make check`: fmt, ast-grep naming rules, clippy pedantic as errors, every test, cargo deny.

  ## Result

  | Suite | Passed | Failed | Ignored | Time |
  |---|---|---|---|---|
  | Unit tests (`src/`) | 131 | 0 | 0 | 0.3 s |
  | `tests/crash.rs`: a write killed midway | 1 | 0 | 1 (its helper process) | 30 s |
  | `tests/encoding_fixtures.rs`: Loro 1.21.1 fixtures read back | 1 | 0 | 1 (the fixture writer, run by hand) | 0.05 s |
  | `tests/export_cli.rs`: the `sidedb` binary | 3 | 0 | 0 | 0.01 s |
  | `tests/git_transport.rs`: real git, a bare remote, two clones | 9 | 0 | 0 | 0.2 s |
  | `tests/git_trim.rs`: trimming through git | 5 | 0 | 0 | 0.7 s |
  | `tests/git_costs.rs`: the cost of a sync | 1 | 0 | 0 | 4 s |
  | `tests/index_speed.rs`: 10,000 items | 1 | 0 | 0 | 6 s |
  | `tests/sync_folder.rs`: two stores sharing a folder | 3 | 0 | 0 | 0.1 s |
  | Doc tests | 3 | 0 | 0 | 0 s |
  | **Total** | **158** | **0** | **2, by design** | 46 s with the build |

  fmt, ast-grep, clippy and `cargo deny check` (advisories, bans, licenses, sources) pass. `cargo publish --dry-run` packages and builds 0.1.0.

  ## What is tested, by area

  - **Items and values** (SDB-2, 8 unit tests): ID ordering and parsing, malformed and wrong-item documents, every scalar type round-tripped through Loro.
  - **The store** (SDB-3, 45 unit tests and `crash.rs`):
    - every field type written and read;
    - each refusal (unknown kind, field or relation, wrong type, link target kind, text out of range, missing link);
    - a refused change writes nothing;
    - deletion and restore;
    - text positions by character, not byte;
    - folding of pending updates;
    - format migration from 1 to 2, a later format refused;
    - the replica ID stable across opens;
    - the merges of the spike: text, deletion, appends and increments, links;
    - a process killed in the middle of a write leaves both the document and its index, or neither.
  - **The index** (SDB-4, 19 unit tests and `index_speed.rs`):
    - queries by kind, field and condition, null and numeric comparison, limits;
    - links from both ends;
    - FTS5 search, with a bad query being an error;
    - the tombstone;
    - rebuilt when missing or when the schema's indexed fields change;
    - a query over 10,000 items under 1 ms (median of 51).
  - **Sync** (SDB-5, 19 unit tests and `sync_folder.rs`):
    - push and pull, a sync with nothing new storing nothing;
    - the pull limit and the size limit, at and past them;
    - corrupt and wrong-item blobs refused while the others merge;
    - a transport that fails;
    - concurrent writes found (and a same-value write, which isn't one);
    - delete against edit;
    - trimmed documents merged, adopted or refused as `TooFarBehind`.
  - **The folder transport** (7 unit tests): compare-and-set, a stale lock taken, malformed version files, files not named after an item left alone.
  - **The git transport** (SDB-10, 6 unit tests and `git_transport.rs`):
    - two clones converge, offline edits included;
    - a conflict, and the sync pushing again;
    - a remote ref rewritten or deleted;
    - stray files left alone;
    - a later `store.json` format, and a data ref among branches or tags, refused;
    - a later Loro: pulled from, never pushed to;
    - a sync with nothing new writes nothing.
  - **Derived data** (SDB-6, 16 unit tests): derivation on write and merge, neighbors and former link targets, events and their buckets, the hook resolving concurrent writes, two replicas and an index rebuild deriving the same.
  - **Trimming** (SDB-7, `git_trim.rs` plus the merge tests above):
    - the spike's *shallow snapshot, then sync*;
    - a trim waiting for a replica that hasn't pushed;
    - an old edit refused as too far behind;
    - the 1 MiB size limit;
    - the folder transport never trimming.
  - **Encoding** (SDB-8):
    - fixtures of every field type, a deletion, a concurrent merge, a shallow snapshot and a whole store file, read back as written;
    - a store or ref written by a later Loro is read and never written.
  - **Export and history** (SDB-11, 6 store tests, 4 history tests, 2 JSON tests, `export_cli.rs`):
    - exact JSON for every field type, a link and a deleted item;
    - string escaping;
    - floats that aren't finite;
    - commit messages, times, peers, merged and trimmed histories;
    - the read-only open changing nothing in the file;
    - the binary's usage errors and a missing file.

  ## Fuzzing (SDB-9)

  `cargo make fuzz`: 5 minutes a target, on a store already holding the fixtures. The memory limit is libFuzzer's 2 GiB.

  | Target | Runs | Speed | Coverage | Findings |
  |---|---|---|---|---|
  | `import_document`: one document of any bytes, seeded with the fixtures | 21,603 | 71/s | 11,182 | none |
  | `pull`: up to 16 documents under any ID and version, from fixtures with bytes changed | 32,616 | 108/s | 11,821 | none |

  ## Measured costs (design §3.2, `git_costs.rs`)

  - A push: 22 ms for 1 item, 27 ms for 20, 169 ms for 1,000.
  - The tree diff: 12, 15 and 33 ms.
  - A sync with nothing new: 5 to 7 ms.
  - A pull of 1,000 items: 73 ms.

  ## Problems found and fixed during the sprint

  1. **A pull of 1,000 items took 845 ms**: the git transport read each blob's version with its own `git cat-file`. It now caches versions by blob ID and reads in batches: 73 ms.
  2. **Temporary file names could collide** between two syncs in one process. A per-process counter was added.
  3. **A sync with nothing new made a commit** the first time a replica recorded itself. It now records the remote's commit, or none on an empty remote, without an extra commit.
  4. **The stray-files test planted nothing**, so it passed without testing. It now plants files with git plumbing commits.
  5. **The fuzz target `pull` reached only 48-byte inputs**, so it barely built real documents. It now mutates fixtures, and its coverage rose.
  6. **A test bug in export**: the expected JSON had the separating comma at the wrong end of the line; the export was right.
  7. **A test bound on commit times** was tighter than Loro's one-second precision. It now allows two seconds either way.

  ## Not tested, and risks

  1. **macOS and Windows have never run.** Nothing is pushed, so CI has never run. The git transport's paths, file locking in the folder transport, and the crash test's process kill are the likeliest to differ on Windows.
  2. **No property tests.** AGENTS.md asks for `proptest` on the merge (any order of the same changes converges). There are none; the merge is covered only by example tests. This needs `proptest` as a new dev-dependency, which you'd approve first. I recommend it before 1.0, and could do it before 0.1.
  3. **The timing tests may flake on CI.** `index_speed` asserts a median query under 1 ms in a debug build, and `git_costs` asserts a quiet sync under 2 s. Both hold here; shared CI machines are slower and noisier.
  4. **Fuzzing is short and slow.** About 54,000 runs in total, at 70 to 110 a second, because each input builds a store. It finds shallow crashes, not deep ones; longer runs by hand (up to 15 minutes) would help.
  5. **The fixtures cover one Loro version (1.21.1).** The upgrade check only bites when loro is next upgraded.
  6. **Real remotes aren't tested.** The git tests use local bare repositories: no network, no credentials, no hosting service rejecting a push.
  7. **Concurrency between processes** is tested only by the crash test. Two processes writing one store file at once isn't.
  - **Hakan Serce** · 2026-12-16T00:43:06Z · c7
    Separate unit and integ tests. Unit tests only test a module mocking (can use mockall) all dependencies as appropriate. Unit tests are the only tests used for coverage tracking. So, covering a piece of code with integ test doesn't count against the coverage metric and threshold.

    Also, the whole unit test with 100% (maybe slightly below, but much higher than 99%) should take about 1s or less.

    integ tests cover more and they are run during CI: these shouldn't take more than 5-10 seconds.

    Work on this and create a task to fix.
    - **claude:dfa9ff76** · 2026-12-16T00:43:52Z · c8
      Created SDB-20 (P0): unit and integration tests separated, unit tests mocking every dependency (mockall approved), coverage counted on unit tests only and enforced well above 99%, unit tests in about 1 s, integration tests at most 10 s (5 s the aim), each rule written into AGENTS.md and the Rust guide, cargo make running and timing them separately. Today: unit 0.3 s, integration about 37 s (crash 25 to 30 s, index_speed 6 s, git_costs 4 s), so the integration suite is the work. SDB-15 (mocks) and SDB-16 (unit-only coverage, enforced) are updated to match, and the release (SDB-19) waits on SDB-20.

## src/main.rs:9 · round 1 · t2
> fn main() -> ExitCode {

- [x] **Hakan Serce** · 2026-12-16T00:35:36Z · c2
  Use clap for CLIs, doesn't the rust guide tell you this? If not add this to Rust guide.
  - **claude:dfa9ff76** · 2026-12-16T00:36:05Z · c3
    It does not: the guide only says a CLI earns its own crate. Adding the rule (CLIs use clap with derive, in their own crate under crates/, so the library never carries clap), moving the binary to crates/sidedb-cli and parsing with clap. Will post the round here.
  - **claude:dfa9ff76** · 2026-12-16T00:38:57Z · c5
    Done in c5f8acf. The binary moved to its own crate, crates/sidedb-cli (the root is now a workspace), so the library never builds clap. Arguments are a clap derive Parser, with --help, --version, and usage errors exiting 2. The guide (Crates and modules) now says CLIs use clap, derive API, in their own crate. SDB-19 publishes both crates, sidedb first.

## src/main.rs:9 · round 1 · t3
> fn main() -> ExitCode {

- [x] **Hakan Serce** · 2026-12-16T00:37:16Z · c4
  also for libs use thiserror and for apps use anyhow for exceptions, do not use raw exceptions. Update the guide as such if not already there.
  - **claude:dfa9ff76** · 2026-12-16T00:39:04Z · c6
    Done in c5f8acf. The guide (Errors) said thiserror for the library and no anyhow in it, but nothing for applications. It now says applications use anyhow, with .context() naming what was being done, main returning anyhow::Result, never errors printed by hand. The CLI does so (Error: opening <file>, exit 1), and the library keeps its thiserror enums.

## crates/sidedb-cli/src/main.rs:28-29 · round 2 · t4
>         /// The store's SQLite file; opened read-only, never changed
>         store: PathBuf,

- [x] **Hakan Serce** · 2026-12-16T00:45:40Z · c9
  why do we have this? it should run in a working folder and use the refs and what not to find what is needed.
  - **claude:dfa9ff76** · 2026-12-16T00:52:34Z · c11
    Agreed: the store file path is a leftover from reading the local SQLite file. SDB-21 changes it as you answered: the command runs in a git working folder, sidedb listdbs finds and prints every database among the refs (a ref whose tree holds store.json), and commands take --db <ref>. Without --db: none found is reported, one is used, several fail listing them. Reads go through the sync checks and never write.

## crates/sidedb-cli/src/main.rs:24 · round 2 · t5
>     Export {

- [x] **Hakan Serce** · 2026-12-16T00:46:25Z · c10
  we should be able to export all data, a single item with id, or a list of ids
  - **claude:dfa9ff76** · 2026-12-16T00:52:34Z · c12
    In SDB-21 too: sidedb export --json [--db <ref>] [ID ...] exports every item without IDs, or the items named, one or several. An ID the database lacks fails, naming it.

## crates/sidedb-cli/src/main.rs:29 · round 2 · t6
>         store: PathBuf,

- [x] **Hakan Serce** · 2026-12-16T04:15:54Z · c13
  why is this still here?
  - **claude:dfa9ff76** · 2026-12-16T04:16:08Z · c14
    It is still here because SDB-21, which replaces it, started only now: c9 and c10 became that task, and it was waiting on SDB-15 (the mocked git runner). I am on it. The store-file argument goes: the command finds its databases among the clone's git refs (listdbs, --db, export of all, one or several IDs). It will be in SDB-21's review.
