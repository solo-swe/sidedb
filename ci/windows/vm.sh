#!/usr/bin/env bash
# sidedb's Windows VM: `up` starts it (the first start downloads and installs Windows, then install.ps1 sets up the
# tools: an hour or more), `wait` waits for that install, `check` runs `cargo make check` in it, `down` stops it and
# keeps its disk, `ssh` opens a shell in it.
#
# The VM's disk is kept in $SIDEDB_WINDOWS_STORAGE (default ~/.local/share/sidedb-windows), outside the repository,
# which the VM sees as a read-only share. Its SSH key and known hosts are in ci/windows/.state, never committed.
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
state="$here/.state"
export SIDEDB_WINDOWS_STORAGE="${SIDEDB_WINDOWS_STORAGE:-${XDG_DATA_HOME:-$HOME/.local/share}/sidedb-windows}"

compose() { docker compose -f "$here/compose.yml" "$@"; }

vm() {
    ssh -p 12222 -i "$state/id_ed25519" \
        -o StrictHostKeyChecking=accept-new -o UserKnownHostsFile="$state/known_hosts" \
        -o ConnectTimeout=10 -o BatchMode=yes sidedb@127.0.0.1 "$@"
}

# sidedb's other VMs and test containers: the machine is shared, so only one of them runs at a time
others() { docker ps --format '{{.Names}}' | grep -E '^sidedb-' | grep -vx 'sidedb-windows' || true; }

case "${1:-}" in
up)
    busy="$(others)"
    if [ -n "$busy" ]; then
        echo "not starting: sidedb's $busy is running, and only one runs at a time" >&2
        exit 1
    fi
    mkdir -p "$state/oem" "$SIDEDB_WINDOWS_STORAGE"
    [ -f "$state/id_ed25519" ] || ssh-keygen -q -t ed25519 -N '' -C sidedb-windows -f "$state/id_ed25519"
    cp "$here"/oem/* "$state/oem/"
    cp "$state/id_ed25519.pub" "$state/oem/authorized_keys"
    compose up -d
    echo "started: watch the install at http://127.0.0.1:18006, then run: $0 wait"
    ;;
wait)
    # The first install takes long: Windows, then the build tools. ${WAIT_MINUTES} caps the wait (default 180)
    deadline=$(($(date +%s) + ${WAIT_MINUTES:-180} * 60))
    until [ "$(vm 'Test-Path C:\OEM\installed' 2>/dev/null | tr -d '\r')" = "True" ]; do
        if [ "$(date +%s)" -ge "$deadline" ]; then
            echo "the install hasn't finished; see http://127.0.0.1:18006 or C:\\OEM\\install.log" >&2
            exit 1
        fi
        sleep 30
    done
    echo "installed"
    ;;
check)
    # The script is read from the share, so its latest version runs
    vm 'powershell -NoProfile -ExecutionPolicy Bypass -File \\host.lan\Data\ci\windows\oem\check.ps1'
    ;;
ssh)
    shift
    vm "$@"
    ;;
down)
    compose down
    ;;
*)
    echo "usage: $0 up|wait|check|ssh|down" >&2
    exit 2
    ;;
esac
