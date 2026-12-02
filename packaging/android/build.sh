#!/bin/sh
# Build Umber's Android package.
#
#   sh packaging/android/build.sh [arm64-v8a|x86_64] [out-dir]
#
# arm64-v8a is every phone and tablet and the one that is released. x86_64 is
# for the emulator on an ordinary computer.
#
# Wants: the Rust target, `cargo install cargo-ndk`, a JDK of 17 or newer,
# Gradle 9 on the path, and ANDROID_HOME naming an SDK that holds
# platforms;android-36, build-tools;36.0.0 and ndk;28.2.13676358.
#
# Signing is ANDROID_KEYSTORE_FILE and ANDROID_KEYSTORE_PASSWORD. With neither,
# the package is signed with this machine's debug key. That installs
# and runs, and must never be released: Android updates a copy only with the key
# it was installed under, so everybody who took it would be stuck on it.
# UMBER_RELEASE=1 refuses to build one, and the release workflow sets it on a
# tag.

set -eu

abi=${1:-arm64-v8a}
root=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
cd "$root"
out=${2:-dist}

# What a device calls the architecture, and what the file is called.
case "$abi" in
    arm64-v8a) name=arm64 ;;
    x86_64)    name=x86_64 ;;
    *) echo "no such ABI: $abi" >&2; exit 1 ;;
esac

if [ -z "${ANDROID_KEYSTORE_FILE:-}" ] && [ "${UMBER_RELEASE:-}" = 1 ]; then
    echo "a release has to be signed with the release key, and none was given" >&2
    exit 1
fi

sh packaging/android/check.sh

version=$(grep -m1 '^version = ' Cargo.toml | cut -d'"' -f2)
libs="${CARGO_TARGET_DIR:-$root/target}/android-libs"
# A library left from the other architecture would be packed beside this one.
rm -rf "$libs"
mkdir -p "$libs" "$out"

ANDROID_NDK_HOME="${ANDROID_NDK_HOME:-$ANDROID_HOME/ndk/28.2.13676358}"
export ANDROID_NDK_HOME
cargo ndk -t "$abi" --platform 28 -o "$libs" build --release -p umber-app

# Gradle on Windows wants a path Windows knows.
if command -v cygpath > /dev/null; then libs=$(cygpath -m "$libs"); fi
gradle -p packaging/android --no-daemon -PumberLibs="$libs" assembleRelease

apk=packaging/android/app/build/outputs/apk/release/app-release.apk

# A release signed with the wrong key cannot be taken back: whoever installs it
# is refused every later one. So the package is asked whose it is.
if [ -n "${ANDROID_KEYSTORE_FILE:-}" ]; then
    want=$(tr -d ' \r\n' < packaging/android/release-key.sha256)
    signer="$ANDROID_HOME/build-tools/36.0.0/apksigner"
    [ -f "$signer" ] || signer="$signer.bat"
    "$signer" verify --print-certs "$apk" | grep -q "SHA-256 digest: $want" || {
        echo "the package is not signed with the key in release-key.sha256" >&2
        exit 1
    }
fi

cp "$apk" "$out/umber-$version-android-$name.apk"
ls -l "$out/umber-$version-android-$name.apk"
