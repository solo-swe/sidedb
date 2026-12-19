#!/bin/sh
# Runs cargo in the spike's folder, so its .cargo/config.toml (`--cfg fuzzing`) applies wherever it's started from.
set -eu
cd "$(dirname "$0")"
exec cargo "$@"
