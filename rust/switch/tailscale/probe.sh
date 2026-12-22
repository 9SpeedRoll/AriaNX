#!/usr/bin/env bash
# Standalone, offline NRO link check. Does not replace the client build.
set -euo pipefail
cd "$(dirname "$0")"
: "${DEVKITPRO:?Set DEVKITPRO to the Switch SDK}"
target=aarch64-nintendo-switch-newlib
source ../toolchain.sh
std=${ARTEMIS_STD:-../build/$std_cache}
if command -v cygpath >/dev/null; then
    std=$(cygpath -u "$std")
    DEVKITPRO=$(cygpath -u "$DEVKITPRO")
    if [[ -n "${ARTEMIS_ARM_BIN:-}" ]]; then ARTEMIS_ARM_BIN=$(cygpath -u "$ARTEMIS_ARM_BIN"); fi
fi
native_path() {
    if command -v cygpath >/dev/null; then cygpath -am "$1"; else realpath "$1"; fi
}
test -f "$std/ready" || { echo "Prepare the patched std with rust/switch/archive.sh --probe"; exit 1; }
bash prepare.sh --cached
export __CARGO_TESTS_ONLY_SRC_ROOT
__CARGO_TESTS_ONLY_SRC_ROOT=$(native_path "$std/library")
export CARGO_TARGET_AARCH64_NINTENDO_SWITCH_NEWLIB_RUSTFLAGS='-Ctarget-cpu=cortex-a57 --cfg=getrandom_backend="custom" --cfg=chacha20_force_neon'
cargo=(rustup run "$nightly" cargo)
args=(--locked --features live,probe -Zjson-target-spec --target "$(native_path "$std/switch/$target.json")")
deps=$("${cargo[@]}" tree "${args[@]}" --edges normal --prefix none)
if grep -q '^libc v' <<< "$deps"; then echo "Stock libc in Horizon dependency graph"; exit 1; fi
"${cargo[@]}" build "${args[@]}" --release --lib \
    -Zchecksum-freshness --config 'build.fingerprint="content"' -Zbuild-std=std,panic_abort
nx="$DEVKITPRO/libnx"
dk="$DEVKITPRO/devkitA64"
arm="${ARTEMIS_ARM_BIN:-$dk/bin}/aarch64-none-elf"
tools="$DEVKITPRO/tools/bin"
archive="target/$target/release/libartemis_tsnx.a"
out=target/AriaNX-Rust-Tailscale-Probe
flags=(-O2 -Wall -Wextra -fPIE -march=armv8-a+crc+crypto -D__SWITCH__ "-I$nx/include")
if [[ -n "${ARTEMIS_ARM_BIN:-}" ]]; then
    libdir="$dk/aarch64-none-elf"
    gcc="$dk/lib/gcc/aarch64-none-elf/15.2.0/pic"
    flags+=(-isystem "$libdir/include")
else
    flags+=(-mtp=soft)
fi
"$arm-gcc" "${flags[@]}" -c ../main.c -o "$out.o"
"$arm-gcc" "${flags[@]}" -c udp.c -o "$out-udp.o"
"$arm-gcc" "${flags[@]}" -c target/tsnx/native/driver/tsnx_ssl.c -o "$out-ssl.o"
if [[ -n "${ARTEMIS_ARM_BIN:-}" ]]; then
    "$arm-ld" -T "$nx/switch.ld" -pie --no-dynamic-linker --gc-sections -z text -z now \
        -z pack-relative-relocs --build-id=sha1 --spare-dynamic-tags=0 --require-defined=main \
        "$gcc/crti.o" "$gcc/crtbegin.o" "$out.o" "$out-ssl.o" "$out-udp.o" --start-group "$archive" \
        "-L$nx/lib" "-L$libdir/lib/pic" "-L$gcc" -lnx -lc -lm -lsysbase -lgcc \
        --end-group "$gcc/crtend.o" "$gcc/crtn.o" -o "$out.elf"
else
    "$arm-gcc" "${flags[@]}" "-specs=$nx/switch.specs" "$out.o" "$out-ssl.o" "$out-udp.o" \
        "$archive" "-L$nx/lib" -lnx -o "$out.elf"
fi
undefined=$("$arm-nm" -u "$out.elf")
if [[ -n "$undefined" ]]; then echo "Unresolved symbols: $undefined"; exit 1; fi
"$arm-nm" --defined-only "$out.elf" > "$out.symbols"
for sym in artemis_main tsnx_ssl_start tsnx_ssl_read tsnx_ssl_write artemis_csrng; do
    grep -Eq "[[:space:]]$sym$" "$out.symbols" || { echo "Missing symbol $sym"; exit 1; }
done
for component in tsnx_core ts_tunnel artemis_tsnx; do
    grep -q "$component" "$out.symbols" || { echo "Missing Rust component $component"; exit 1; }
done
"$tools/nacptool" --create "AriaNX-Rust Tailscale Probe" 9SpeedRoll 0.1.0 "$out.nacp"
"$tools/elf2nro" "$out.elf" "$out.nro" --icon=../assets/arianx-rust-probe.jpg "--nacp=$out.nacp"
test "$(dd if="$out.nro" bs=1 skip=16 count=4 2>/dev/null)" = NRO0
echo "Built $PWD/$out.nro"
