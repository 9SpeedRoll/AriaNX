#!/usr/bin/env bash
# Sourced by package.sh and archive.sh before starting any SDK or network work.
switch_options() {
    local media_default=$1 flag
    shift
    if (( $# == 1 )) && [[ $1 == --probe ]]; then
        # A toolchain probe must never fetch media or VPN dependencies.
        lib=artemis_probe
        export ARTEMIS_SWITCH_TLS=0 ARTEMIS_SWITCH_MEDIA=0 ARTEMIS_SWITCH_REMOTE=0 ARTEMIS_SWITCH_TAILSCALE=0
        return 0
    elif (( $# != 0 )); then
        echo "Usage: $0 [--probe]" >&2
        return 2
    fi
    lib=artemis_client
    export ARTEMIS_SWITCH_TLS=${ARTEMIS_SWITCH_TLS-1}
    export ARTEMIS_SWITCH_MEDIA=${ARTEMIS_SWITCH_MEDIA-$media_default}
    export ARTEMIS_SWITCH_REMOTE=${ARTEMIS_SWITCH_REMOTE-0}
    export ARTEMIS_SWITCH_TAILSCALE=${ARTEMIS_SWITCH_TAILSCALE-0}
    for flag in ARTEMIS_SWITCH_TLS ARTEMIS_SWITCH_MEDIA ARTEMIS_SWITCH_REMOTE ARTEMIS_SWITCH_TAILSCALE; do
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
