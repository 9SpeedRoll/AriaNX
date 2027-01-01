#!/usr/bin/env bash
# Build only the Rust archive. The platform front end provides libnx and packages the NRO.
set -euo pipefail
cd "$(dirname "$0")/.."
source switch/toolchain.sh
target=aarch64-nintendo-switch-newlib
source switch/options.sh
# Standalone archive builds are for development. Packaging passes its own choice.
ARTEMIS_SWITCH_ITERATE=${ARTEMIS_SWITCH_ITERATE:-1}
switch_options 0 "$@"
manifest=crates/client/Cargo.toml
if [[ $lib == artemis_probe ]]; then manifest=switch/probe/Cargo.toml; fi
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
std="$cache/$std_cache"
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
        tr -d '\r' < "$abi_patch" | git -c core.autocrlf=false apply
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
export CARGO_TARGET_AARCH64_NINTENDO_SWITCH_NEWLIB_RUSTFLAGS='-Ctarget-cpu=cortex-a57 --cfg=getrandom_backend="custom" --cfg=chacha20_force_neon'
out="$cache/target"
# Staging preserves timestamps and the ABI generator rewrites identical files.
# This nightly requires both options to compare the actual input bytes.
freshness=(-Zchecksum-freshness --config 'build.fingerprint="content"')
if [[ ${ARTEMIS_CHECK_ABI:-0} == 1 ]]; then
    # Check the same patched sources as std, isolated from application dependencies.
    mkdir -p "$std/abi"
    cat > "$std/abi/Cargo.toml" <<'EOF'
[workspace]
[package]
name = "artemis-abi"
version = "0.0.0"
edition = "2021"
[lib]
path = "abi.rs"
[dependencies]
libc = { path = "../switch/patches/libc-0.2.191", default-features = false }
EOF
    perl switch/abi.pl "$cache/abi.bin" > "$std/abi/abi.rs"
    rustup run "$nightly" cargo check "${freshness[@]}" -Zbuild-std=core -Zjson-target-spec \
        --manifest-path "$(native_path "$std/abi/Cargo.toml")" --release \
        --target "$(native_path "$std/switch/$target.json")" --target-dir "$(native_path "$out")"
fi
args=(--manifest-path "$manifest" --locked -Zjson-target-spec --target "$(native_path "$std/switch/$target.json")")
if [[ $ARTEMIS_SWITCH_TLS == 1 ]]; then
    source switch/tls/enable.sh
fi
if [[ $ARTEMIS_SWITCH_MEDIA == 1 ]]; then
    args+=(--features switch-media)
    # Use the full version, before the launcher shortens the test suffix.
    if renderer_restart_version "${ARTEMIS_VERSION:-$(tr -d '\r\n' < VERSION)}"; then
        args+=(--features switch-renderer-restart)
        echo "Test build: in-stream renderer restart enabled"
    fi
    if [[ $ARTEMIS_DISPLAY_CLOCK == 1 ]]; then
        args+=(--features switch-display-clock)
        echo "Switch VSync-aware swapchain enabled"
    fi
    if [[ ${ARTEMIS_IN_PLACE:-0} == 1 ]]; then
        args+=(--features switch-in-place)
        echo "Experimental in-place rendering enabled"
    fi
    if [[ $ARTEMIS_PRIVATE_TESTS == 1 ]]; then
        args+=(--features switch-private-tests)
        echo "Private Switch test menus enabled"
    fi
    if [[ $ARTEMIS_STREAM_STARTUP == 1 ]]; then
        args+=(--features switch-stream-startup)
        echo "Animated stream startup enabled"
    fi
    if [[ $ARTEMIS_DISPLAY_SWEEP == 1 ]]; then
        args+=(--features switch-display-sweep)
        echo "Private display test picker enabled"
    fi
    if [[ $ARTEMIS_GPU_OVERLAP == 1 ]]; then
        args+=(--features switch-gpu-overlap)
        if [[ $ARTEMIS_EARLY_POST_FENCE == 1 ]]; then
            args+=(--features switch-early-post-fence)
            echo "Switch early post-process fence enabled for all pacing profiles"
        fi
    fi
    if [[ $ARTEMIS_QUEUED_PREP == 1 ]]; then
        args+=(--features switch-queued-prep)
        echo "Switch queued display preparation enabled"
    fi
    if [[ $ARTEMIS_ADAPTIVE_RESERVE == 1 ]]; then
        args+=(--features switch-adaptive-reserve)
    fi
fi
if [[ $lib == artemis_client && ${ARTEMIS_SWITCH_USB_PROBE:-0} == 1 ]]; then
    args+=(--features switch-usb-probe)
fi
if [[ $ARTEMIS_SWITCH_REMOTE == 1 ]]; then
    args+=(--features switch-remote)
fi
if [[ $ARTEMIS_SWITCH_TAILSCALE == 1 ]]; then
    source switch/tailscale/enable.sh
fi
# Only std has the ABI patch. A second libc in the target graph would use incompatible layouts.
deps=$(rustup run "$nightly" cargo tree "${args[@]}" --edges normal --prefix none)
if grep -q '^libc v' <<< "$deps"; then
    echo "Target dependencies include stock libc. Use the Switch ABI for this dependency first." >&2
    exit 1
fi
rustup run "$nightly" cargo build "${args[@]}" --lib --profile "$archive_profile" \
    "${freshness[@]}" -Zbuild-std=std,panic_abort \
    --target-dir "$(native_path "$out")"
archive="$out/$target/$archive_profile/lib$lib.a"
test -s "$archive"
echo "Built $(native_path "$archive")"
