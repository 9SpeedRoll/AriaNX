#!/usr/bin/env bash
# Source this file from rust/switch/package.sh after selecting arm, dk and nx.
# Source before building the Rust archive to enable the patched Apollo API.
deps="$PWD/build/deps"
vendor="$PWD/../../lib/switch"
mkdir -p "$deps"
ports="$DEVKITPRO/portlibs/switch"
ports_id=installed
if [[ -n "${ARTEMIS_ARM_BIN:-}" ]]; then
    ports=$deps
    ports_id=da5be4661c9ac4e389f9e5f939e58bff7d32bc60569fa7c14e849d5246881691
    if [[ ! -f "$deps/ports-$ports_id" ]]; then
        layer="${ARTEMIS_SDK_ARCHIVE:-$PWD/build/windows/sdk.tar.gz}"
        if command -v cygpath >/dev/null; then layer=$(cygpath -u "$layer"); fi
        [[ "$(sha256sum "$layer" | cut -d' ' -f1)" = "$ports_id" ]] || { echo "Invalid Switch SDK layer" >&2; exit 1; }
        tar -xzf "$layer" --strip-components=4 -C "$deps" \
            opt/devkitpro/portlibs/switch/include opt/devkitpro/portlibs/switch/lib
        touch "$deps/ports-$ports_id"
    fi
fi
common="${ARTEMIS_COMMON_SOURCE:-$PWD/../../extern/moonlight-common-c}"
if command -v cygpath >/dev/null; then common=$(cygpath -u "$common"); fi
revision=$(git rev-parse HEAD:extern/moonlight-common-c)
if ! git -C "$common" cat-file -e "$revision^{commit}" 2>/dev/null; then
    echo "Run git submodule update --init --recursive extern/moonlight-common-c from the repository root." >&2
    exit 1
fi
patches=(../../patches/moonlight-common-c-{apollo-server-command,loopback-private,netbird-ports,input-timing,video-counts,network-trace,switch-receive-buffer}.patch)
native_patch=../../patches/moonlight-common-c-native-pipe.patch
phase_patch=../../patches/moonlight-common-c-phase.patch
stage_script="$PWD/../crates/stream/native/stage.cmake"
cache_key=$({
    echo "$revision" "$ports" "$nx" "$arm" "$ports_id"
    "$arm-gcc" --version
    sha256sum deps/receive-buffer.h deps/native.sh deps/video_loss.h deps/video_timing.h deps/network_trace.h deps/peers.c deps/direct.c "$stage_script" ../crates/stream/native/ArtemisControlStream.c ../../app/src/switch/wrapper.c "${patches[@]}" \
        deps/native-pipe.h "$native_patch" deps/phase.h deps/rubylight-{fec,timing}.h "$phase_patch" "$ports/include/mbedtls/version.h" "$nx/include/switch.h"
} | sha256sum | cut -c1-20)
staged="$deps/common-$cache_key"
artemis_cflags=("-I$staged/src" "-I$vendor/include" "-I$ports/include")
artemis_libs=("$staged/libmoonlight.a" "$vendor"/lib{curl,avformat,avcodec,avutil,swresample,dav1d}.a
              "-L$ports/lib" -lopus -lmbedtls -lmbedx509 -lmbedcrypto -lz -lzstd -lbz2 -ldeko3d)
