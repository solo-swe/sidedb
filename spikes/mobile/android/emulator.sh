#!/bin/sh
# The spike's Android emulator (Android 35, x86_64, on KVM), in a container: /dev/kvm through Docker, for a user
# outside the kvm group. `up` creates the virtual device the first time, starts the emulator headless with 2 CPUs
# (the machine is shared: the spike's two containers take 1 each) on the host's network, so it reaches the spike's
# servers at 10.0.2.2 and the host's adb reaches it, then waits for it to boot; `down` stops and removes it.
# Run with access to Docker: sg docker -c 'sh spikes/mobile/android/emulator.sh up'
set -eu
HERE="$(cd "$(dirname "$0")" && pwd)"
DATA="${SIDEDB_ANDROID_HOME:-$HOME/.local/share/sidedb-android}"
SDK="$DATA/sdk"
ADB="$SDK/platform-tools/adb"
NAME="${2:-sidedb-spike}"
CONTAINER=sidedb-spike-emulator

case "${1:-}" in
up)
    if docker ps --format '{{.Names}}' | grep -v "^$CONTAINER\$" | grep -q '^sidedb-.*emulator\|^sidedb-windows'; then
        echo "another sidedb VM runs: stop it first" >&2
        exit 1
    fi
    mkdir -p "$DATA/avd"
    if [ ! -f "$DATA/avd/$NAME.ini" ]; then
        echo no | JAVA_HOME="$DATA/jdk" ANDROID_HOME="$SDK" ANDROID_AVD_HOME="$DATA/avd" \
            "$SDK/cmdline-tools/latest/bin/avdmanager" create avd -n "$NAME" \
            -k "system-images;android-35;default;x86_64" -d pixel_6
    fi
    docker build -q -t sidedb-spike-emulator -f "$HERE/emulator.Dockerfile" "$HERE" > /dev/null
    docker rm -f "$CONTAINER" > /dev/null 2>&1 || true
    docker run -d --name "$CONTAINER" --network host --cpus 2 --device /dev/kvm \
        --group-add "$(stat -c %g /dev/kvm)" --user "$(id -u):$(id -g)" \
        -e HOME=/tmp -e ANDROID_HOME="$SDK" -e ANDROID_AVD_HOME="$DATA/avd" -v "$DATA:$DATA" \
        sidedb-spike-emulator \
        "$SDK/emulator/emulator" -avd "$NAME" -no-window -no-audio -no-boot-anim -no-snapshot -no-metrics \
        -cores 2 -memory 2048 -gpu swiftshader_indirect > /dev/null
    "$ADB" start-server > /dev/null 2>&1
    tries=0
    until [ "$("$ADB" shell getprop sys.boot_completed 2>/dev/null | tr -d '\r')" = 1 ]; do
        tries=$((tries + 1))
        if [ "$tries" -gt 150 ] || [ -z "$(docker ps -q -f name="^$CONTAINER\$")" ]; then
            echo "the emulator didn't boot; its log:" >&2
            docker logs --tail 30 "$CONTAINER" >&2
            exit 1
        fi
        sleep 2
    done
    echo "booted"
    ;;
down)
    "$ADB" emu kill > /dev/null 2>&1 || true
    docker rm -f "$CONTAINER" > /dev/null 2>&1 || true
    "$ADB" kill-server > /dev/null 2>&1 || true
    ;;
*)
    echo "usage: emulator.sh up [virtual device]|down" >&2
    exit 2
    ;;
esac
