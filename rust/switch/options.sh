#!/usr/bin/env bash
renderer_restart_version() {
    [[ $1 =~ ^[0-9]+\.[0-9]+\.[0-9]+-[a-zA-Z0-9.-]+\.test\.[1-9][0-9]*$ ]]
}

# Sourced by package.sh and archive.sh before starting any SDK or network work.
check_private_usb_version() {
    # Shared pid.codes IDs are non-unique. Never distribute devices using them.
    # In-house builds must opt in again for each version. NCM stays local.
    local version=$1
    if [[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+-(alpha|beta)\.[0-9]+\.test\.[0-9]+$ ]]; then
        return 0
    fi
    if [[ ${ARTEMIS_SWITCH_USB_BULK:-0} == 1 &&
          $version =~ ^[0-9]+\.[0-9]+\.[0-9]+-alpha\.[0-9]+$ &&
          ${ARTEMIS_SWITCH_USB_PRIVATE_ALPHA:-} == "$version" ]]; then
        echo "Private Aria Link alpha only ($version). USB 1209:0002 is a shared test ID." >&2
        return 0
    fi
    if [[ ${ARTEMIS_SWITCH_USB_BULK:-0} == 1 &&
          $version =~ ^[0-9]+\.[0-9]+\.[0-9]+(-beta\.[0-9]+)?$ &&
          ${ARTEMIS_SWITCH_USB_PRIVATE_VERSION:-} == "$version" ]]; then
        echo "Private Aria Link build only ($version). USB 1209:0002 is a shared test ID." >&2
        return 0
    fi
    echo "USB test IDs require a local numbered alpha or beta test version, or explicit private bulk opt-in matching rust/VERSION (ARTEMIS_SWITCH_USB_PRIVATE_VERSION for releases and numbered betas, ARTEMIS_SWITCH_USB_PRIVATE_ALPHA for alphas)" >&2
    return 1
}

# Never let an interactive shell's iteration settings leak into a package.
package_options() {
    export ARTEMIS_SWITCH_ITERATE=0 CARGO_PROFILE_RELEASE_OPT_LEVEL=3
    switch_options 1 "$@"
}

switch_options() {
    local media_default=$1 flag
    archive_profile=release
    shift
    if (( $# == 1 )) && [[ $1 == --probe ]]; then
        # A toolchain probe must never fetch media or VPN dependencies.
        lib=artemis_probe
        export ARTEMIS_DISPLAY_CLOCK=0
        export ARTEMIS_SWITCH_TLS=0 ARTEMIS_SWITCH_MEDIA=0 ARTEMIS_SWITCH_REMOTE=0 ARTEMIS_SWITCH_TAILSCALE=0
        # Ignore client policy overrides for the isolated toolchain probe.
        export ARTEMIS_END_STREAM_ON_FOCUS_LOSS=1 ARTEMIS_SWITCH_RUNTIME_CLOCKS=1 ARTEMIS_CLEAR_RUMBLE_ON_STREAM_START=1
        return 0
    elif (( $# != 0 )); then
        echo "Usage: $0 [--probe]" >&2
        return 2
    fi
    lib=artemis_client
    case ${ARTEMIS_SWITCH_ITERATE:-0} in
        0) ;;
        1) archive_profile=iterate ;;
        *) echo "ARTEMIS_SWITCH_ITERATE must be 0 or 1" >&2; return 2 ;;
    esac
    export ARTEMIS_SWITCH_TLS=${ARTEMIS_SWITCH_TLS-1}
    export ARTEMIS_SWITCH_MEDIA=${ARTEMIS_SWITCH_MEDIA-$media_default}
    # Resolve once for native VI wrappers and the Rust archive. The in-place
    # experiment retains its opt-in clock, independent of the runtime toggle.
    local clock_default=$ARTEMIS_SWITCH_MEDIA
    if [[ ${ARTEMIS_IN_PLACE:-0} == 1 ]]; then clock_default=0; fi
    export ARTEMIS_DISPLAY_CLOCK=${ARTEMIS_DISPLAY_CLOCK-$clock_default}
    # Ordinary launches animate on the browser window. The private test
    # picker and silent rotation capture are separate, build-time opt-ins.
    export ARTEMIS_STREAM_STARTUP=${ARTEMIS_STREAM_STARTUP-1}
    export ARTEMIS_PRIVATE_TESTS=${ARTEMIS_PRIVATE_TESTS-0}
    export ARTEMIS_DISPLAY_SWEEP=${ARTEMIS_DISPLAY_SWEEP-0}
    export ARTEMIS_ROTATION_TRIAL=${ARTEMIS_ROTATION_TRIAL-0}
    export ARTEMIS_GPU_OVERLAP=${ARTEMIS_GPU_OVERLAP-1}
    export ARTEMIS_EARLY_POST_FENCE=${ARTEMIS_EARLY_POST_FENCE-1}
    export ARTEMIS_FENCE_CHECKS=${ARTEMIS_FENCE_CHECKS-0}
    export ARTEMIS_RENDER_TRACE=${ARTEMIS_RENDER_TRACE-0}
    export ARTEMIS_QUEUED_PREP=${ARTEMIS_QUEUED_PREP-0}
    export ARTEMIS_ADAPTIVE_RESERVE=${ARTEMIS_ADAPTIVE_RESERVE-1}
    export ARTEMIS_SWITCH_REMOTE=${ARTEMIS_SWITCH_REMOTE-0}
    export ARTEMIS_SWITCH_TAILSCALE=${ARTEMIS_SWITCH_TAILSCALE-0}
    # Match the fork's three Switch CMake policy defaults.
    export ARTEMIS_END_STREAM_ON_FOCUS_LOSS=${ARTEMIS_END_STREAM_ON_FOCUS_LOSS-1}
    export ARTEMIS_SWITCH_RUNTIME_CLOCKS=${ARTEMIS_SWITCH_RUNTIME_CLOCKS-1}
    export ARTEMIS_CLEAR_RUMBLE_ON_STREAM_START=${ARTEMIS_CLEAR_RUMBLE_ON_STREAM_START-1}
    for flag in ARTEMIS_SWITCH_TLS ARTEMIS_SWITCH_MEDIA ARTEMIS_SWITCH_REMOTE ARTEMIS_SWITCH_TAILSCALE \
        ARTEMIS_DISPLAY_CLOCK ARTEMIS_STREAM_STARTUP ARTEMIS_PRIVATE_TESTS ARTEMIS_DISPLAY_SWEEP ARTEMIS_ROTATION_TRIAL \
        ARTEMIS_GPU_OVERLAP ARTEMIS_EARLY_POST_FENCE ARTEMIS_FENCE_CHECKS ARTEMIS_RENDER_TRACE ARTEMIS_QUEUED_PREP ARTEMIS_ADAPTIVE_RESERVE \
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
