#!/bin/sh
# Run on the target Linux/macOS machine with the native development libraries.
set -eu
[ "$#" -eq 1 ] || { echo "Usage: $0 NEW_DIRECTORY" >&2; exit 2; }
here=$(CDPATH= cd "$(dirname "$0")" && pwd)
output=$1
case "$output" in /*) ;; *) output="$PWD/$output";; esac
cd "$here/.."
case "$(uname -s)" in
  Linux) folder="$output" ;;
  Darwin) folder="$output/Artemis.app/Contents/MacOS" ;;
  *) echo 'Use package.ps1 on Windows' >&2; exit 2 ;;
esac
cargo build --offline --release -p artemis-desktop --features native
binary="${CARGO_TARGET_DIR:-target}/release/artemis-desktop"
[ -x "$binary" ] || { echo 'Set CARGO_TARGET_DIR to the native Cargo target directory' >&2; exit 1; }
mkdir "$output"
mkdir -p "$folder"
install -m 755 "$binary" "$folder/artemis-desktop"
cp ../LICENSE crates/desktop/README.md "$output/"
if [ "$(uname -s)" = Darwin ]; then
    cp "$here/Info.plist" "$folder/../Info.plist"
    xcrun swiftc "$here/Launcher.swift" -o "$folder/Artemis"
    codesign --force --sign - "$output/Artemis.app"
else
    install -m 755 "$here/install-handler.sh" "$folder/install-handler.sh"
fi
printf '%s\n' "$output"
