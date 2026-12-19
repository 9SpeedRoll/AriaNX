#!/usr/bin/env bash
# Source this file from rust/switch/package.sh after selecting arm, dk and nx.
# Export artemis_cflags and artemis_libs to the caller.
deps="$PWD/build/deps"
vendor="$PWD/../../lib/switch"
mkdir -p "$deps"
ports="$DEVKITPRO/portlibs/switch"
if [[ -n "${ARTEMIS_ARM_BIN:-}" ]]; then
    ports=$deps
    hash=da5be4661c9ac4e389f9e5f939e58bff7d32bc60569fa7c14e849d5246881691
    if [[ ! -f "$deps/ports-$hash" ]]; then
        layer="${ARTEMIS_SDK_ARCHIVE:-$PWD/build/windows/sdk.tar.gz}"
        if command -v cygpath >/dev/null; then layer=$(cygpath -u "$layer"); fi
        [[ "$(sha256sum "$layer" | cut -d' ' -f1)" = "$hash" ]] || { echo "Invalid Switch SDK layer" >&2; exit 1; }
        tar -xzf "$layer" --strip-components=4 -C "$deps" \
            opt/devkitpro/portlibs/switch/include opt/devkitpro/portlibs/switch/lib
        touch "$deps/ports-$hash"
    fi
fi
common="${ARTEMIS_COMMON_SOURCE:-$PWD/../../extern/moonlight-common-c}"
if command -v cygpath >/dev/null; then common=$(cygpath -u "$common"); fi
revision=$(git rev-parse HEAD:extern/moonlight-common-c)
if ! git -C "$common" cat-file -e "$revision^{commit}" 2>/dev/null; then
    echo "Run git submodule update --init --recursive extern/moonlight-common-c from the repository root." >&2
    exit 1
fi
patches=(../../patches/moonlight-common-c-{apollo-server-command,loopback-private,netbird-ports,input-timing}.patch)
cache_key=$({
    echo "$revision" "$ports" "$nx"
    "$arm-gcc" --version
    sha256sum deps/native.sh deps/direct.c ../../app/src/switch/wrapper.c "${patches[@]}" \
        "$ports/include/mbedtls/version.h" "$nx/include/switch.h"
} | sha256sum | cut -c1-20)
staged="$deps/common-$cache_key"
artemis_cflags=("-I$staged/src" "-I$vendor/include" "-I$ports/include")
artemis_libs=("$staged/libmoonlight.a" "$vendor"/lib{curl,avformat,avcodec,avutil,swresample,dav1d}.a
              "-L$ports/lib" -lopus -lmbedtls -lmbedx509 -lmbedcrypto -lz -lzstd -lbz2 -ldeko3d)
if [[ ! -f "$staged/libmoonlight.a" ]]; then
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
    cp deps/direct.c ../../app/src/switch/wrapper.c "$tmp/"
    (
        cd "$tmp"
        flags=(-std=gnu11 -O2 -fPIC -ffunction-sections -fdata-sections -march=armv8-a+crc+crypto
               -DNDEBUG -D__SWITCH__ -DUSE_MBEDTLS -DHAS_SOCKLEN_T -DHAS_POLL -DHAS_FCNTL
               -DHAS_INET_PTON -DHAS_INET_NTOP -DHAS_GETADDRINFO -DHAS_GETNAMEINFO -DHAS_MSGHDR_FLAGS
               -Isrc -Ienet/include -Inanors -Inanors/deps -Inanors/deps/obl "-I$nx/include" "-I$ports/include")
        if [[ -n "${ARTEMIS_ARM_BIN:-}" ]]; then
            flags+=(-isystem "$dk/aarch64-none-elf/include")
        else
            flags+=(-mtp=soft)
        fi
        "$arm-gcc" "${flags[@]}" -c src/*.c enet/{callbacks,compress,host,list,packet,peer,protocol,unix}.c \
            nanors/rs.c nanors/deps/obl/oblas_{common,lite}.c direct.c wrapper.c
        "$arm-ar" rcs libmoonlight.a ./*.o
    )
    mv -T "$tmp" "$staged"
fi