if [[ ! -f "$staged/libmoonlight.a" ]]; then
    cmake_exe=${CMAKE:-cmake}
    if command -v cygpath >/dev/null; then
        if [[ -z "${CMAKE:-}" ]] && ! command -v cmake >/dev/null; then
            # Visual Studio Build Tools can ship CMake outside PATH.
            vsroot=$(printenv 'ProgramFiles(x86)' || true)
            if [[ -n "$vsroot" ]]; then
                vswhere="$(cygpath -u "$vsroot")/Microsoft Visual Studio/Installer/vswhere.exe"
                if [[ -x "$vswhere" ]]; then
                    cmake_exe=$("$vswhere" -latest -products '*' -find \
                        'Common7/IDE/CommonExtensions/Microsoft/CMake/CMake/bin/cmake.exe' | tr -d '\r')
                fi
            fi
        fi
        if [[ "$cmake_exe" == *:* ]]; then cmake_exe=$(cygpath -u "$cmake_exe"); fi
    fi
    command -v "$cmake_exe" >/dev/null || {
        echo "Install CMake 3.18+ or set CMAKE to the full cmake executable path." >&2
        exit 1
    }
    tmp=$(mktemp -d "$deps/stage-XXXXXXXX")
    # Extract pristine files at the fork's pins, including nested Git links.
    git -c core.autocrlf=false -C "$common" archive "$revision" src | tar -x -C "$tmp"
    for child in enet nanors; do
        commit=$(git -C "$common" rev-parse "$revision:$child")
        mkdir "$tmp/$child"
        git -c core.autocrlf=false -C "$common/$child" archive "$commit" | tar -x -C "$tmp/$child"
    done
    git -C "$tmp" init --quiet
    for patch in "${patches[@]}"; do
        sed 's/\r$//' "$patch" | git -C "$tmp" -c core.autocrlf=false apply --ignore-whitespace -
    done
    cp deps/receive-buffer.h deps/video_loss.h deps/video_timing.h deps/network_trace.h deps/native-pipe.h deps/phase.h deps/rubylight-{fec,timing}.h "$tmp/src/"
    native_patch_path="$PWD/$native_patch"
    phase_patch_path="$PWD/$phase_patch"
    cp deps/peers.c deps/direct.c ../../app/src/switch/wrapper.c "$tmp/"
    (
        cd "$tmp"
        # Use relative CMake definitions so Git Bash cannot mangle drive letters.
        # The script checks the patched header and Connection.c before generation.
        "$cmake_exe" -DML_SOURCE=. -DSTAGE_DIR=stage -P "$stage_script"
        sed 's/\r$//' "$native_patch_path" | git -c core.autocrlf=false apply --ignore-whitespace -
        sed 's/\r$//' "$phase_patch_path" | git -c core.autocrlf=false apply --ignore-whitespace -
        sources=(stage/ArtemisConnection.c stage/ArtemisInputStream.c stage/ArtemisControlStream.c
                 stage/RtspConnection.c)
        for file in src/*.c; do
            case "$file" in
                src/Connection.c|src/ControlStream.c|src/InputStream.c|src/RtspConnection.c) continue ;;
            esac
            sources+=("$file")
        done
        flags=(-std=gnu11 -O2 -fPIC -ffunction-sections -fdata-sections -march=armv8-a+crc+crypto
               -DNDEBUG -D__SWITCH__ -DUSE_MBEDTLS -DHAS_SOCKLEN_T -DHAS_POLL -DHAS_FCNTL
               -DHAS_INET_PTON -DHAS_INET_NTOP -DHAS_GETADDRINFO -DHAS_GETNAMEINFO -DHAS_MSGHDR_FLAGS
               -Isrc -Ienet/include -Inanors -Inanors/deps -Inanors/deps/obl "-I$nx/include" "-I$ports/include")
        if [[ -n "${ARTEMIS_ARM_BIN:-}" ]]; then
            flags+=(-isystem "$dk/aarch64-none-elf/include")
        else
            flags+=(-mtp=soft)
        fi
        "$arm-gcc" "${flags[@]}" -c "${sources[@]}" enet/{callbacks,compress,host,list,packet,peer,protocol,unix}.c \
            nanors/rs.c nanors/deps/obl/oblas_{common,lite}.c peers.c direct.c wrapper.c
        "$arm-ar" rcs libmoonlight.a ./*.o
    )
    mv -T "$tmp" "$staged"
fi
export ARTEMIS_APOLLO_COMMANDS=1
