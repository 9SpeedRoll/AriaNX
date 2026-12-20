# Sourced by archive.sh and the standalone Tailscale probe.
nightly=nightly-2026-10-26
revision=ff30ca80c01dcaed260f4284a8157c63352dae9f
abi_patch="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/newlib.patch"
abi_key=$(tr -d '\r' < "$abi_patch" | sha256sum)
std_cache="$nightly-${revision:0:16}-${abi_key:0:16}"
