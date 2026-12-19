#!/usr/bin/env bash
# Link the Rust client into its own console NRO. Keep the existing release artifact intact.
set -euo pipefail
cd "$(dirname "$0")"
: "${DEVKITPRO:?Set DEVKITPRO to your devkitPro root}"
if command -v cygpath >/dev/null; then
    DEVKITPRO=$(cygpath -u "$DEVKITPRO")
    if [[ -n "${ARTEMIS_ARM_BIN:-}" ]]; then ARTEMIS_ARM_BIN=$(cygpath -u "$ARTEMIS_ARM_BIN"); fi
fi
nx="$DEVKITPRO/libnx"
dk="$DEVKITPRO/devkitA64"
arm="${ARTEMIS_ARM_BIN:-$dk/bin}/aarch64-none-elf"
tools="$DEVKITPRO/tools/bin"
case "$*" in
    "") lib=artemis_client; name=Artemis-Switch ;;
    --probe) lib=artemis_probe; name=Artemis-Probe ;;
    *) echo "Usage: $0 [--probe]" >&2; exit 2 ;;
esac
archive="build/target/aarch64-nintendo-switch-newlib/release/lib$lib.a"
out="build/$name"
cflags=(-O2 -Wall -Wextra -Werror -fPIE -march=armv8-a+crc+crypto -D__SWITCH__ "-I$nx/include")
if [[ -n "${ARTEMIS_ARM_BIN:-}" ]]; then
    # Use the SDK's PIC objects and headers, never the compiler's bare-metal libc.
    libdir="$dk/aarch64-none-elf"
    gcc="$dk/lib/gcc/aarch64-none-elf/15.2.0/pic"
    cflags+=(-isystem "$libdir/include")
else
    cflags+=(-mtp=soft)
fi
media_objects=()
artemis_libs=()
# Stage the patched connection before Cargo checks for Apollo command support.
if [[ ${ARTEMIS_SWITCH_MEDIA:-0} == 1 && $lib == artemis_client ]]; then
    source media.sh
fi
bash archive.sh "$@"
"$arm-gcc" "${cflags[@]}" -c main.c -o "$out.o"

if [[ -n "${ARTEMIS_ARM_BIN:-}" ]]; then
    "$arm-ld" -T "$nx/switch.ld" -pie --no-dynamic-linker --gc-sections -z text -z now \
        -z pack-relative-relocs --build-id=sha1 --spare-dynamic-tags=0 --require-defined=main \
        "$gcc/crti.o" "$gcc/crtbegin.o" "$out.o" "${media_objects[@]}" \
        --start-group "$archive" "${artemis_libs[@]}" \
        "-L$nx/lib" "-L$libdir/lib/pic" "-L$gcc" -lnx -lc -lm -lsysbase -lgcc \
        --end-group "$gcc/crtend.o" "$gcc/crtn.o" -o "$out.elf"
else
    "$arm-gcc" "${cflags[@]}" "-specs=$nx/switch.specs" "$out.o" "${media_objects[@]}" \
        -Wl,--start-group "$archive" "${artemis_libs[@]}" "-L$nx/lib" -lnx -Wl,--end-group -o "$out.elf"
fi

undefined=$("$arm-nm" -u "$out.elf")
if [[ -n "$undefined" ]]; then echo "Unresolved ELF symbols: $undefined" >&2; exit 1; fi

version=$(sed -nE 's/^set\(VERSION_(MAJOR|MINOR|ALTER) "([0-9]+)"\).*/\2/p' ../../CMakeLists.txt | paste -sd . -)
[[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || { echo "Invalid app version" >&2; exit 1; }
"$tools/nacptool" --create "$name" 9SpeedRoll "$version" "$out.nacp"
"$tools/elf2nro" "$out.elf" "$out.nro" --icon=../../resources/img/moonlight_icon.jpg "--nacp=$out.nacp"
test "$(dd if="$out.nro" bs=1 skip=16 count=4 2>/dev/null)" = NRO0
echo "Built $PWD/$out.nro"
