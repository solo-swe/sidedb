#!/usr/bin/env bash
# Tests this repository's last commit on a Mac with Apple silicon, for a release GitHub has no macOS runner for
# (RELEASING.md): builds everything here, and only runs it there. `cargo make macos-test <host> [--record]` runs it.
#
# Here: zig, cargo-zigbuild, the Rust target aarch64-apple-darwin, rsync. On the Mac: a login by SSH without a
# password, and git.
#
# --record writes the result on the commit in GitHub, as the commit status release.yml reads.
set -euo pipefail

usage="usage: cargo make macos-test <host> [--record]"
host="${1:?$usage}"
record="${2:-}"
if [[ "$host" == -* || ! "$record" =~ ^(--record)?$ ]]; then
    echo "$usage" >&2
    exit 2
fi

root="$(cd "$(dirname "$0")/../.." && pwd)"
# The tests hold paths of where they were built, so the folder has one path on both machines. It keeps the build here,
# and is deleted on the Mac
folder=/var/tmp/sidedb-macos
target=aarch64-apple-darwin
commit="$(git -C "$root" rev-parse HEAD)"

on_mac() {
    ssh -n -o BatchMode=yes -o ConnectTimeout=10 "$host" "$@"
}

mac="macOS $(on_mac sw_vers -productVersion), $(on_mac uname -m)"
if [[ "$mac" != *arm64 ]]; then
    echo "$host is $mac, and the tests are built for Apple silicon" >&2
    exit 1
fi
if [ -n "$record" ]; then
    repository="$(cd "$root" && gh repo view --json nameWithOwner --jq .nameWithOwner)"
    if ! gh api --silent "repos/$repository/commits/$commit"; then
        echo "$commit isn't on GitHub, so nothing can be recorded on it: push it first" >&2
        exit 1
    fi
fi

mkdir -p -m 700 "$folder"
if [ ! -O "$folder" ] || [ -L "$folder" ]; then
    echo "$folder is another user's" >&2
    exit 1
fi

# The commit alone: what isn't committed is not tested
if [ ! -d "$folder/source" ]; then
    git clone --quiet --no-checkout "$root" "$folder/source"
fi
git -C "$folder/source" fetch --quiet "$root" HEAD
git -C "$folder/source" checkout --quiet --force --detach "$commit"
git -C "$folder/source" clean --quiet -ffdx
cd "$folder/source"

mkdir -p "$folder/tmp"
export CARGO_TARGET_DIR="$folder/target"
export TMPDIR="$folder/tmp" # where rustdoc puts the doctests it built, for the runner to copy
export CARGO_PROFILE_DEV_DEBUG=0
export CARGO_TARGET_AARCH64_APPLE_DARWIN_RUNNER="$root/ci/macos/runner.sh $host $folder"
export SIDEDB_PREBUILT_EXAMPLES=1
export GIT_CONFIG_NOSYSTEM=1
export GIT_CONFIG_GLOBAL="$folder/source/tests/global.gitconfig"

echo "building $commit for $target"
suites=(test --workspace --target "$target" --lib --bins --tests --examples)
cargo-zigbuild "${suites[@]}" --no-run
cargo-zigbuild zigbuild --workspace --target "$target" --bins --examples

echo "running on $host ($mac)"
trap 'on_mac rm -rf "$folder"' EXIT
on_mac "rm -rf $folder && mkdir -m 700 $folder"
rsync -a --relative "$folder/./source" "$host:$folder/"
built="target/$target/debug"
rsync -a --relative "$folder/./$built/sidedb" "$folder/./$built/examples/tasks" \
    "$folder/./$built/examples/tasks_web" "$host:$folder/"

# Both run whatever the first does: one failure doesn't hide another
state=success
cargo-zigbuild "${suites[@]}" --quiet --no-fail-fast || state=failure
cargo-zigbuild test --workspace --target "$target" --doc --quiet --no-fail-fast || state=failure

echo "$commit on $mac: $state"
if [ -n "$record" ]; then
    gh api --silent "repos/$repository/statuses/$commit" -f context=macos-by-hand -f state="$state" \
        -f description="The tests, built on Linux and run on $mac"
    echo "recorded on $repository"
fi
[ "$state" = success ]
