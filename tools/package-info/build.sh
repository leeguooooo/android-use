#!/bin/sh
set -eu
cd "$(dirname "$0")"
sdk=${ANDROID_SDK_ROOT:-"$HOME/Library/Android/sdk"}
platform="$sdk/platforms/android-37.0/android.jar"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
javac --release 8 -cp "$platform" -d "$work" PackageInfoReader.java
java -Xmx256m -cp "$sdk/build-tools/36.0.0/lib/d8.jar" com.android.tools.r8.D8 --min-api 26 --lib "$platform" --output "$work" "$work/com/androiduse/PackageInfoReader.class"
cp "$work/classes.dex" package-info.dex
