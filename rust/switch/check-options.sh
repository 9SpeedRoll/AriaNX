#!/usr/bin/env bash
# Offline option smoke test, no SDK or Cargo required.
set -euo pipefail
cd "$(dirname "$0")"
source ./options.sh

check() (
    local expect=$1 status=0
    shift
    switch_options "$@" 2>/dev/null || status=$?
    if [[ $status != "$expect" ]]; then
        echo "Unexpected result $status, expected $expect for $* ($ARTEMIS_SWITCH_TLS$ARTEMIS_SWITCH_MEDIA$ARTEMIS_SWITCH_REMOTE$ARTEMIS_SWITCH_TAILSCALE)" >&2
        exit 1
    fi
)

unset ARTEMIS_SWITCH_TLS ARTEMIS_SWITCH_MEDIA ARTEMIS_SWITCH_REMOTE ARTEMIS_SWITCH_TAILSCALE
unset ARTEMIS_GPU_OVERLAP ARTEMIS_ADAPTIVE_RESERVE ARTEMIS_QUEUED_PREP
unset ARTEMIS_EARLY_POST_FENCE ARTEMIS_FENCE_CHECKS ARTEMIS_RENDER_TRACE
(
    switch_options 1
    [[ $ARTEMIS_GPU_OVERLAP$ARTEMIS_ADAPTIVE_RESERVE == 11 ]]
    (
        ARTEMIS_GPU_OVERLAP=0
        switch_options 1
        [[ $ARTEMIS_GPU_OVERLAP$ARTEMIS_ADAPTIVE_RESERVE == 01 ]]
    )
    ARTEMIS_GPU_OVERLAP=1 ARTEMIS_ADAPTIVE_RESERVE=1 check 0 1
    [[ $ARTEMIS_QUEUED_PREP == 0 ]]
    [[ $ARTEMIS_EARLY_POST_FENCE == 1 && $ARTEMIS_FENCE_CHECKS == 0 && $ARTEMIS_RENDER_TRACE == 0 ]]
    ARTEMIS_EARLY_POST_FENCE=0 check 0 1
    ARTEMIS_EARLY_POST_FENCE=invalid check 2 1
    ARTEMIS_FENCE_CHECKS=1 check 0 1
    ARTEMIS_FENCE_CHECKS=invalid check 2 1
    ARTEMIS_RENDER_TRACE=1 check 0 1
    ARTEMIS_RENDER_TRACE=invalid check 2 1
    ARTEMIS_QUEUED_PREP=1 check 0 1
    ARTEMIS_QUEUED_PREP=invalid check 2 1
    ARTEMIS_GPU_OVERLAP=2 check 2 1
    ARTEMIS_ADAPTIVE_RESERVE=off check 2 1
)
unset ARTEMIS_END_STREAM_ON_FOCUS_LOSS ARTEMIS_SWITCH_RUNTIME_CLOCKS ARTEMIS_CLEAR_RUMBLE_ON_STREAM_START
(
    switch_options 1
    [[ $ARTEMIS_END_STREAM_ON_FOCUS_LOSS$ARTEMIS_SWITCH_RUNTIME_CLOCKS$ARTEMIS_CLEAR_RUMBLE_ON_STREAM_START == 111 ]]
    for policy in ARTEMIS_END_STREAM_ON_FOCUS_LOSS ARTEMIS_SWITCH_RUNTIME_CLOCKS ARTEMIS_CLEAR_RUMBLE_ON_STREAM_START; do
        printf -v "$policy" '%s' off
        check 2 1
        printf -v "$policy" '%s' 0
        switch_options 1
        [[ ${!policy} == 0 ]]
    done
    [[ $ARTEMIS_END_STREAM_ON_FOCUS_LOSS$ARTEMIS_SWITCH_RUNTIME_CLOCKS$ARTEMIS_CLEAR_RUMBLE_ON_STREAM_START == 000 ]]
    switch_options 1 --probe
    [[ $ARTEMIS_END_STREAM_ON_FOCUS_LOSS$ARTEMIS_SWITCH_RUNTIME_CLOCKS$ARTEMIS_CLEAR_RUMBLE_ON_STREAM_START == 111 ]]
)
for default in 0 1; do
    (
        switch_options "$default"
        [[ $lib == artemis_client && $ARTEMIS_SWITCH_MEDIA == "$default" &&
           $ARTEMIS_SWITCH_TLS == 1 && $ARTEMIS_SWITCH_REMOTE == 0 && $ARTEMIS_SWITCH_TAILSCALE == 0 ]]
    )
done
for ARTEMIS_SWITCH_TLS in 0 1; do
    for ARTEMIS_SWITCH_MEDIA in 0 1; do
        for ARTEMIS_SWITCH_REMOTE in 0 1; do
            for ARTEMIS_SWITCH_TAILSCALE in 0 1; do
                case "$ARTEMIS_SWITCH_TLS$ARTEMIS_SWITCH_MEDIA$ARTEMIS_SWITCH_REMOTE$ARTEMIS_SWITCH_TAILSCALE" in
                    0000|1000|1001|1100|1101|1110|1111) check 0 1 ;;
                    *) check 2 1 ;;
                esac
            done
        done
    done
done
check 2 1 --probe extra
check 2 1 --unknown
ARTEMIS_SWITCH_MEDIA='' check 2 1
ARTEMIS_SWITCH_TLS=on check 2 1
ARTEMIS_SWITCH_REMOTE=2 check 2 1
ARTEMIS_SWITCH_TAILSCALE=true check 2 1
switch_options 1 --probe
[[ $lib == artemis_probe && $ARTEMIS_SWITCH_TLS$ARTEMIS_SWITCH_MEDIA$ARTEMIS_SWITCH_REMOTE$ARTEMIS_SWITCH_TAILSCALE == 0000 ]]
echo "Verified Switch defaults, 16 feature combinations, three runtime policies, invalid flags and isolated probe"
