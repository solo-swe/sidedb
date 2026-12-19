#!/bin/sh
# Builds the spike for Android with the NDK setup.sh installed: the library an app loads (libsidedb_mobile_spike.so,
# for arm64 phones and the x86_64 emulator) and the measure binary for the emulator. Then the Kotlin bindings, by
# UniFFI from the host build. Prints each file's size.
set -eu
cd "$(dirname "$0")/.."
ANDROID_HOME="${SIDEDB_ANDROID_HOME:-$HOME/.local/share/sidedb-android}/sdk"
export ANDROID_NDK_HOME="$ANDROID_HOME/ndk/29.0.14206865"
export ANDROID_HOME

cargo ndk --platform 26 -t arm64-v8a -t x86_64 -o out/jniLibs build --release --lib
cargo ndk --platform 26 -t x86_64 build --release --bin measure

# From the debug build: the release one is stripped, of the symbols UniFFI reads its metadata from
cargo build --lib
cargo run --features bindgen --bin uniffi-bindgen -- generate \
    --library target/debug/libsidedb_mobile_spike.so --language kotlin --out-dir out/kotlin

ls -l out/jniLibs/arm64-v8a/libsidedb_mobile_spike.so out/jniLibs/x86_64/libsidedb_mobile_spike.so \
    target/x86_64-linux-android/release/measure
find out/kotlin -name '*.kt' -exec ls -l {} +
