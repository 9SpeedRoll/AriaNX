#!/usr/bin/env bash
# External NX sysmodules own all VPN connections in this build.
set -euo pipefail
cd "$(dirname "$0")"
export ARTEMIS_SWITCH_REMOTE=0 ARTEMIS_SWITCH_TAILSCALE=0 ARTEMIS_SWITCH_MEDIA=1 ARTEMIS_SWITCH_TLS=1
bash package.sh
symbols=build/AriaNX-Rust.symbols
grep -Eq ' [Tt] artemis_nbx_query$' "$symbols"
grep -Eq ' [Tt] artemis_adaptive_buffer$' "$symbols"
if grep -Eq 'artemis_tsnx.*RustProvider| [Tt] (netbird_set_direct_udp|netbird_internal_wg_init|wg_init|lwip_init)$' "$symbols"; then
    echo "Unexpected built-in VPN engine in external-only client" >&2
    exit 1
fi
cp build/AriaNX-Rust.nro build/AriaNX-Rust-External.nro
