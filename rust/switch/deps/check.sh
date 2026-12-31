#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
if command -v cygpath >/dev/null; then
    DEVKITPRO=$(cygpath -u "$DEVKITPRO")
    if [[ -n "${ARTEMIS_ARM_BIN:-}" ]]; then ARTEMIS_ARM_BIN=$(cygpath -u "$ARTEMIS_ARM_BIN"); fi
fi
nx="$DEVKITPRO/libnx"
dk="$DEVKITPRO/devkitA64"
arm="${ARTEMIS_ARM_BIN:-$dk/bin}/aarch64-none-elf"
source deps/native.sh
echo "Built $staged/libmoonlight.a"

# Keep real transport, codec and graphics entry points alive under --gc-sections.
required=(ArtemisStartConnection LiInterruptConnection LiStopConnection LiSendExecServerCmd
          ArtemisRubylightSetup ArtemisClientWireless ArtemisHostTimingEnabled ArtemisHostPreSendUs ArtemisFecBlock
          LiGetLaunchUrlQueryParameters LiGetHostFeatureFlags LiSendKeyboardEvent2 LiSendUtf8TextEvent
          LiSendMouseMoveEvent LiSendMousePositionEvent LiSendMouseMoveAsMousePositionEvent LiSendMouseButtonEvent
          LiSendHighResScrollEvent LiSendHighResHScrollEvent LiSendTouchEvent LiSendPenEvent
          LiSendMultiControllerEvent LiSendControllerArrivalEvent LiSendControllerMotionEvent
          LiSendControllerBatteryEvent LiSendControllerTouchEvent2 artemis_input_timing artemis_input_queue_stats
          opus_multistream_decoder_create opus_multistream_decode opus_multistream_decoder_destroy
          curl_easy_perform curl_easy_setopt avcodec_find_decoder avcodec_open2 avcodec_send_packet
          avcodec_receive_frame av_hwdevice_ctx_create av_hwframe_transfer_data avformat_open_input
          swr_convert dkDeviceCreate dkQueueCreate ff_h264_nvtegra_hwaccel ff_hevc_nvtegra_hwaccel
          mbedtls_ssl_handshake mbedtls_cipher_auth_encrypt_ext)
force=()
for symbol in "${required[@]}"; do force+=("-Wl,--require-defined=$symbol"); done
out=$deps/link-test
"$arm-nm" --defined-only "$staged/libmoonlight.a" > "$out.symbols"
if grep -Eq '[[:space:]]LiStartConnection[[:space:]]*$' "$out.symbols"; then
    echo "Unexpected detached-callback LiStartConnection in the Rust archive" >&2
    exit 1
fi
flags=(-O2 -fPIE -march=armv8-a+crc+crypto -D__SWITCH__ "-I$nx/include" "${artemis_cflags[@]}")
if [[ -n "${ARTEMIS_ARM_BIN:-}" ]]; then
    gcc="$dk/lib/gcc/aarch64-none-elf/15.2.0/pic"
    lib="$dk/aarch64-none-elf"
    flags+=(-isystem "$lib/include" -nostdlib "-Wl,-T,$nx/switch.ld" -pie -Wl,--no-dynamic-linker,--gc-sections
            -Wl,-z,pack-relative-relocs "$gcc/crti.o" "$gcc/crtbegin.o" "-L$gcc" "-L$lib/lib/pic")
    tail=("$gcc/crtend.o" "$gcc/crtn.o")
else
    flags+=(-mtp=soft "-specs=$nx/switch.specs")
    tail=()
fi
"$arm-gcc" "${flags[@]}" "${force[@]}" deps/check.c "-L$nx/lib" -Wl,--start-group \
    "${artemis_libs[@]}" -lnx -lc -lm -lsysbase -lgcc -Wl,--end-group "${tail[@]}" -o "$out.elf"
"$arm-nm" -u "$out.elf" > "$out.undefined"
if [[ -s "$out.undefined" ]]; then cat "$out.undefined" >&2; exit 1; fi
"$arm-size" "$out.elf"
