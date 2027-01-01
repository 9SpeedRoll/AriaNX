#!/usr/bin/env bash
# Build a separate Rust NRO. Keep the existing release artifact intact.
set -euo pipefail
cd "$(dirname "$0")"
source ./options.sh
package_options "$@"
version=$(tr -d '\r\n' < ../VERSION)
name=AriaNX
title="AriaNX"
icon=../../resources/img/moonlight_icon.jpg
if [[ $lib == artemis_probe ]]; then
    name=AriaNX-Probe
    title="AriaNX Probe"
    icon=assets/arianx-rust-probe.jpg
fi
: "${DEVKITPRO:?Set DEVKITPRO to your devkitPro root}"
if command -v cygpath >/dev/null; then
    DEVKITPRO=$(cygpath -u "$DEVKITPRO")
    if [[ -n "${ARTEMIS_ARM_BIN:-}" ]]; then ARTEMIS_ARM_BIN=$(cygpath -u "$ARTEMIS_ARM_BIN"); fi
fi
nx="$DEVKITPRO/libnx"
dk="$DEVKITPRO/devkitA64"
arm="${ARTEMIS_ARM_BIN:-$dk/bin}/aarch64-none-elf"
tools="$DEVKITPRO/tools/bin"
archive="build/target/aarch64-nintendo-switch-newlib/$archive_profile/lib$lib.a"
out="build/$name"
mkdir -p build
cflags=(-O2 -Wall -Wextra -Werror -fPIE -march=armv8-a+crc+crypto -D__SWITCH__ "-I$nx/include")
if [[ -n "${ARTEMIS_ARM_BIN:-}" ]]; then
    # Use the SDK's PIC objects and headers, never the compiler's bare-metal libc.
    libdir="$dk/aarch64-none-elf"
    gcc="$dk/lib/gcc/aarch64-none-elf/15.2.0/pic"
    cflags+=(-isystem "$libdir/include")
else
    cflags+=(-mtp=soft)
fi
# Reject mismatched newlib definitions before building the client.
perl abi.pl | "$arm-gcc" "${cflags[@]}" -x c -c - -o build/abi.o
"$arm-objcopy" -O binary -j .artemis_abi build/abi.o build/abi.bin
media_objects=()
artemis_libs=()
main_flags=()
if [[ $lib == artemis_client ]]; then
    main_flags+=(-DARTEMIS_CLIENT)
    if [[ ${ARTEMIS_SWITCH_USB_PROBE:-0} == 1 ]]; then
        check_private_usb_version "$version"
        main_flags+=(-DARTEMIS_USB_PROBE)
        usb_parts=(link probe sendmmsg)
        usb_pid=1
        if [[ ${ARTEMIS_SWITCH_USB_BULK:-0} == 1 ]]; then
            usb_parts=(bulk sendmmsg)
            usb_pid=2
        fi
        for part in "${usb_parts[@]}"; do
            "$arm-gcc" "${cflags[@]}" -DARTEMIS_CLIENT -DPROBE_VID=0x1209 "-DPROBE_PID=$usb_pid" \
                -c "usb-display/$part.c" -o "$out-usb-$part.o"
            media_objects+=("$out-usb-$part.o")
        done
    fi
    "$arm-gcc" "${cflags[@]}" -c preferences.c -o "$out-preferences.o"
    media_objects+=("$out-preferences.o")
    "$arm-gcc" "${cflags[@]}" -c rawmouse.c -o "$out-rawmouse.o"
    media_objects+=("$out-rawmouse.o")
fi
# Stage the patched connection before Cargo checks for Apollo command support.
if [[ $ARTEMIS_SWITCH_MEDIA == 1 ]]; then
    source media.sh
