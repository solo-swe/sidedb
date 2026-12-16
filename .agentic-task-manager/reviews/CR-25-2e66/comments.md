## examples/tasks/README.md:24 · round 1 · t1
> examples/tasks/seed.sh                 # tasks.sqlite: 3 projects and 25 tasks, due dates relative to today

- [x] **Hakan Serce** · 2026-12-16T19:15:47Z · c1
  if it is already there, how do I delete it? Or should I?
  - **claude:dfa9ff76** · 2026-12-16T19:16:13Z · c2
    You can, any time: the database is only for trying the examples. Stop the web app if it runs, then run: rm -f tasks.sqlite tasks.sqlite-wal tasks.sqlite-shm (SQLite keeps the two others beside the file while it is open, and leftovers would confuse the next database of that name). Fixed in 3 places in ba6a4b2: the README now says so under seed.sh, seed.sh prints that exact command when it refuses, and .gitignore ignores the three files in the root, so they no longer show in git status. The tasks.sqlite in your root is yours: I left it.
    - **Hakan Serce** · 2026-12-16T19:18:05Z · c3
      So, the sqlite db is directly on the working folder? How does that work? is it automatically gitignored somehow? why don't we keep it hidden from working folder?
      - **Hakan Serce** · 2026-12-16T19:20:53Z · c4
        I am not asking just for the example. I am asking from
          sidedb users perspective, they don't care if there is a
          x.sqlite or whatever, they don't interact with it. From
          their perspective sidedb is a cli and data synced via
          git that is all, anything else is internals details of
          sidedb and exposing those to users is against basic
          encapsulation principles and makes it impossible to
          change internal representation after users start
          exploiting it.
        - **claude:dfa9ff76** · 2026-12-16T19:34:39Z · c5
          Agreed. Done in d571549, on sidedb itself, not only the example. Round 3 has it.

          **What changed**
          - **sidedb keeps the store.** An application names a repository and itself: `Store::open_in_repository(repo, "tasks", schema)`. sidedb keeps the store in the clone's common git folder, so the clone's worktrees share it. It is never in the working tree and never committed, and no `.gitignore` entry is needed.
          - **No readable names.** Per your second note, the path is `.git/sidedb/<16 hex digits>/0`. The digits are a hash of the application's name. Nothing in the path says "tasks", "sqlite" or anything else about what it holds.
          - **The contents are no API.** `Store::open` and `open_read_only` now take a folder, never a file. They remain for the folder transport and tests, and the docs say the folder's contents are sidedb's own and change between releases. The design's §4.1 says the same.
          - **The examples.** `tasks` and `tasks_web` take `-C <repo>` (the current folder by default). `--db` is gone. `sync` goes through that repository's `origin`, and `--sync` replaces `--sync-git <clone>`. `seed.sh` seeds a repository and refuses one that already has tasks.
          - **Starting again** is now "remove the repository and seed a new one". I took back round 2's `rm -f` instructions and `.gitignore` lines.
          - **Design and ADRs.** `docs/adr/` didn't exist yet. ADR-001 records the founding decisions the design's §8 listed. ADR-002 records this one: context, decision, and consequences, including the API break before 0.1. The design's §4.1, §5, §6 and §8 (decision 5) follow it.

          **Tested**
          - `cargo make dev` is green:
            - 340 unit tests in 1,447 ms of 1,500;
            - integration 4,130 ms;
            - coverage 99.05%;
            - deny ok.
          - The compose test (7 cases, three replica containers) passes. Each replica now opens its store from its own clone.
          - Against real git (`tests/git_transport.rs`), a new test checks:
            - `git status --porcelain --ignored` is empty after a write;
            - no path under `.git/sidedb` contains the application's name or "sqlite";
            - the store is found again from a subfolder and from a worktree;
            - another name gets another store;
            - outside a clone, git's own error comes back.
          - A unit test checks that the hash differs for "tasks", "Tasks", "tasks " and "", and that the name never shows in the path.
          - `tests/example_tasks.rs` now runs the CLI in a clone. It checks a clean working tree, the same tasks from a subfolder, and two clones syncing through a bare remote with `sync` and `--sync`.
          - By hand, I ran the README's alice and bob walkthrough. Its outputs in the README are from that run.

