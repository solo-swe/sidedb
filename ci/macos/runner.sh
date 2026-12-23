#!/usr/bin/env bash
# Cargo's runner for the tests run.sh built: `runner.sh <host> <folder> <program> [argument…]` copies the program to the
# same path on the Mac, and runs it there in the same working folder. The program is in <folder>, the only place it
# writes to on the Mac
set -euo pipefail

host="$1"
folder="$2"
program="$(realpath -s "$3")"
shift 3
if [[ "$program" != "$folder"/* ]]; then
    echo "$program isn't in $folder" >&2
    exit 1
fi

# Paths from the folder down: /var is a link on macOS, which a path from the root would have rsync replace
rsync -a --relative "$folder/./${program#"$folder"/}" "$host:$folder/"

# The variables the tests and rustdoc's doctests read
variables=()
while IFS= read -r name; do
    variables+=("$name=${!name}")
done < <(compgen -e | grep -E '^(CARGO_MANIFEST_DIR$|GIT_CONFIG_|PROPTEST_|RUSTDOC_|RUST_BACKTRACE$|SIDEDB_)')

# caffeinate keeps the Mac awake while the program runs
exec ssh -n -o BatchMode=yes "$host" \
    "cd $(printf %q "$PWD") && caffeinate -i env $(printf '%q ' "${variables[@]}" "$program" "$@")"
