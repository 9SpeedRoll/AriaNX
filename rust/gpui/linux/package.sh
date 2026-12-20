#!/usr/bin/env bash
# Run on a Linux x86_64 builder. Both formats use the same tested application.
set -euo pipefail
cd "$(dirname "$0")/.."
target=${1:-linux}
case "$target" in appimage|flatpak|linux) ;; *) echo "Use appimage, flatpak or linux" >&2; exit 2;; esac
[[ $(uname -sm) == "Linux x86_64" ]] || { echo "Requires x86_64 Linux" >&2; exit 1; }
: "${ARTEMIS_MBEDTLS_DIR:?Set ARTEMIS_MBEDTLS_DIR to the Mbed TLS 3.6 source tree}"
for cmd in cargo cmake linuxdeploy convert; do command -v "$cmd" >/dev/null; done
if [[ $target != appimage ]]; then command -v flatpak >/dev/null; fi
export APPIMAGE_EXTRACT_AND_RUN=1
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$PWD/target}"
output="${ARIA_DIST:-$PWD/../../dist/linux}"
mkdir -p "$output"
output=$(realpath "$output")
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
id=io.github.speedroll9.Aria
version=$(sed -nE 's/^set\(VERSION_(MAJOR|MINOR|ALTER) "([0-9]+)"\).*/\2/p' ../../CMakeLists.txt | paste -sd .)
[[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]
cargo build --release --locked
exe="$CARGO_TARGET_DIR/release/aria"
SDL_VIDEO_DRIVER=dummy SDL_AUDIO_DRIVER=dummy SDL_RENDER_DRIVER=software "$exe" --self-test
convert ../../resources/img/moonlight_icon.jpg -resize 256x256! "$work/$id.png"
cp ../../LICENSE "$work/LICENSE"
cp "linux/$id.desktop" "$work/"
exe=$(realpath "$exe")
cd "$work"
linuxdeploy --appdir AppDir -e "$exe" -d "$id.desktop" -i "$id.png"
install -Dm644 LICENSE AppDir/usr/share/licenses/aria/LICENSE
if [[ $target != appimage ]]; then
    runtime=org.freedesktop.Platform
    flatpak build-init --arch=x86_64 bundle "$id" org.freedesktop.Sdk "$runtime" 25.08
    cp -a AppDir/usr/. bundle/files/
    flatpak build-finish --command=aria --share=network --share=ipc --socket=wayland \
        --socket=fallback-x11 --socket=pulseaudio --device=dri --device=input bundle
    flatpak build-export repo bundle stable
    flatpak build-bundle repo "$output/Aria-$version-x86_64.flatpak" "$id" stable
fi
if [[ $target != flatpak ]]; then
    export OUTPUT="$output/Aria-$version-x86_64.AppImage"
    linuxdeploy --appdir AppDir --output appimage
    test -s "$OUTPUT"
    SDL_VIDEO_DRIVER=dummy SDL_AUDIO_DRIVER=dummy SDL_RENDER_DRIVER=software "$OUTPUT" --self-test
fi
