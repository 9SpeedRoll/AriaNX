#!/usr/bin/env bash
# Offline option smoke test, no SDK or Cargo required.
set -euo pipefail
cd "$(dirname "$0")"
source ./options.sh

(
    unset ARTEMIS_SWITCH_USB_PRIVATE_VERSION ARTEMIS_SWITCH_USB_PRIVATE_ALPHA
    check_usb() {
        local expected=$1 version=$2 actual=deny
        if check_private_usb_version "$version" 2>/dev/null; then actual=allow; fi
        if [[ $actual != "$expected" ]]; then
            echo "Expected USB $expected for $version, got $actual" >&2
            exit 1
        fi
    }
    ARTEMIS_SWITCH_USB_BULK=1
    check_usb deny 0.0.1
    check_usb deny 0.0.1-beta.2
    check_usb deny 2.0.0-alpha.27
    check_usb deny 2.0.0-beta.3
    ARTEMIS_SWITCH_USB_PRIVATE_VERSION=0.0.1
    check_usb allow 0.0.1
    check_usb deny 0.0.2
    check_usb deny 0.0.1-beta.2
    ARTEMIS_SWITCH_USB_PRIVATE_VERSION=0.0.1-beta.2
    check_usb allow 0.0.1-beta.2
    check_usb deny 0.0.1-beta.1
    check_usb deny 0.0.1
    ARTEMIS_SWITCH_USB_PRIVATE_VERSION=0.0.1-beta check_usb deny 0.0.1-beta
    ARTEMIS_SWITCH_USB_PRIVATE_VERSION=invalid check_usb deny invalid
    ARTEMIS_SWITCH_USB_PRIVATE_ALPHA=2.0.0-alpha.27
    check_usb allow 2.0.0-alpha.27
    check_usb deny 2.0.0-alpha.28
    ARTEMIS_SWITCH_USB_BULK=0
    check_usb deny 0.0.1-beta.2
    ARTEMIS_SWITCH_USB_PRIVATE_VERSION=0.0.1
    check_usb deny 0.0.1
    check_usb deny 2.0.0-alpha.27
    check_usb deny 2.0.0-beta.3
    check_usb allow 2.0.0-alpha.27.test.1
    check_usb allow 0.0.1-beta.3.test.1
)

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
unset ARTEMIS_GPU_OVERLAP ARTEMIS_ADAPTIVE_RESERVE ARTEMIS_QUEUED_PREP ARTEMIS_STREAM_STARTUP
unset ARTEMIS_PRIVATE_TESTS ARTEMIS_DISPLAY_SWEEP ARTEMIS_ROTATION_TRIAL
unset ARTEMIS_DISPLAY_CLOCK ARTEMIS_IN_PLACE
unset ARTEMIS_SWITCH_ITERATE
(
    switch_options 1
    [[ $archive_profile == release ]]
    ARTEMIS_SWITCH_ITERATE=1 switch_options 1
    [[ $archive_profile == iterate ]]
    ARTEMIS_SWITCH_ITERATE=1 switch_options 1 --probe
    [[ $archive_profile == release ]]
    export ARTEMIS_SWITCH_ITERATE=1 CARGO_PROFILE_RELEASE_OPT_LEVEL=1
    package_options
    [[ $archive_profile == release && $ARTEMIS_SWITCH_ITERATE == 0 ]]
    [[ $CARGO_PROFILE_RELEASE_OPT_LEVEL == 3 ]]
    # The nested archive process must inherit the same choice as the linker.
    bash -eu -c '[[ $ARTEMIS_SWITCH_ITERATE == 0 && $CARGO_PROFILE_RELEASE_OPT_LEVEL == 3 ]]'
)
ARTEMIS_SWITCH_ITERATE=invalid check 2 1
ARTEMIS_DISPLAY_CLOCK=invalid check 2 1
ARTEMIS_DISPLAY_CLOCK='' check 2 1
(
    export ARTEMIS_SWITCH_MEDIA=1
    switch_options 0
    [[ $ARTEMIS_DISPLAY_CLOCK == 1 ]]
    export ARTEMIS_DISPLAY_CLOCK=0
    switch_options 1
    [[ $ARTEMIS_DISPLAY_CLOCK == 0 ]]
)
(
    export ARTEMIS_IN_PLACE=1
    switch_options 1
    [[ $ARTEMIS_DISPLAY_CLOCK == 0 ]]
    export ARTEMIS_DISPLAY_CLOCK=1
    switch_options 1
    [[ $ARTEMIS_DISPLAY_CLOCK == 1 ]]
    switch_options 1 --probe
    [[ $ARTEMIS_DISPLAY_CLOCK == 0 ]]
)
renderer_restart_version 2.0.0-alpha.32.test.1
renderer_restart_version 0.0.1-beta.3.test.1
for version in 0.0.1-beta.3 2.0.0-alpha.32 2.0.0-beta.2 2.0.0 0.0.1-beta.3.test.0 2.0.0-alpha.32.test.0 2.0.0-beta.3.test.0 0.0.1-beta.3.test.1.extra 2.0.0-alpha.32.test.1.extra; do
    if renderer_restart_version "$version"; then exit 1; fi
done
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
    [[ $ARTEMIS_STREAM_STARTUP == 1 && $ARTEMIS_DISPLAY_SWEEP == 0 && $ARTEMIS_ROTATION_TRIAL == 0 ]]
    [[ $ARTEMIS_PRIVATE_TESTS == 0 ]]
    ARTEMIS_PRIVATE_TESTS=1 check 0 1
    ARTEMIS_PRIVATE_TESTS=invalid check 2 1
    ARTEMIS_PRIVATE_TESTS=1 ARTEMIS_DISPLAY_SWEEP=1 check 0 1
    ARTEMIS_STREAM_STARTUP=0 check 0 1
    ARTEMIS_DISPLAY_SWEEP=1 ARTEMIS_STREAM_STARTUP=0 check 0 1
    ARTEMIS_DISPLAY_SWEEP=1 ARTEMIS_STREAM_STARTUP=1 check 0 1
    ARTEMIS_DISPLAY_SWEEP=invalid check 2 1
    ARTEMIS_ROTATION_TRIAL=1 check 0 1
    ARTEMIS_ROTATION_TRIAL=invalid check 2 1
    ARTEMIS_STREAM_STARTUP=invalid check 2 1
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
        [[ $ARTEMIS_DISPLAY_CLOCK == "$default" ]]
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
