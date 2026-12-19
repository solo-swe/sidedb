#!/bin/sh
# The library's size for arm64 phones with each part: sidedb alone, with gix (git://), then HTTPS, then S3. Stripped, and
# compressed as an APK carries it (gzip -9 stands in for the APK's deflate).
set -eu
cd "$(dirname "$0")/.."
ANDROID_HOME="${SIDEDB_ANDROID_HOME:-$HOME/.local/share/sidedb-android}/sdk"
export ANDROID_NDK_HOME="$ANDROID_HOME/ndk/29.0.14206865"
export ANDROID_HOME
mkdir -p out/sizes

size() { # name, then features
    name=$1
    shift
    cargo ndk --platform 26 -t arm64-v8a build --release --lib --no-default-features "$@" > /dev/null 2>&1
    cp target/aarch64-linux-android/release/libsidedb_mobile_spike.so "out/sizes/$name.so"
    gzip -9 -k -f "out/sizes/$name.so"
    echo "$name: $(wc -c < "out/sizes/$name.so") bytes, $(wc -c < "out/sizes/$name.so.gz") compressed"
}

size sidedb-only
size git --features git
size git-https --features https
size git-https-s3 --features https,s3
