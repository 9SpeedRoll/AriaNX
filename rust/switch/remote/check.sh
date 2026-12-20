#!/usr/bin/env bash
# Link only. Never call the VPN SDKs or load user settings.
set -euo pipefail
cd "$(dirname "$0")/.."
: "${DEVKITPRO:?Set DEVKITPRO to the devkitPro root}"
if command -v cygpath >/dev/null; then
    DEVKITPRO=$(cygpath -u "$DEVKITPRO")
    if [[ -n "${ARTEMIS_ARM_BIN:-}" ]]; then ARTEMIS_ARM_BIN=$(cygpath -u "$ARTEMIS_ARM_BIN"); fi
fi
nx="$DEVKITPRO/libnx"
dk="$DEVKITPRO/devkitA64"
arm="${ARTEMIS_ARM_BIN:-$dk/bin}/aarch64-none-elf"
source remote/native.sh

# Require every Rust import even with section GC. Verify both independent
# transport instances and the newlib handle override are in the resulting ELF.
required=(main __alloc_handle wg_init netbird_internal_wg_init lwip_init netbird_internal_lwip_init)
while IFS= read -r symbol; do required+=("$symbol"); done < <(
    sed -nE 's/^extern .* ([a-z0-9_]+)\(.*/\1/p' "$remote_stage/abi.h"
)
[[ ${#required[@]} -eq 31 ]] || { echo "Unexpected remote ABI inventory" >&2; exit 1; }
force=()
for symbol in "${required[@]}"; do force+=("-Wl,--require-defined=$symbol"); done
out="$remote_stage/remote-check"
flags=("${remote_flags[@]}" "-I$remote_stage/netbird-switch/include" -I../../app/src/vpn "-I$remote_stage")
# Exercise the mismatch seen in the original Fast UDP declaration. The
# compiler must reject bool here even though both variants would link.
sed 's/netbird_is_ready() -> c_int/netbird_is_ready() -> bool/' \
    ../crates/remote/src/adapters/native.rs | perl remote/abi.pl > "$out.invalid.h"
if "$arm-gcc" "${flags[@]}" -x c -fsyntax-only "$out.invalid.h" 2> "$out.invalid.log"; then
    echo "Unexpectedly accepted a mismatched netbird_is_ready declaration" >&2
    exit 1
fi
grep -q "netbird_is_ready" "$out.invalid.log"
if [[ -n "${ARTEMIS_ARM_BIN:-}" ]]; then
    "$arm-readelf" -Wr "$remote_stage/netbird-switch/socket_fixed.o" > "$out.relocs"
    for slot in g_bsdErrno g_bsdResult; do
        grep -q "R_AARCH64_TLSLE_ADD_TPREL_HI12 .* $slot " "$out.relocs"
        grep -q "R_AARCH64_TLSLE_ADD_TPREL_LO12_NC .* $slot " "$out.relocs"
    done
    gcc="$dk/lib/gcc/aarch64-none-elf/15.2.0/pic"
    lib="$dk/aarch64-none-elf"
    flags+=(-nostdlib "-Wl,-T,$nx/switch.ld" -pie -Wl,--no-dynamic-linker,--gc-sections
            -Wl,-z,text,-z,now,-z,pack-relative-relocs,--build-id=sha1,--spare-dynamic-tags=0
            "$gcc/crti.o" "$gcc/crtbegin.o" "-L$gcc" "-L$lib/lib/pic")
    tail=("$gcc/crtend.o" "$gcc/crtn.o")
else
    flags+=("-specs=$nx/switch.specs")
    tail=()
fi
"$arm-gcc" "${flags[@]}" "${force[@]}" remote/check.c "${remote_objects[@]}" \
    "-L$nx/lib" -Wl,--start-group "${remote_libs[@]}" -lnx -lc -lm -lsysbase -lgcc \
    -Wl,--end-group "${tail[@]}" -o "$out.elf"
perl remote/storage.pl "$out.elf"
"$arm-nm" -u "$out.elf" > "$out.undefined"
if [[ -s "$out.undefined" ]]; then cat "$out.undefined" >&2; exit 1; fi
"$arm-nm" -g --defined-only --format=posix "$out.elf" > "$out.symbols"
for symbol in "${required[@]}"; do
    grep -q "^$symbol T " "$out.symbols" || { echo "Missing $symbol" >&2; exit 1; }
    if [[ $symbol == wg_nx_* ]]; then
        grep -q "^impl_$symbol T " "$out.symbols" || { echo "Missing guarded $symbol" >&2; exit 1; }
    fi
done
"$arm-readelf" -h "$out.elf" | grep 'Machine:.*AArch64'
"$arm-size" "$out.elf"
echo "Linked all 25 remote SDK imports with independent wg-nx and lwIP instances."
