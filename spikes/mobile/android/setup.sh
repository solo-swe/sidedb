#!/bin/sh
# Installs what the mobile spike needs to build for Android and run an emulator, into
# ~/.local/share/sidedb-android (about 10 GB): a JDK, Android's command-line tools, the NDK, platform tools, the
# emulator and an x86_64 system image. Each download is checked against a pinned checksum. Run it again to finish an
# install that stopped; what is there already is kept.
set -eu

HOME_DIR="${SIDEDB_ANDROID_HOME:-$HOME/.local/share/sidedb-android}"
DOWNLOADS="$HOME_DIR/downloads"
mkdir -p "$DOWNLOADS"

JDK_URL="https://github.com/adoptium/temurin21-binaries/releases/download/jdk-21.0.13.1%2B2/OpenJDK21U-jdk_x64_linux_hotspot_21.0.13.1_2.tar.gz"
JDK_SHA256="bb8a93f9ae6e7a693b2b721e85dbeff26ae1a77447985a8d7afcdd9c7cf6222e"
TOOLS_URL="https://dl.google.com/android/repository/commandlinetools-linux-17093898_latest.zip"
TOOLS_SHA1="004febf4fc1c08a429c3a8bb9811ce5b48c69652"

API=35
PACKAGES="platform-tools emulator platforms;android-$API build-tools;35.0.0 system-images;android-$API;default;x86_64 ndk;29.0.14206865"

fetch() { # url file
    if [ ! -f "$2" ]; then
        curl -sSfL --retry 3 -o "$2.part" "$1"
        mv "$2.part" "$2"
    fi
}

if [ ! -x "$HOME_DIR/jdk/bin/java" ]; then
    fetch "$JDK_URL" "$DOWNLOADS/jdk.tar.gz"
    echo "$JDK_SHA256  $DOWNLOADS/jdk.tar.gz" | sha256sum -c -
    mkdir -p "$HOME_DIR/jdk"
    tar -xzf "$DOWNLOADS/jdk.tar.gz" -C "$HOME_DIR/jdk" --strip-components=1
fi

if [ ! -x "$HOME_DIR/sdk/cmdline-tools/latest/bin/sdkmanager" ]; then
    fetch "$TOOLS_URL" "$DOWNLOADS/cmdline-tools.zip"
    echo "$TOOLS_SHA1  $DOWNLOADS/cmdline-tools.zip" | sha1sum -c -
    rm -rf "$DOWNLOADS/cmdline-tools"
    busybox unzip -q "$DOWNLOADS/cmdline-tools.zip" -d "$DOWNLOADS"
    mkdir -p "$HOME_DIR/sdk/cmdline-tools"
    rm -rf "$HOME_DIR/sdk/cmdline-tools/latest"
    mv "$DOWNLOADS/cmdline-tools" "$HOME_DIR/sdk/cmdline-tools/latest"
    chmod +x "$HOME_DIR/sdk/cmdline-tools/latest/bin/"*
fi

export JAVA_HOME="$HOME_DIR/jdk"
export ANDROID_HOME="$HOME_DIR/sdk"
SDKMANAGER="$ANDROID_HOME/cmdline-tools/latest/bin/sdkmanager"

yes | "$SDKMANAGER" --licenses > "$DOWNLOADS/licenses.log"
# shellcheck disable=SC2086 # the packages are words
"$SDKMANAGER" --install $PACKAGES > "$DOWNLOADS/install.log"

rustup target add x86_64-linux-android aarch64-linux-android
if ! command -v cargo-ndk > /dev/null; then
    cargo install cargo-ndk --locked
fi

echo "Installed in $HOME_DIR"
