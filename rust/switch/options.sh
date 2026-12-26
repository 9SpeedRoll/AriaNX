#!/usr/bin/env bash
# Sourced by package.sh and archive.sh before starting any SDK or network work.
switch_options() {
    local media_default=$1 flag
    shift
    if (( $# == 1 )) && [[ $1 == --probe ]]; then
        # A toolchain probe must never fetch media or VPN dependencies.
        lib=artemis_probe
        export ARTEMIS_SWITCH_TLS=0 ARTEMIS_SWITCH_MEDIA=0 ARTEMIS_SWITCH_REMOTE=0 ARTEMIS_SWITCH_TAILSCALE=0
        # Ignore client policy overrides for the isolated toolchain probe.
        export ARTEMIS_END_STREAM_ON_FOCUS_LOSS=1 ARTEMIS_SWITCH_RUNTIME_CLOCKS=1 ARTEMIS_CLEAR_RUMBLE_ON_STREAM_START=1
        return 0
    elif (( $# != 0 )); then
        echo "Usage: $0 [--probe]" >&2
        return 2
    fi
    lib=artemis_client
    export ARTEMIS_SWITCH_TLS=${ARTEMIS_SWITCH_TLS-1}
    export ARTEMIS_SWITCH_MEDIA=${ARTEMIS_SWITCH_MEDIA-$media_default}
    export ARTEMIS_GPU_OVERLAP=${ARTEMIS_GPU_OVERLAP-1}
    export ARTEMIS_EARLY_POST_FENCE=${ARTEMIS_EARLY_POST_FENCE-1}
    export ARTEMIS_FENCE_CHECKS=${ARTEMIS_FENCE_CHECKS-0}
    export ARTEMIS_QUEUED_PREP=${ARTEMIS_QUEUED_PREP-0}
    export ARTEMIS_ADAPTIVE_RESERVE=${ARTEMIS_ADAPTIVE_RESERVE-1}
    export ARTEMIS_SWITCH_REMOTE=${ARTEMIS_SWITCH_REMOTE-0}
    export ARTEMIS_SWITCH_TAILSCALE=${ARTEMIS_SWITCH_TAILSCALE-0}
    # Match the fork's three Switch CMake policy defaults.
    export ARTEMIS_END_STREAM_ON_FOCUS_LOSS=${ARTEMIS_END_STREAM_ON_FOCUS_LOSS-1}
    export ARTEMIS_SWITCH_RUNTIME_CLOCKS=${ARTEMIS_SWITCH_RUNTIME_CLOCKS-1}
    export ARTEMIS_CLEAR_RUMBLE_ON_STREAM_START=${ARTEMIS_CLEAR_RUMBLE_ON_STREAM_START-1}
    for flag in ARTEMIS_SWITCH_TLS ARTEMIS_SWITCH_MEDIA ARTEMIS_SWITCH_REMOTE ARTEMIS_SWITCH_TAILSCALE \
        ARTEMIS_GPU_OVERLAP ARTEMIS_EARLY_POST_FENCE ARTEMIS_FENCE_CHECKS ARTEMIS_QUEUED_PREP ARTEMIS_ADAPTIVE_RESERVE \
        ARTEMIS_END_STREAM_ON_FOCUS_LOSS ARTEMIS_SWITCH_RUNTIME_CLOCKS ARTEMIS_CLEAR_RUMBLE_ON_STREAM_START; do
        if [[ ${!flag} != 0 && ${!flag} != 1 ]]; then
            echo "$flag must be 0 or 1" >&2
            return 2
        fi
    done
    if [[ $ARTEMIS_SWITCH_REMOTE == 1 && $ARTEMIS_SWITCH_MEDIA != 1 ]]; then
        echo "WireGuard and NetBird playback require ARTEMIS_SWITCH_MEDIA=1" >&2
        return 2
    fi
    if [[ $ARTEMIS_SWITCH_TLS == 0 && ( $ARTEMIS_SWITCH_MEDIA == 1 || $ARTEMIS_SWITCH_TAILSCALE == 1 ) ]]; then
        echo "Streaming and Tailscale require ARTEMIS_SWITCH_TLS=1" >&2
        return 2
    fi
}
