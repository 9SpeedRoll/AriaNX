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

compile_media decoder -DARTEMIS_NVTEGRA
compile_media render
"$arm-gcc" "${cflags[@]}" "${artemis_cflags[@]}" -std=gnu11 -ffunction-sections -fdata-sections \
    "-DARTEMIS_SWITCH_RUNTIME_CLOCKS=$ARTEMIS_SWITCH_RUNTIME_CLOCKS" \
    -c telemetry.c -o "$out-telemetry.o"
media_objects+=("$out-telemetry.o")
compile_media pad "-DARTEMIS_CLEAR_RUMBLE_ON_STREAM_START=$ARTEMIS_CLEAR_RUMBLE_ON_STREAM_START"
