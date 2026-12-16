#!/usr/bin/env bash
# Runs the compose tests: builds the replica program, starts the containers, runs tests/compose.rs one case at a time,
# and removes the containers, their network and images' state whatever happened. `cargo make compose-test` runs it.
set -euo pipefail

root="$(cd "$(dirname "$0")/../.." && pwd)"
file="$root/tests/compose/compose.yml"

# The machine is shared: only one of sidedb's VMs or test setups runs at a time
busy="$(docker ps --format '{{.Names}}' | grep -E '^sidedb-' | grep -v '^sidedb-compose-' || true)"
if [ -n "$busy" ]; then
    echo "not starting: sidedb's $busy is running, and only one runs at a time" >&2
    exit 1
fi

cargo build --release --manifest-path "$root/tests/compose/replica/Cargo.toml"
trap 'docker compose -f "$file" down --volumes --remove-orphans --timeout 5' EXIT
docker compose -f "$file" up -d --build --wait
cargo test --manifest-path "$root/Cargo.toml" --test compose -- --ignored --test-threads=1