## examples/tasks/README.md:26 · round 3 · t2
> git init ../try-tasks

- [x] **Hakan Serce** · 2026-12-16T19:46:02Z · c6
  we shouldn't need to create a new repo for this. But to make this usable, we need to add two more commands to sidedb cli: 1- deletedb, 2- restoredb. add an adr, update design, and READMEs.
  - **claude:dfa9ff76** · 2026-12-16T19:51:12Z · c7
    Agreed in chat, and building it as part of CR-25:

    - **Delete and restore are commits on the database's ref.** The ref is never removed or rewound, because sync already pushes back a ref that went missing or moved backwards.
    - **`deletedb <ref>`** adds a deletion commit. At its next sync, each clone first commits its unsynced edits into the history, then empties its store.
    - **`restoredb <ref>`** finds the latest deletion and adds a commit with the data from just before it. Every clone gets the data back at its next sync, so nothing is lost.
    - **The database is named by its ref**, as `listdbs` prints it, and `listdbs` marks deleted databases.
    - **Docs:** ADR-003, the design and the READMEs follow. The tasks README's Try it runs in this clone, with no new repository.
  - **claude:dfa9ff76** · 2026-12-16T20:21:17Z · c8
    Done in 6165e8e. This replaces what c7 described: no remote and no ref, in the commands or in the design.

    ## What it does
    - `sidedb listdbs` lists the clone's databases by the name their application opens them with (`tasks	28 items`); `--include-deleted` adds deleted ones (`tasks	deleted	28 items to restore`).
    - `sidedb deletedb tasks` deletes it: a write to the database, which the application's next sync carries to every replica. Items are **set aside, never removed**: each replica first adds what it hadn't pushed, so nothing is lost. A database written to after its deletion keeps the new items.
    - `sidedb restoredb tasks` undoes the latest deletion: every item comes back in every replica, with every change made to it.
    - **No purge**: data that went into sidedb stays in the replicas, the remote and the git history; erasing it means rewriting that history everywhere, beyond sidedb. ADR-003, design §3.6, both READMEs and the crate docs say so.
    - `export` and `log` keep `--remote` and `--offline`, now theirs alone.

    ## How
    The database keeps a record of itself: a document under the nil item ID, synced like an item, never shown to applications. Set-aside documents live in a table of their own (store format 5; earlier ones migrate), out of the index, synced and never trimmed.

    ## The example
    `examples/tasks/README.md` "Try it" now runs in sidedb's own clone: `seed.sh`, play, `sidedb deletedb tasks`, `sidedb restoredb tasks`. I ran it end to end in a scratch repo: 28 items (25 tasks and 3 projects) deleted, `list` empty, restored, the working tree clean.

    ## Test report
    - `cargo make dev`: fmt, ast-grep, clippy, deny pass. 357 unit tests pass; coverage 99.00% (5,929 lines, 59 missed: `?` error branches and kept invariants).
    - **Unit timing: 1,538 ms, past the 1,500 ms budget** (a warning, not a failure; the last run before this change was 1,447 to 1,496). The merge proptests are most of it. Lowering their unit case count, or raising the budget, is your call.
    - New unit tests:
      - delete and restore round trip with the change log and search;
      - an empty database, and items written after a deletion;
      - restore undoing only the latest deletion;
      - two replicas syncing, unpushed edits kept;
      - a replica that never synced;
      - a set-aside document refused as corrupt, or too far behind a trim;
      - a set-aside item that turns up among the items, set aside again;
      - revert leaving set-aside items alone;
      - malformed record fields;
      - listing, deleting and restoring by name, with the application's store open;
      - the record left out of `GitRepository` listings, exports, `database_at` and `log`.
    - Integration (real git): `listdbs`, `deletedb` and `restoredb` across two clones and a bare remote. Deleted in one clone, gone in the other after its sync, restored from the second, back in both. Error messages for unknown, already-deleted and not-deleted databases; the working tree stays clean.
    - `cargo make compose-test`: 7 of 7 pass.
  - **claude:dfa9ff76** · 2026-12-16T21:04:00Z · c9
    ADR-004 is in c1b5a1d: [the schema lives in the database, and sidedb migrates by lenses](docs/adr/ADR-004-the-schema-lives-in-the-database.md). It follows from the chat on this thread: sidedb has to work without an application, sync included.

    - **Schema as data:** a chain of versions in a document of its own, synced with the items (in the database ref's tree, so one push carries data and schema). Set with `sidedb setschema <name> <file>` or `Store::set_schema`.
    - **Migration by lenses (Jazz v2, Cambria), not additive-only:** add, drop, rename and convert fields and kinds. A lens runs both ways, and items are translated when read, never rewritten, so replicas on any two published versions read each other and a dropped field loses nothing.
    - **Stable keys:** a field keeps the key it was created with, so a rename touches only the schema (as Iceberg's field IDs do).
    - **Refused:** converting text or counters, a `convert` without both mappings, optional to required without a default.
    - `derive` and `resolve` stay application hooks; `Hook::migrate`, the kind versions and `remigrate` go.

    Design: a note at the top of §2.6, the schema from a remote in §5, decision 7 in §8. The README now opens with "sidedb is a local-first database that lives inside a git repository and stays out of your working folders."

    Not built yet. Still open: where the `sidedb` command syncs to (a ref named from the database?) and when (sync before each command when due, configurable?).

    Docs only, so no tests ran for this round.
    - **claude:dfa9ff76** · 2026-12-16T21:04:47Z · c10
      Correction: the README line is now your wording, "lives inside a git repository and stays outside of your working folders" (47538e0). I had changed "outside of" to "out of", which lost the repeated "side". It will be in the next round.
  - **claude:dfa9ff76** · 2026-12-16T21:13:15Z · c11
    Steps 1 and 2 of the plan for "the CLI must sync on its own" are in. Every `sidedb` command now names a database by its name and works on the clone, without the network. Users never see remotes or refs.

    ## What changed

    - **37d41cb: a database syncs by its name.**
      - sidedb names the ref `refs/sidedb/db/<name>`, on `origin`. `git config sidedb.<name>.remote` names another remote.
      - Library additions: `GitTransport::for_database(repo, name)`, `GitRepository::last_sync_of(repo, name)` and `GitRepository::database(name)`. `GitTransport::new` stays for an application that picks its own ref.
      - The examples (`tasks`, `tasks_web`) sync by name. Their `--remote`/`--ref` flags are gone.
    - **7f13462: `export` and `log` read the clone.**
      - `export` reads the clone's own store, through the new `Store::open_read_only_in_repository` and `Store::export_items`, so writes not yet synced are included. This fixes the case you hit: `t list` showed tasks while `sidedb export --json` said "no database among the refs of origin".
      - `export --at` and `log` read the database's shared history as the clone's last sync left it. A database that never synced says so.
      - `--db` takes a name. `--remote` and `--offline` are gone from the command.
      - Updated: the CLI README, design §4.4 and §4.5, ADR-003's consequence line, and the crate docs.
    - **47538e0:** the README's first line, in your words.

    ## Test report

    | Check | Result |
    |---|---|
    | `cargo make dev` (fmt, ast-grep, module-files, clippy, tests, coverage, deny) | pass |
    | Unit tests | 360 pass; coverage 99.01% (5,985 lines, 59 missed: the same invariant-only lines as before) |
    | Integration tests and doctests | pass, 4.27 s |
    | `cargo deny check` | advisories, bans, licenses, sources ok |
    | Unit-test time | 1,555 ms against a 1,500 ms budget: a warning, as before; the proptests take most of it (open question below) |

    **New tests**
    - **Library, sync by name:**
      - Unit test against a scripted git: the ref is named after the database, through origin or the remote set in `git config`.
      - Real git, two bare remotes: `sidedb.tasks.remote=elsewhere` sends the sync to the second one.
    - **Library, reading:**
      - `export_items`: every item, or the chosen ones once each in creation order whatever order they're named in.
      - An unknown ID fails before anything is written.
      - A name no application opened is refused.
    - **The binary on real git** (`tests/command.rs`, rewritten, 10 tests):
      - `export` reads unsynced writes, writes no ref, pushes nothing and leaves the working tree clean.
      - Several databases need `--db`; an unknown name is refused; an empty clone says so.
      - `log` lists each sync newest first, from a clone that synced once.
      - A database that never synced has no history yet, for `log` and `--at`.
      - `--at` a commit (full and abbreviated) and tags (lightweight and annotated).
      - `--at` refusals: unknown, outside the history, a tree with no store, malformed, and a name that looks like an option.
      - A folder that isn't a clone gets git's message for every command.
      - Delete and restore across two clones.
      - The removed flags are refused; help and version.
    - **By hand:** in a scratch clone seeded with `examples/tasks/seed.sh` and never synced:
      - `listdbs` prints `tasks	28 items`.
      - `export --json` prints all 28 items.
      - `log` says `tasks hasn't synced yet: there is no shared history to read`.
      - The working tree stays clean.

    ## Next
    - Step 3: build ADR-004 (the schema in the database, `setschema`).
    - Step 4: the CLI's own `sidedb sync`, and sync-if-due before each command (`git config sidedb.<name>.sync manual` turns it off).

    ## Open questions for you
    1. **Defaults.** The defaults above (the ref on `origin`, the `git config` overrides, sync before each command when due) are mine. Say if you want any of them different.
    2. **Unit-test time.** Should the proptests' unit cases go from 64 to 32 to get back under 1.5 s? `cargo make proptest` still runs 4,096 each.

## examples/tasks/README.md:219 · round 7 · t3
> model::schema().lens(Lens::new().rename_field("task", "due", "deadline"))

- [ ] **Hakan Serce** · 2026-12-16T22:37:08Z · c12
  how do I do the same with cli?
  - **claude:dfa9ff76** · 2026-12-16T22:38:12Z · c13
    With `sidedb setschema`. Put the lens in a JSON file and give it the database's name (`tasks`, the example's):

    ```sh
    echo '{"lens": [{"op": "rename_field", "kind": "task", "from": "due", "to": "deadline"}]}' > deadline.json
    sidedb setschema tasks deadline.json  # set the schema of tasks: version 15cc4074…, shared by its next sync
    ```

    I tried it on a fresh clone:
    - `sidedb export --json` shows the task with `deadline`;
    - `t list` still lists it, and `t` still writes it.

    That build of `t` keeps reading and writing `due`: an application's version is in its code. A build with the same
    `.lens(...)` gets exactly the version `setschema` added, so the two agree. A new unit test checks that.

    The README now has this under the Rust snippet, with the real output (e029530, round 8).

## (the review) · round 8 · t4
- [ ] **Hakan Serce** · 2026-12-16T22:47:49Z · c14
  Design cannot be user facing documentation. Write a SideDBSchemaGuide document describing how to define one, how to change with all possible options, recommendations and examples, and then refer to that instead of the design doc.
  - **claude:dfa9ff76** · 2026-12-16T22:51:27Z · c15
    Done in c04d5de: [`docs/SideDBSchemaGuide.md`](docs/SideDBSchemaGuide.md). It covers:
    - the model in one page, and how to choose a field's type;
    - defining the first version, in Rust and as a `setschema` file;
    - changing the schema, in code or with `setschema` (the same lens gives the same version);
    - every operation: a table with the Rust and the JSON form, then what each one does and when it is refused;
    - converting a field (wrap/head, tables, why text and counters can't be converted);
    - the schema file's forms (`kinds`, `lens`, `parent`, a `kinds` check);
    - what each reader sees;
    - the errors, with what to do about each;
    - recommendations;
    - four worked examples.

    **Kept honest by tests:** three unit tests read the guide itself.
    - Every JSON block must parse, and every lens in it must apply.
    - Each row of the operations table must read as its Rust column builds it.
    - The first version's JSON must equal the Rust example's.

    **Now pointing at the guide instead of the design or ADR-004:**
    - the README's schema section and *Read more*;
    - the CLI README;
    - the tasks README;
    - the crate docs for `Schema`, `Lens`, `SchemaChange`, and the crate overview.

    **Also dropped from the README:** the advice to `git tag … refs/sidedb/db/tasks` before a change, which put a ref in front of users. The guide suggests `sidedb export --json > before.json` instead.

    **Not changed:** one more user-facing link to the design remains, in the README's sync section (`docs/design.md#35-…`, the cursor and the change log). Say if you want a sync guide too.
