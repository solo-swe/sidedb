+++
id = "01a27c97-dc03-723e-a10f-6e0e9c81709c"
number = 5
title = "SDB-17: git sync tests over Docker Compose, and a push race fix"
status = "approved"
tasks = ["SDB-17"]
author = "claude:dfa9ff76"
reviewers = []
created = 2026-12-16T02:04:16Z
updated = 2026-12-16T04:05:44Z
+++

Git push, pull and merge between replicas on separate machines, through a git server, over Docker Compose. It found a real bug in the git transport, fixed here.

## The bug it found
When two replicas push at the same moment, the server takes one, and the other's push fails at the server with `[remote rejected] (incorrect old value provided)` and `cannot lock ref … is at X but expected Y`. The transport recognized only git's client-side rejections (`[rejected]`, `fetch first`, `non-fast-forward`) as losing a race. So this one failed the sync with an error, instead of pulling and pushing again as design §4.2 says. Pushes to a local bare repository never race like that, which is why the integration tests missed it.
- **Fix:** `push_lost_a_race` in `src/sync/git.rs` adds the two server-side messages. Any other refusal still fails the sync: a hook's, a connection lost, the server hanging up.
- **Tests:** a table test of the messages, from what git 2.53 printed in these tests, plus the compose case that found it.
- **Docs:** design §4.2 says so.

## What changed
- **`tests/compose/`**: a git server (Alpine, git daemon serving one bare repository) and three Ubuntu replicas, `a`, `b` and `c`, on their own network, 1 CPU each, 4 in all.
  - The server's `pre-receive` hook takes two switches, files the driver creates: `/srv/refuse` refuses every push, and `/srv/die` stops the server during a push, after its objects arrived and before its ref moved.
  - Waits use the server's healthcheck (`up --wait`) and `docker wait`, never a sleep.
- **`tests/compose/replica/`**: the program each replica runs, one command at a time. Its own workspace, like `fuzz/`, never published. Built on the host (the image is the host's Ubuntu, so it runs as built) and mounted into the containers. It uses clap and anyhow, per the guide.
- **`tests/compose.rs`**: the six cases, which drive the replicas with `docker compose exec`. All `#[ignore]`d, so `cargo test` only builds them. Each case has its own data ref and stores, so none depends on another.
- **`cargo make compose-test`** (`tests/compose/run.sh`): builds, starts, runs the cases one at a time, and removes the containers and their network whatever happened. It refuses to start while another `sidedb-*` container runs.

## The cases
1. **Simultaneous pushes** from all three replicas, each creating an item and setting the same field: every sync succeeds, then the replicas settle and all three dumps are equal (4 items).
2. **Offline edits:** c is disconnected from the network, edits, and its sync fails. a edits and pushes. c reconnects and pulls 1 and pushes 1, and all converge with both edits.
3. **Ref deleted or rewound:** the server deletes the data ref, and the next sync pushes it back. Then the server rewinds the ref to an older commit, losing b's edit, and b pushes it again. All converge.
4. **Trim past a replica that stayed away:** a trims with `--no-ttl` (trimmed 1, dropped 1). c, away and edited, syncs and gets `TooFarBehind`, pushes nothing, keeps its edit, and the remote ref doesn't move.
5. **A push the server refuses:** the sync fails with the hook's message and nothing reaches the remote. After the switch is removed, the next sync pushes.
6. **Server down during a push:** the sync fails and the ref doesn't move. The server is started again, and the next sync pushes and all converge.

## Test report
- **First run:** 4 of 6 passed.
  - Simultaneous pushes failed with the transport bug above.
  - The trim case failed because of a bug in my replica program: it asked for the trim and synced in two processes, and `Store::trim` is a request held in memory until the next sync. Now `sync --trim <id>` does both in one process. The library was right.
- **After the fixes:** three runs in a row, 6 of 6 each (21.8 s, 19.1 s, 19.2 s). No `sidedb-*` container left after.
- **`cargo make dev`:** passes. 140 unit tests in 0.78 s (1 new: the race table). The compose tests are built and ignored.
- **Replica crate:** clippy (pedantic) and fmt pass.

## Risks and limits
- **Whether a race happens at all** depends on how the three pushes interleave. The first run caught it, but a passing run doesn't prove a race occurred. The table test covers the messages either way.
- **Only git daemon is tested**, without authentication. Servers over SSH or HTTPS (GitHub, Gitea) word refusals their own way. `cannot lock ref` comes from git itself, but a hosted server's wording should be checked when SDB-19 pushes to a real remote.
- **Run time:** about 20 s, kept out of `cargo make check`. It's for runs by hand, or a separate CI job if you want one.
