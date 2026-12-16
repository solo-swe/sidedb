## examples/tasks/README.md:24 · round 1 · t1
> examples/tasks/seed.sh                 # tasks.sqlite: 3 projects and 25 tasks, due dates relative to today

- [ ] **Hakan Serce** · 2026-12-16T19:15:47Z · c1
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
