# The compose tests

Git push, pull and merge between replicas on separate machines, through a git server, as sidedb is used:
`cargo make compose-test` (it needs Docker).

- `compose.yml`: a git server (`git.Dockerfile`, git daemon serving one bare repository) and three replicas, `a`, `b`
  and `c` (`replica.Dockerfile`), on their own network. 1 CPU each, 4 in all.
- `replica/`: the program each replica runs, one command at a time (`create`, `set`, `edits`, `get`, `sync`, `dump`;
  `sync --trim <id>` asks for a trim, which lives in the store's memory until that sync). Built on the host and mounted into the containers.
- `../compose.rs`: the cases, which drive the replicas with `docker compose exec`. `cargo test` only builds them.
- `pre-receive`: the server's hook. While the file `/srv/refuse` exists, it refuses every push. `/srv/die` stops the
  server once, during a push, after its objects arrived and before its ref moved.
- `run.sh`: builds, starts, runs the cases one at a time, and removes the containers whatever happened. It refuses to
  start while another `sidedb-*` container runs (the Windows VM): the machine is shared.

The cases: simultaneous pushes from all three replicas; offline edits merged when a replica comes back; the remote
ref deleted or rewound; a trim past a replica that stayed away, refusing its old edit; a push the server refuses; the
server going down during a push; replicas at three schema versions (`--schema-version`: one staying at 1, two
expanding to 2 and contracting to 3), the old one's edits surviving the expand and refused after the contract. Each case has its own data ref and stores, so none depends on another.
