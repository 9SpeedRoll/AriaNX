#!/usr/bin/env bash
# Run or source from rust/switch. The caller owns main, libnx services and the
# window. Borealis' app-level switch_wrapper.c must not be linked here.
set -euo pipefail

build_borealis() {
    local source=${ARTEMIS_BOREALIS_SOURCE:-$PWD/../../extern/borealis}
    local sdk=${DEVKITPRO:?Set DEVKITPRO to the devkitPro SDK}
    local bin=${ARTEMIS_ARM_BIN:-$sdk/devkitA64/bin}
    local cmake=${CMAKE:-cmake} ninja=${NINJA:-ninja}
    local cache=${ARTEMIS_BOREALIS_BUILD:-$PWD/build/brls}
    local rev key dir br cpp
    local port_headers=${ARTEMIS_BOREALIS_INCLUDE:-$sdk/portlibs/switch/include}
    if [[ -n "${ARTEMIS_ARM_BIN:-}" ]]; then
        port_headers=${ARTEMIS_BOREALIS_INCLUDE:-$PWD/build/deps/include}
    fi
    local -a patches=(../../patches/borealis-{handheld-motion-source,handheld-motion-freshness,split-swap-ab-xy,clear-vibration-zero,docked-native-1080,bsd-session-pool,dk-vertex-buffer-null-check}.patch)
    patches+=(borealis/menu.patch)
    local -a shaders=(../../resources/shaders/fill_{vsh,fsh,aa_fsh}.dksh)
    if command -v cygpath >/dev/null; then
        source=$(cygpath -u "$source")
        sdk=$(cygpath -m "$sdk")
        port_headers=$(cygpath -m "$port_headers")
        bin=$(cygpath -m "$bin")
        cache=$(cygpath -m "$cache")
        if [[ $cmake == cmake ]] && ! command -v cmake >/dev/null; then
            local vswhere
            vswhere="$(cygpath -u "$(printenv 'ProgramFiles(x86)')")/Microsoft Visual Studio/Installer/vswhere.exe"
            cmake=$("$vswhere" -latest -products '*' -find \
                'Common7/IDE/CommonExtensions/Microsoft/CMake/CMake/bin/cmake.exe' | tr -d '\r')
        fi
        if [[ $cmake == *:* ]]; then cmake=$(cygpath -u "$cmake"); fi
        if [[ $ninja == *:* ]]; then ninja=$(cygpath -u "$ninja"); fi
    fi
    cmake=$(command -v "$cmake") || { echo "Install CMake 3.18+ or set CMAKE." >&2; return 1; }
    if ! command -v "$ninja" >/dev/null && [[ $ninja == ninja ]]; then
        ninja="$(dirname "$cmake")/../../Ninja/ninja.exe"
    fi
    ninja=$(command -v "$ninja") || { echo "Install Ninja or set NINJA." >&2; return 1; }
    if command -v cygpath >/dev/null; then ninja=$(cygpath -m "$ninja"); fi
    rev=$(git rev-parse HEAD:extern/borealis)
    if ! git -C "$source" cat-file -e "$rev:library/CMakeLists.txt" 2>/dev/null; then
        echo "Initialize extern/borealis at $rev or set ARTEMIS_BOREALIS_SOURCE." >&2
        return 1
    fi
    if [[ ! -f "$port_headers/glm/vec2.hpp" ]]; then
        echo "Install Switch GLM headers or set ARTEMIS_BOREALIS_INCLUDE to the staged ports include directory." >&2
        return 1
    fi
    local cc="$bin/aarch64-none-elf-gcc" cxx="$bin/aarch64-none-elf-g++"
    if command -v cygpath >/dev/null; then cc+=.exe; cxx+=.exe; fi
    key=$({
        echo "$rev" "$bin" "$sdk" "$port_headers" "$ninja" "$cmake"
        "$cxx" --version
        sha256sum borealis/build.sh "${shaders[@]}" "$port_headers/glm/vec2.hpp" "$sdk/libnx/include/deko3d.h" "${patches[@]}" "$sdk/libnx/include/switch.h"
    } | sha256sum | cut -c1-16)
    dir="$cache/$key"
    br="$dir/library"
    local -a common=(-fPIE -march=armv8-a+crc+crypto -D__SWITCH__ "-I$sdk/libnx/include")
    local -a cxxflags=()
    if [[ -n "${ARTEMIS_ARM_BIN:-}" ]]; then
        cpp="$sdk/devkitA64/aarch64-none-elf/include/c++/15.2.0"
        common+=(-isystem "$sdk/devkitA64/aarch64-none-elf/include")
        cxxflags+=(-nostdinc++ -isystem "$cpp" -isystem "$cpp/aarch64-none-elf" -isystem "$cpp/backward")
    else
        common+=(-mtp=soft)
    fi
    cxxflags+=(-isystem "$port_headers")
    borealis_cxxflags=("${cxxflags[@]}" "${common[@]}" -std=gnu++20 -O2 -DNDEBUG -ffunction-sections -fdata-sections
        -Wno-volatile -DHAVE_LIBNX -DSWITCH -DSTBI_NO_THREAD_LOCALS -DBOREALIS_USE_DEKO3D
        -DYG_ENABLE_EVENTS '-DBRLS_RESOURCES="romfs:/"'
        "-I$br/include" "-I$br/include/borealis/extern" "-I$br/include/borealis/extern/nanovg"
        "-I$br/include/borealis/extern/tinyxml2" "-I$br/lib/extern/switch-libpulsar/include"
        "-I$br/lib/extern/fmt/include" "-I$br/lib/extern/yoga" "-I$br/lib/extern/tweeny/include")
    borealis_libs=("$dir/lib"/lib{borealis,fmt,yogacore,tinyxml2}.a -ldeko3d -lstdc++)
    mkdir -p "$dir"
    if [[ ! -f "$dir/staged" ]]; then
        git -c core.autocrlf=false -C "$source" archive "$rev" library | tar -x -C "$dir"
        git -C "$dir" init -q
        local patch
        for patch in "${patches[@]}"; do
            sed 's/\r$//' "$patch" | git -C "$dir" -c core.autocrlf=false apply --ignore-whitespace -
        done
        # Keep menu shaders in the executable, including hbmenu and relay builds.
        {
            echo '#include <cstring>'
            echo 'struct AriaShader { const unsigned char *data; size_t size; };'
            echo 'static AriaShader aria_shader(const char *path) {'
            local file
            for file in "${shaders[@]}"; do
                printf 'if (strcmp(path, "romfs:/shaders/%s") == 0) {\n' "${file##*/}"
                echo 'static const unsigned char data[] = {'
                od -An -v -tu1 "$file" | tr -s ' ' | sed -E 's/^ //;s/ /,/g;s/$/,/'
                echo '}; return {data, sizeof data}; }'
            done
            echo 'return {}; }'
        } > "$br/lib/extern/nanovg/deko3d/framework/aria_shaders.h"
        # The deko3d branch does not query any pkg-config packages.
        sed -i '/find_package(PkgConfig REQUIRED)/d' "$br/CMakeLists.txt"
        cat > "$dir/CMakeLists.txt" <<'CMAKE'
cmake_minimum_required(VERSION 3.18)
project(AriaBorealis LANGUAGES C CXX)
set(PLATFORM_SWITCH ON)
set(BOREALIS_USE_DEKO3D ON)
set(BRLS_UNITY_BUILD ON)
set(CMAKE_ARCHIVE_OUTPUT_DIRECTORY "${CMAKE_CURRENT_SOURCE_DIR}/lib")
add_subdirectory(library)
# thread.cpp and thread_pool.cpp define same-named file-private helpers.
set_source_files_properties(library/lib/core/thread_pool.cpp DIRECTORY library
    PROPERTIES SKIP_UNITY_BUILD_INCLUSION ON)
set_property(TARGET yogacore PROPERTY INTERPROCEDURAL_OPTIMIZATION OFF)
CMAKE
        touch "$dir/staged"
    fi
    if [[ ! -f "$dir/obj/build.ninja" ]]; then
        # Preserve embedded spaces when CMake passes the flags to Ninja.
        local c_flags cxx_flags
        printf -v c_flags '"%s" ' "${common[@]}"
        printf -v cxx_flags '"%s" ' "${cxxflags[@]}" "${common[@]}"
        MSYS2_ARG_CONV_EXCL='-DCMAKE_' "$cmake" -G Ninja "-DCMAKE_MAKE_PROGRAM=$ninja" -S "$dir" -B "$dir/obj" \
            -DCMAKE_SYSTEM_NAME=Generic -DCMAKE_SYSTEM_PROCESSOR=aarch64 \
            -DCMAKE_TRY_COMPILE_TARGET_TYPE=STATIC_LIBRARY -DCMAKE_BUILD_TYPE=Release \
            "-DCMAKE_C_COMPILER=$cc" "-DCMAKE_CXX_COMPILER=$cxx" \
            "-DCMAKE_C_FLAGS=$c_flags" "-DCMAKE_CXX_FLAGS=$cxx_flags"
    fi
    "$cmake" --build "$dir/obj" --target borealis --parallel "${ARTEMIS_BOREALIS_JOBS:-2}"
}
build_borealis
