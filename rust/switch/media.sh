#!/usr/bin/env bash
# Sourced only for ARTEMIS_SWITCH_MEDIA=1 in package.sh. On Horizon the stream
# crate uses the patched common archive. Cargo bundles the Audren shim itself.
source deps/native.sh

compile_media() {
    local crate=$1
    shift
    local object="$out-$crate.o"
    "$arm-gcc" "${cflags[@]}" "${artemis_cflags[@]}" -std=gnu11 -ffunction-sections -fdata-sections \
        "$@" -c "../crates/$crate/native/$crate.c" -o "$object"
    media_objects+=("$object")
}

# Wrap only the Switch media link, using the native ld or GCC driver syntax.
wrap_entries=(av_nvtegra_syncpt_wait av_nvtegra_dfs_update)
if [[ ${ARTEMIS_DISPLAY_CLOCK:-0} == 1 ]]; then
    wrap_entries+=(viOpenDisplay viCloseDisplay)
    "$arm-gcc" "${cflags[@]}" "${artemis_cflags[@]}" -std=gnu11 -ffunction-sections -fdata-sections \
        -c display-clock.c -o "$out-display-clock.o"
    media_objects+=("$out-display-clock.o")
fi
for entry in "${wrap_entries[@]}"; do
    if [[ -n "${ARTEMIS_ARM_BIN:-}" ]]; then
        media_objects+=("--wrap=$entry")
    else
        media_objects+=("-Wl,--wrap=$entry")
    fi
done
if [[ $ARTEMIS_FENCE_CHECKS == 1 ]]; then
    echo "Switch GPU ownership checks enabled"
fi
if [[ $ARTEMIS_RENDER_TRACE == 1 ]]; then
    echo "Render trace enabled. Diagnostic build only, expect hitches"
fi
compile_media decoder -DARTEMIS_NVTEGRA "-DARTEMIS_FENCE_CHECKS=$ARTEMIS_FENCE_CHECKS" "-DARTEMIS_PRIVATE_TESTS=$ARTEMIS_PRIVATE_TESTS"
compile_media render "-DARTEMIS_FENCE_CHECKS=$ARTEMIS_FENCE_CHECKS" "-DARTEMIS_RENDER_TRACE=$ARTEMIS_RENDER_TRACE"
"$arm-gcc" "${cflags[@]}" "${artemis_cflags[@]}" -std=gnu11 -ffunction-sections -fdata-sections \
    "-DARTEMIS_SWITCH_RUNTIME_CLOCKS=$ARTEMIS_SWITCH_RUNTIME_CLOCKS" \
    -c telemetry.c -o "$out-telemetry.o"
media_objects+=("$out-telemetry.o")
compile_media pad "-DARTEMIS_CLEAR_RUMBLE_ON_STREAM_START=$ARTEMIS_CLEAR_RUMBLE_ON_STREAM_START"
