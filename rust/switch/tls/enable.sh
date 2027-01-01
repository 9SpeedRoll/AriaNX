#!/usr/bin/env bash
# Sourced by archive.sh after args is initialized, before its stock-libc guard.
# Keep both the normal workspace lock and the Switch std lock untouched.
enable_switch_tls() {
    local repo="$cache/abi.git" tree=1262d832455d345066842c3b341319e5eadd20bd
    local path=switch/patches/ring-0.17.14
    local arm dk stage ring cache_key
    : "${DEVKITPRO:?Set DEVKITPRO to your devkitPro root}"
    dk="$DEVKITPRO/devkitA64"
    arm="${ARTEMIS_ARM_BIN:-$dk/bin}/aarch64-none-elf"
    if command -v cygpath >/dev/null; then
        dk=$(cygpath -u "$dk")
        arm=$(cygpath -u "$arm")
    fi
    [[ -x "$arm-gcc" && -x "$arm-ar" ]] || {
        echo "Missing $arm-gcc or $arm-ar" >&2
        return 1
    }
    [[ $(git -C "$repo" rev-parse "$revision:$path") == "$tree" ]] || {
        echo "Unexpected Switch ring tree. Revalidate the TLS patch." >&2
        return 1
    }

    # The SDK fork supports AArch64 Horizon. Route only its Switch entropy
    # through the client's libnx csrng provider, never the 3DS libc backend.
    # Keep paths stable for incremental rustc. Only remove a directory we
    # created ourselves. Concurrent builds get their own private snapshot.
    stage="$cache/tls-app"
    if ! mkdir "$stage" 2>/dev/null; then
        stage=$(mktemp -d "$cache/tls-XXXXXXXX")
    fi
    readonly tls_stage="$stage"
    trap 'rm -rf -- "${tls_stage:?}"' EXIT
    # Keep this workspace separate. A global resolver.lockfile-path also
    # changes dependency resolution for nightly's -Zbuild-std.
    # The patched crate has a stable absolute path so Cargo can reuse ring.
    cache_key=$(git hash-object switch/tls/enable.sh)
    ring="$cache/ring-$tree-$cache_key"
    mkdir "$stage/app"
    tar --exclude=target -cf - Cargo.toml crates switch/entropy.rs switch/assets | tar -xf - -C "$stage/app"
    tar -C .. -cf - resources/i18n resources/shaders resources/font/{switch_font,switch_icons}.ttf \
        resources/img/{moonlight_96,star,play}.png resources/img/moonlight_icon.jpg | tar -xf - -C "$stage"
    printf '\n[patch.crates-io]\nring = { path = "../../%s" }\n' "${ring##*/}" >>"$stage/app/Cargo.toml"
    if [[ ! -f "$ring/.ready" ]]; then
    mkdir -p "$ring"
    git -c core.autocrlf=false -C "$repo" archive "$tree" | tar -x -C "$ring"
    sed -i "s/^\\[dependencies\\.getrandom\\]$/[target.'cfg(not(target_os = \"horizon\"))'.dependencies.getrandom]/" "$ring/Cargo.toml"
    cat >>"$ring/Cargo.toml" <<'TOML'

[target.'cfg(target_os = "horizon")'.dependencies.switch-rng]
package = "getrandom"
version = "=0.4.4"
TOML
    sed -i '/getrandom::getrandom(dest)/c\
        #[cfg(target_os = "horizon")]\
        use switch_rng::fill as fill_random;\
        #[cfg(not(target_os = "horizon"))]\
        use getrandom::getrandom as fill_random;\
        fill_random(dest).map_err(|_| error::Unspecified)' "$ring/src/rand.rs"
    touch "$ring/.ready"
    fi

    # Derive only the path override and one dependency edge. Cargo --locked
    # validates the result, including every other package version and checksum.
    tr -d '\r' <Cargo.lock >"$stage/registry.lock"
    grep -q '^checksum = "a4689e6c2294d81e88dc6261c768b63bc4fcdb852be6d1352498b114f61383b7"$' "$stage/registry.lock" || {
        echo "Expected the locked crates.io ring 0.17.14." >&2
        return 1
    }
    sed '/^name = "ring"$/,/^$/ {
        /^source = /d
        /^checksum = /d
        /^ "getrandom 0.2.17",$/a\
 "getrandom 0.4.4",
    }' "$stage/registry.lock" >"$stage/app/Cargo.lock"
    args[1]=$(native_path "$stage/app/$manifest")
    args+=(--features switch-tls)

    export CC_aarch64_nintendo_switch_newlib AR_aarch64_nintendo_switch_newlib
    CC_aarch64_nintendo_switch_newlib=$(native_path "$arm-gcc")
    AR_aarch64_nintendo_switch_newlib=$(native_path "$arm-ar")
    export CFLAGS_aarch64_nintendo_switch_newlib="-march=armv8-a+crc+crypto -fPIE"
    if [[ -n "${ARTEMIS_ARM_BIN:-}" ]]; then
        export CC_SHELL_ESCAPED_FLAGS=1
        CFLAGS_aarch64_nintendo_switch_newlib+=" -isystem \"$(native_path "$dk/aarch64-none-elf/include")\""
    else
        CFLAGS_aarch64_nintendo_switch_newlib+=" -mtp=soft"
    fi
}
enable_switch_tls
