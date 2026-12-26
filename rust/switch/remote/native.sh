#!/usr/bin/env bash
# Source from rust/switch after selecting DEVKITPRO, nx, dk and arm.
# The caller links remote_objects before any archives, remote_libs inside
# its linker group before libnx/newlib. Keep all build state local.
remote_dir="$PWD/remote"
remote_cache="$remote_dir/build"
mkdir -p "$remote_cache"
remote_path() {
    if command -v cygpath >/dev/null; then cygpath -u "$1"; else printf '%s\n' "$1"; fi
}
remote_ports="$DEVKITPRO/portlibs/switch"
remote_flags=(-O2 -fPIC -ffunction-sections -fdata-sections -march=armv8-a+crc+crypto
              -mtune=cortex-a57 -DNDEBUG -D__SWITCH__ "-I$nx/include")
remote_cxx=(-std=gnu++20)
if [[ -n "${ARTEMIS_ARM_BIN:-}" ]]; then
    remote_ports="$remote_cache/ports"
    remote_hash=da5be4661c9ac4e389f9e5f939e58bff7d32bc60569fa7c14e849d5246881691
    if [[ ! -f "$remote_ports/verified-$remote_hash" ]]; then
        remote_layer=$(remote_path "${ARTEMIS_SDK_ARCHIVE:-$PWD/build/windows/sdk.tar.gz}")
        [[ "$(sha256sum "$remote_layer" | cut -d' ' -f1)" == "$remote_hash" ]] || {
            echo "Invalid devkitPro archive" >&2; return 1;
        }
        mkdir -p "$remote_ports"
        tar -xzf "$remote_layer" --strip-components=4 -C "$remote_ports" \
            opt/devkitpro/portlibs/switch/include opt/devkitpro/portlibs/switch/lib
        touch "$remote_ports/verified-$remote_hash"
    fi
    remote_inc="$dk/aarch64-none-elf/include"
    remote_flags+=(-isystem "$remote_inc")
    remote_cxx+=(-nostdinc++ -isystem "$remote_inc/c++/15.2.0"
                 -isystem "$remote_inc/c++/15.2.0/aarch64-none-elf")
else
    remote_flags+=(-mtp=soft)
fi
remote_flags+=("-I$remote_ports/include")

remote_nb=$(remote_path "${ARTEMIS_NETBIRD_SOURCE:-$PWD/../../extern/netbird-switch}")
remote_wg=$(remote_path "${ARTEMIS_WG_SOURCE:-$PWD/../../extern/wg-nx}")
remote_lwip=$(remote_path "${ARTEMIS_LWIP_SOURCE:-$remote_wg/library/lwip}")
remote_nb_rev=$(git rev-parse HEAD:extern/netbird-switch)
remote_wg_rev=$(git rev-parse HEAD:extern/wg-nx)
[[ $(git -C "$remote_nb" rev-parse "$remote_nb_rev:library/wg-nx") == "$remote_wg_rev" ]] || {
    echo "Review nested wg-nx pin before sharing source archives" >&2; return 1;
}
remote_lwip_rev=$(git -C "$remote_wg" rev-parse "$remote_wg_rev:library/lwip")
git -C "$remote_lwip" cat-file -e "$remote_lwip_rev^{commit}"

remote_key=$({
    echo "$remote_nb_rev $remote_wg_rev $remote_lwip_rev ${remote_flags[*]} ${remote_cxx[*]}"
    "$arm-gcc" --version
    sha256sum remote/{native.sh,build.sh,abi.pl,bsd-tls.h,worker-output.h,guard.cpp,timed-udp.patch} ../../cmake/NetBird*.cmake ../../patches/netbird-switch-*.patch \
        ../../lib/netbird/* ../../app/src/vpn/{wg_nx*,WireGuardConfig.*,SocketFdLock.hpp} \
        ../../app/src/remote_access/GameStreamPorts.hpp ../../app/src/utils/NetBirdFastUdp.cpp \
        ../crates/remote/src/adapters/native.rs "$nx/include/switch.h" "$remote_ports/include/mbedtls/version.h"
} | sha256sum | cut -c1-20)
remote_stage="$remote_cache/$remote_key"
if [[ ! -f "$remote_stage/ready" ]]; then
    (
        set -euo pipefail
        source remote/build.sh
    )
fi
# Recheck warm caches as well as fresh archives, including unused SDK code.
sdk_files=("$remote_stage/libnetbird.a" "$remote_stage/libwireguard.a" "$remote_stage/handle_full.o")
perl "$remote_dir/storage.pl" "${sdk_files[@]}"
# Workers may outlive a display handoff. Reject new direct console calls,
# including compiler substitutions of printf into puts or putchar.
"$arm-nm" -u "${sdk_files[@]}" | perl -ne '
    die "Worker uses the libnx console: $_" if /\bU\s+(?:console\w+|printf|vprintf|puts|putchar)\s*$/;
'
remote_objects=("$remote_stage/handle_full.o")
remote_libs=("$remote_stage/libwireguard.a" "$remote_stage/libnetbird.a"
             "-L$remote_ports/lib" -lcurl -lmbedtls -lmbedx509 -lmbedcrypto -lz -lstdc++)
