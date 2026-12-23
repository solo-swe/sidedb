#!/usr/bin/env bash
# Cargo's runner for the tests run.sh built: `runner.sh <host> <program> [argument…]` copies the program to the same
# path on the Mac, and runs it there in the same folder
set -euo pipefail

host="$1"
program="$(realpath -s "$2")"
shift 2

rsync -a --relative "$program" "$host:/"

# The variables the tests and rustdoc's doctests read
variables=()
while IFS= read -r name; do
    variables+=("$name=${!name}")
done < <(compgen -e | grep -E '^(CARGO_MANIFEST_DIR$|GIT_CONFIG_|PROPTEST_|RUSTDOC_|RUST_BACKTRACE$|SIDEDB_)')

# caffeinate keeps the Mac awake while the program runs
exec ssh -n -o BatchMode=yes "$host" \
    "cd $(printf %q "$PWD") && caffeinate -i env $(printf '%q ' "${variables[@]}" "$program" "$@")"
