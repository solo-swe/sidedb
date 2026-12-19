#!/bin/sh
# Runs the measure binary on the emulator (built by build.sh): pushes it, then runs it in a folder of its own with
# the arguments given after the folder name; the host's servers are at 10.0.2.2 there. Prints its JSON lines.
#   measure.sh <run name> git git://10.0.2.2/data.git refs/sidedb/db/<name> basics 1000
set -eu
cd "$(dirname "$0")/.."
ADB="${SIDEDB_ANDROID_HOME:-$HOME/.local/share/sidedb-android}/sdk/platform-tools/adb"
RUN=$1
shift
"$ADB" push -q target/x86_64-linux-android/release/measure /data/local/tmp/measure
"$ADB" shell chmod 755 /data/local/tmp/measure
"$ADB" shell rm -rf "/data/local/tmp/spike/$RUN"
"$ADB" shell /data/local/tmp/measure "/data/local/tmp/spike/$RUN" "$@"
