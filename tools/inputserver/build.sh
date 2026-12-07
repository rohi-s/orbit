#!/usr/bin/env bash
# Build the resident input server: javac against android.jar, then dex it.
#
# Deliberately NOT part of the gradle app build. This is not app code — it runs as the `shell` user via
# app_process, and building it with the app would imply it ships inside the APK, where it would have the
# app's permissions and be unable to inject anything.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
sdk="${ANDROID_SDK:-$HOME/android-sdk}"
jdk="${JAVA_HOME:-$HOME/.local/jdk/jdk-21.0.12+8}"
platform="$(ls -d "$sdk"/platforms/android-* | sort -V | tail -1)"
d8="$(ls "$sdk"/build-tools/*/d8 | sort -V | tail -1)"

out="$here/build"
rm -rf "$out"; mkdir -p "$out/classes"

# `-source/-target 8` rather than `--release 8`: `--release` refuses to coexist with an explicit
# bootclasspath, and the bootclasspath is not optional here — it is what makes this compile against
# Android's framework instead of the desktop JDK's.
"$jdk/bin/javac" -source 8 -target 8 \
  -bootclasspath "$platform/android.jar" \
  -d "$out/classes" \
  "$here/OrbitInput.java" 2>&1 | grep -vE "bootstrap class path|source value 8|target value 8|deprecat" || true

test -d "$out/classes/dev/orbit/inputserver" || { echo "javac produced no classes"; exit 1; }
"$d8" --release --min-api 26 --output "$out" $(find "$out/classes" -name '*.class')
mv "$out/classes.dex" "$here/orbit-input.dex"
echo "built $here/orbit-input.dex ($(stat -c%s "$here/orbit-input.dex") bytes)"
