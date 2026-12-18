# The compose tests

Git push, pull and merge between replicas on separate machines, through a git server, as sidedb is used:
`cargo make compose-test` (it needs Docker).

- `compose.yml`: a git server (`git.Dockerfile`, git daemon serving one bare repository) and three replicas, `a`, `b`
  and `c` (`replica.Dockerfile`), on their own network. 1 CPU each, 4 in all.
- `replica/`: the program each replica runs, one command at a time (`create`, `set`, `push`, `get`, `sync`, `dump`),
  through sidedb's API: each case is a database named after it, in a clone of the replica's own whose `origin` is the
  server. Built on the host and mounted into the containers.
- `../compose.rs`: the cases, which drive the replicas with `docker compose exec`. `cargo test` only builds them.
- `pre-receive`: the server's hook. While the file `/srv/refuse` exists, it refuses every push. `/srv/die` stops the
  server once, during a push, after its objects arrived and before its ref moved.
- `run.sh`: builds, starts, runs the cases one at a time, and removes the containers whatever happened. It refuses to
  start while another `sidedb-*` container runs (the Windows VM): the machine is shared.

The cases: simultaneous pushes from all three replicas; offline edits merged when a replica comes back; the remote
ref deleted or rewound; a push the server refuses; the server going down during a push; replicas at three schema
versions (`--schema-version`: one staying at 1, two moving to 2, which renames a field, and then to 3, which makes it a
list), each reading and writing at its own. Each case has its own database and clones, so none depends on another.

A trim past a replica that stayed away needs a replica TTL shorter than the default's days, which sidedb's API doesn't
offer: its unit tests cover it (`src/store/sync/tests.rs`).
