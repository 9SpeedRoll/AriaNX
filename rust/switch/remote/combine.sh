#!/usr/bin/env bash
# Source only after media.sh. Keep the direct-only build cache immutable.
if [[ $ARTEMIS_SWITCH_REMOTE == 1 ]]; then
    # With a warm media cache, deps/native.sh may not have looked up CMake.
    if command -v cygpath >/dev/null && ! command -v cmake >/dev/null; then
        remote_cmake=${CMAKE:-${cmake_exe:-}}
        if [[ -z $remote_cmake ]]; then
            remote_vs=$(printenv 'ProgramFiles(x86)' || true)
            if [[ -n $remote_vs ]]; then
                remote_vs="$(cygpath -u "$remote_vs")/Microsoft Visual Studio/Installer/vswhere.exe"
                if [[ -x $remote_vs ]]; then
                    remote_cmake=$("$remote_vs" -latest -products '*' -find \
                        'Common7/IDE/CommonExtensions/Microsoft/CMake/CMake/bin/cmake.exe' | tr -d '\r')
                fi
            fi
        fi
        if [[ -n $remote_cmake ]]; then
            export PATH="$(dirname "$(cygpath -u "$remote_cmake")"):$PATH"
        fi
    fi
    source remote/native.sh
else
    # Tailscale uses the same checked RTSP mapping, but no NetBird fast
    # path. Keep ordinary socket I/O callbacks and omit the direct mapper.
    remote_flags=("${cflags[@]}" "-I$ports/include" -DNDEBUG -ffunction-sections
                  -fdata-sections -Wno-unused-parameter)
    "$arm-gcc" "${remote_flags[@]}" -DARTEMIS_TUNNEL_PORTS -c deps/direct.c -o "$out-sockets.o"
    remote_objects=("$out-sockets.o")
    remote_libs=()
fi

remote_common="$out-remote-common.a"
[[ ${artemis_libs[0]} == "$staged/libmoonlight.a" ]] || {
    echo "Review media library ordering for remote playback" >&2
    exit 1
}
cp "${artemis_libs[0]}" "$remote_common"
"$arm-ar" t "$remote_common" > "$out-common.members"
for member in direct.o RtspConnection.o; do
    grep -Fxq "$member" "$out-common.members" || {
        echo "Expected $member in the media archive" >&2
        exit 1
    }
done
"$arm-ar" d "$remote_common" direct.o RtspConnection.o
"$arm-ar" t "$remote_common" > "$out-remote.members"
if grep -Exq 'direct\.o|RtspConnection\.o' "$out-remote.members"; then
    echo "Unexpected direct-only objects in the remote media archive" >&2
    exit 1
fi

# A missing Rust callback must never silently select the direct path.
"$arm-nm" -g --defined-only "$archive" > "$out-rust.symbols"
grep -Eq ' T artemis_main[[:space:]]*$' "$out-rust.symbols"
if ! grep -Eq ' T artemis_proxy_udp_port[[:space:]]*$' "$out-rust.symbols"; then
    echo "Missing Rust session UDP mapper" >&2
    exit 1
fi
# Only the remote copy needs the checked SETUP calls. Preserve the pinned
# media source, flags and cache for the ordinary LAN build.
perl remote/rtsp.pl "$staged/stage/RtspConnection.c" > "$out-rtsp.c"
# The SDK also ships ENet, with an incompatible address and host API.
"$arm-gcc" "-I$staged/src" "-I$staged/enet/include" "${remote_flags[@]}" \
    -std=gnu11 -DUSE_MBEDTLS -DHAS_SOCKLEN_T -DHAS_POLL \
    -DHAS_FCNTL -DHAS_INET_PTON -DHAS_INET_NTOP -DHAS_GETADDRINFO -DHAS_GETNAMEINFO \
    -DHAS_MSGHDR_FLAGS "-I$staged/nanors" \
    "-I$staged/nanors/deps" "-I$staged/nanors/deps/obl" -c "$out-rtsp.c" -o "$out-rtsp.o"
media_objects+=("${remote_objects[@]}" "$out-rtsp.o")
artemis_libs[0]="$remote_common"
artemis_libs+=("${remote_libs[@]}")

# Check the live client link after section GC. Do not force symbols into
# the NRO: a missing feature gate or a dead adapter must fail this check.
verify_remote_symbols() {
    local table=$1 symbol
    grep -Eq ' [Tt] .*rustls' "$table" || { echo "Missing Rustls in remote client" >&2; return 1; }
    grep -Eq ' [Tt] artemis_proxy_udp_port[[:space:]]*$' "$table" || {
        echo "Missing session UDP mapper" >&2; return 1;
    }
    if [[ $ARTEMIS_SWITCH_REMOTE != 1 ]]; then
        echo "Verified Tailscale-only playback symbols and checked UDP mapper"
        return 0
    fi
    perl remote/storage.pl "${table%.symbols}.elf"
    for symbol in __alloc_handle wg_init lwip_init netbird_internal_wg_init netbird_internal_lwip_init \
        netbird_set_direct_udp netbird_direct_path netbird_direct_rtt ariaTimedUdpRecv \
        artemis_fast_udp_register artemis_fast_udp_unregister artemis_fast_udp_recv artemis_fast_udp_push \
        artemis_fast_udp_enet_send artemis_fast_udp_enet_recv artemis_fast_udp_enet_wait; do
        grep -Eq " [Tt] $symbol[[:space:]]*$" "$table" || {
            echo "Missing remote playback symbol $symbol" >&2
            return 1
        }
    done
    while IFS= read -r symbol; do
        grep -Eq " [Tt] $symbol[[:space:]]*$" "$table" || {
            echo "Missing Rust SDK import $symbol" >&2
            return 1
        }
    done < <(sed -nE 's/^extern .* ([a-z0-9_]+)\(.*/\1/p' "$remote_stage/abi.h")
    echo "Verified WireGuard, NetBird, UDP callbacks and isolated lwIP instances"
}
