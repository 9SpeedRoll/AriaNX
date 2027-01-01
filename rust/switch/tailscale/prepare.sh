#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")"
rev=2232e23614ffb8e244d01d559a0c640d2ce975c2
repo=${TSNX_GIT:-target/upstream.git}
# Archive-only and probe builds may reuse the last full preparation. A
# manifest alone can survive a failed extraction or an engine.patch update.
stamp=target/tsnx/.artemis-prepared
key=$(sha256sum prepare.sh engine.patch | sha256sum | cut -d' ' -f1)
if [[ ${1:-} == --cached && -f $stamp && -f target/tsnx/Cargo.toml &&
      -f target/tsnx/crates/tsnx-core/Cargo.toml && $(<"$stamp") == "$key" ]]; then
    exit 0
fi
mkdir -p target
if [[ ! -d $repo ]]; then git init -q --bare "$repo"; fi
if ! git -C "$repo" cat-file -e "$rev^{commit}" 2>/dev/null; then
    git -C "$repo" fetch --no-tags --depth=1 https://github.com/UnderwaterOverground/tailscale-nx.git "$rev"
fi
mkdir -p target/tsnx
: >"$stamp"
git -c core.autocrlf=false -C "$repo" archive "$rev" Cargo.toml Cargo.lock crates/LICENSE LICENSE THIRD_PARTY_NOTICES.md crates/tsnx-core third_party/tailscale-rs third_party/smoltcp native/driver/tsnx_ssl.c native/driver/tsnx_ssl.h native/driver/tsnx_ssl_roots.inc | tar -xf - -C target/tsnx
git -c core.autocrlf=false apply --directory=target/tsnx engine.patch
# Nested workspace patches are ignored when the app is the Cargo root.
sed -i 's|^smoltcp = { version = "0.14",|smoltcp = { path = "third_party/smoltcp",|' target/tsnx/Cargo.toml
grep -q '^smoltcp = { path = "third_party/smoltcp", ' target/tsnx/Cargo.toml
# Keep Cargo's path dependency discovery inside each vendored workspace.
sed -i '/^\[package\]$/a workspace = "../.."' target/tsnx/crates/tsnx-core/Cargo.toml
sed -i '/^\[features\]$/a artemis-fixtures = []' target/tsnx/crates/tsnx-core/Cargo.toml
sed -i '/^\[dependencies\]$/a zeroize = { version = "1", default-features = false, features = ["alloc"] }' target/tsnx/crates/tsnx-core/Cargo.toml
sed -i '/^\[package\]$/a workspace = ".."' target/tsnx/third_party/tailscale-rs/*/Cargo.toml
echo "$key" >"$stamp"