fi
[[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[a-zA-Z0-9.-]+)?$ ]] || { echo "Invalid app version" >&2; exit 1; }
export ARTEMIS_VERSION="$version"
# The launcher has 15 printable bytes. Keep the sequence visible there and
# retain the full channel base in About and the update checker.
launcher_version=$version
if [[ $version =~ ^([0-9]+\.[0-9]+\.[0-9]+)-(alpha|beta)\.([0-9]+)\.test\.([1-9][0-9]*)$ ]]; then
    channel=${BASH_REMATCH[2]:0:1}
    launcher_version="${BASH_REMATCH[1]}-${channel}${BASH_REMATCH[3]}.test${BASH_REMATCH[4]}"
    if (( ${#launcher_version} > 15 )); then
        launcher_version=${launcher_version/.test/test}
    fi
fi
if (( ${#launcher_version} > 15 )); then
    echo "Version too long for the Switch launcher: $launcher_version" >&2
    exit 1
fi
if [[ $ARTEMIS_SWITCH_TAILSCALE == 1 ]]; then
    source tailscale/native.sh
fi
ARTEMIS_CHECK_ABI=1 bash archive.sh "$@"
if [[ $ARTEMIS_SWITCH_MEDIA == 1 &&
      ( $ARTEMIS_SWITCH_REMOTE == 1 || $ARTEMIS_SWITCH_TAILSCALE == 1 ) ]]; then
    source remote/combine.sh
fi
"$arm-gcc" "${cflags[@]}" "-DARTEMIS_END_STREAM_ON_FOCUS_LOSS=$ARTEMIS_END_STREAM_ON_FOCUS_LOSS" \
    "${main_flags[@]}" -c main.c -o "$out.o"

link_program() {
    local program=$1
    shift
    if [[ -n "${ARTEMIS_ARM_BIN:-}" ]]; then
        "$arm-ld" -T "$nx/switch.ld" -pie --no-dynamic-linker --gc-sections -z text -z now \
            -z pack-relative-relocs --build-id=sha1 --spare-dynamic-tags=0 --require-defined=main \
            "$gcc/crti.o" "$gcc/crtbegin.o" "$program.o" "$@" \
            --start-group "$archive" "${artemis_libs[@]}" \
            "-L$nx/lib" "-L$libdir/lib/pic" "-L$gcc" -lnx -lc -lm -lsysbase -lgcc \
            --end-group "$gcc/crtend.o" "$gcc/crtn.o" -o "$program.elf"
    else
        "$arm-gcc" "${cflags[@]}" "-specs=$nx/switch.specs" "$program.o" "$@" \
            -Wl,--start-group "$archive" "${artemis_libs[@]}" "-L$nx/lib" -lnx -lm -Wl,--end-group -o "$program.elf"
    fi
}

if [[ $lib == artemis_client ]]; then
    # Link the same Rust archive with a narrow entry point. No streaming
    # library, renderer or network service is needed to queue the next NRO.
    "$arm-gcc" "${cflags[@]}" -DARTEMIS_RELAY -c main.c -o build/relay.o
    link_program build/relay
    "$arm-nm" --defined-only build/relay.elf > build/relay.symbols
    for entry in aria_relay envSetNextLoad; do
        grep -Eq "[[:space:]]${entry}[[:space:]]*$" build/relay.symbols || exit 1
    done
    "$tools/elf2nro" build/relay.elf build/relay.nro
    test "$(wc -c < build/relay.nro)" -le 1048576
    "$arm-gcc" "${cflags[@]}" -c relay.S -o build/relay-data.o
    media_objects+=(build/relay-data.o)
fi
link_program "$out" "${media_objects[@]}"

undefined=$("$arm-nm" -u "$out.elf")
if [[ -n "$undefined" ]]; then echo "Unresolved ELF symbols: $undefined" >&2; exit 1; fi
"$arm-nm" --defined-only "$out.elf" > "$out.symbols"
if [[ $lib == artemis_client ]]; then
    perl check-tls-keys.pl "$out.symbols"
fi
# Cargo and native archives are shared between build variants. Reject stale
# optional code in the final link, including after a richer previous build.
check_feature() {
    local name=$1 expected=$2 pattern=$3 actual=0
    if grep -Eq "$pattern" "$out.symbols"; then actual=1; fi
    if [[ $actual != "$expected" ]]; then
        echo "Linked $name=$actual, expected $expected" >&2
        return 1
    fi
}
check_feature TLS "$ARTEMIS_SWITCH_TLS" ' [Tt] .*rustls'
check_feature media "$ARTEMIS_SWITCH_MEDIA" ' [Tt] ArtemisStartConnection[[:space:]]*$'
check_feature WireGuard "$ARTEMIS_SWITCH_REMOTE" ' [Tt] wg_init[[:space:]]*$'
check_feature NetBird "$ARTEMIS_SWITCH_REMOTE" ' [Tt] netbird_set_direct_udp[[:space:]]*$'
check_feature Tailscale "$ARTEMIS_SWITCH_TAILSCALE" ' [Tt] tsnx_ssl_handshake[[:space:]]*$'
if [[ $ARTEMIS_SWITCH_MEDIA == 1 ]]; then
    for entry in ArtemisInitializeInputStream LiSendExecServerCmd ar_audio_open opus_multistream_decoder_create \
        ar_video_present_nvtegra dkQueuePresentImage ff_h264_nvtegra_hwaccel artemis_pad_open \
        __wrap_av_nvtegra_syncpt_wait __wrap_av_nvtegra_dfs_update; do
        grep -Eq "[[:space:]]${entry}[[:space:]]*$" "$out.symbols" || {
            echo "Missing playback symbol $entry" >&2
            exit 1
        }
    done
    if [[ $ARTEMIS_SWITCH_REMOTE == 1 || $ARTEMIS_SWITCH_TAILSCALE == 1 ]]; then
        verify_remote_symbols "$out.symbols"
    fi
fi
if [[ $ARTEMIS_SWITCH_TAILSCALE == 1 ]]; then
    grep -Eq 'artemis_tsnx.*RustProvider' "$out.symbols" || {
        echo "Missing Tailscale provider or TLS implementation" >&2
        exit 1
    }
fi

"$tools/nacptool" --create "$title" 9SpeedRoll "$launcher_version" "$out.nacp"
# Never replace a completed local build with a partial or invalid package.
temp=$(mktemp -d "build/$name-XXXXXXXX")
"$tools/elf2nro" "$out.elf" "$temp/$name.nro" "--icon=$icon" "--nacp=$out.nacp"
test "$(dd if="$temp/$name.nro" bs=1 skip=16 count=4 2>/dev/null)" = NRO0
mv -f "$temp/$name.nro" "$out.nro"
rmdir "$temp"
echo "Built $PWD/$out.nro"
