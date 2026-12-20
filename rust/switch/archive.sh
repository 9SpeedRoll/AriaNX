#!/usr/bin/env bash
# Build only the Rust archive. The platform front end provides libnx and packages the NRO.
set -euo pipefail
cd "$(dirname "$0")/.."
nightly=nightly-2026-10-26
revision=ff30ca80c01dcaed260f4284a8157c63352dae9f
target=aarch64-nintendo-switch-newlib
case "$*" in
    "") manifest=crates/client/Cargo.toml; lib=artemis_client ;;
    --probe) manifest=switch/probe/Cargo.toml; lib=artemis_probe ;;
    *) echo "Usage: $0 [--probe]" >&2; exit 2 ;;
esac
test -f "$manifest" || { echo "Missing $manifest" >&2; exit 1; }

# Cargo is a Windows program under Git Bash, so it needs native paths.
native_path() {
    if command -v cygpath >/dev/null; then cygpath -am "$1"; else echo "$1"; fi
}
sysroot=$(rustup run "$nightly" rustc --print sysroot)
if command -v cygpath >/dev/null; then sysroot=$(cygpath -u "$sysroot"); fi
src=$sysroot/lib/rustlib/src/rust/library
test -f "$src/Cargo.lock" || { echo "Install rust-src for $nightly" >&2; exit 1; }

cache="$PWD/switch/build"
mkdir -p "$cache"
std="$cache/$nightly-$revision"
if [[ ! -f "$std/ready" ]]; then
    # Extract only the target, std patch, and ABI definitions from the pinned commit.
    repo="$cache/abi.git"
    if [[ ! -d "$repo" ]]; then git init --quiet --bare "$repo"; fi
    if ! git -C "$repo" cat-file -e "$revision^{commit}" 2>/dev/null; then
        git -C "$repo" fetch --depth=1 --no-tags https://github.com/MakrSas/horizon-switch.git "$revision"
    fi
    prep=$(mktemp -d "$cache/prepare-XXXXXXXX")
    git -c core.autocrlf=false -C "$repo" archive "$revision" LICENSE "switch/$target.json" switch/std/std.patch \
        switch/patches/libc-0.2.191 | tar -x -C "$prep"
    cp -R "$src" "$prep/library"
    (
        cd "$prep"
        # Keep std's parallelism fallback. The optional CPU count hook needs an unrelated shim.
        git -c core.autocrlf=false apply --exclude='*library/std/src/sys/thread/unix.rs' switch/std/std.patch
        sed -i 's|@SWITCH_DIR@|../switch|g' library/Cargo.toml
        # Resolve std against the Switch ABI, not the stock Horizon (3DS) layout.
        grep -A1 '^name = "libc"' library/Cargo.lock | grep -q '^version = "0.2.191"$'
        sed -i '/^name = "libc"$/,/^$/ { /^source = /d; /^checksum = /d; }' library/Cargo.lock
        touch ready
    )
    mv -T "$prep" "$std"
fi
export __CARGO_TESTS_ONLY_SRC_ROOT
__CARGO_TESTS_ONLY_SRC_ROOT=$(native_path "$std/library")
export CARGO_TARGET_AARCH64_NINTENDO_SWITCH_NEWLIB_RUSTFLAGS='-Ctarget-cpu=cortex-a57 --cfg=getrandom_backend="custom"'
out="$cache/target"
args=(--manifest-path "$manifest" --locked -Zjson-target-spec --target "$(native_path "$std/switch/$target.json")")
if [[ ${ARTEMIS_SWITCH_TLS:-1} == 1 && $lib == artemis_client ]]; then
    source switch/tls/enable.sh
fi
if [[ ${ARTEMIS_SWITCH_MEDIA:-0} == 1 && $lib == artemis_client ]]; then
    args+=(--features switch-media)
fi
if [[ ${ARTEMIS_SWITCH_REMOTE:-0} == 1 && $lib == artemis_client ]]; then
    args+=(--features switch-remote)
fi
if [[ ${ARTEMIS_SWITCH_TAILSCALE:-0} == 1 && $lib == artemis_client ]]; then
    source switch/tailscale/enable.sh
fi
# Only std has the ABI patch. A second libc in the target graph would use incompatible layouts.
deps=$(rustup run "$nightly" cargo tree "${args[@]}" --edges normal --prefix none)
if grep -q '^libc v' <<< "$deps"; then
    echo "Target dependencies include stock libc. Use the Switch ABI for this dependency first." >&2
    exit 1
fi
# Staging preserves source timestamps. A build still running when a newer
# revision is checked out can otherwise make that revision look older than
# the cached library. Compare source bytes in the shared target directory.
rustup run "$nightly" cargo build "${args[@]}" --lib --release -Zchecksum-freshness -Zbuild-std=std,panic_abort \
    --target-dir "$(native_path "$out")"
archive="$out/$target/release/lib$lib.a"
test -s "$archive"
echo "Built $(native_path "$archive")"
