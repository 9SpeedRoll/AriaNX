cmake_minimum_required(VERSION 3.22)
project(ArtemisAndroid LANGUAGES C CXX)

if(ANDROID_ABI STREQUAL "arm64-v8a")
    set(triple aarch64-linux-android)
    set(cc_target aarch64-linux-android)
elseif(ANDROID_ABI STREQUAL "armeabi-v7a")
    set(triple armv7-linux-androideabi)
    set(cc_target armv7a-linux-androideabi)
else()
    message(FATAL_ERROR "Expected Android arm64-v8a or armeabi-v7a")
endif()
find_program(CARGO cargo REQUIRED)
get_filename_component(root "${CMAKE_CURRENT_SOURCE_DIR}/../../.." ABSOLUTE)
file(TO_CMAKE_PATH "$ENV{ARTEMIS_ANDROID_MEDIA}" media)
set(prefix "${media}/${ANDROID_ABI}")
foreach(required include/libavcodec/avcodec.h include/libavutil/pixdesc.h
                 lib/libavcodec.a lib/libavutil.a lib/libopus.a)
    if(NOT EXISTS "${prefix}/${required}")
        message(FATAL_ERROR "Missing ${prefix}/${required}. Check ARTEMIS_ANDROID_MEDIA.")
    endif()
endforeach()

set(SDL_SHARED ON CACHE BOOL "" FORCE)
set(SDL_STATIC OFF CACHE BOOL "" FORCE)
set(SDL_TEST_LIBRARY OFF CACHE BOOL "" FORCE)
set(SDL_TESTS OFF CACHE BOOL "" FORCE)
set(SDL_OPENGLES ON CACHE BOOL "" FORCE)
add_subdirectory("${ARTEMIS_SDL3_DIR}" sdl EXCLUDE_FROM_ALL)

# Use the same source checks and retry-safe connection/input staging as desktop.
# Build these archives once with the Gradle-selected NDK instead of letting the
# stream crate's native.rs launch a second (potentially host) CMake build.
set(ml "${root}/extern/moonlight-common-c")
if(DEFINED ENV{ARTEMIS_MOONLIGHT_DIR})
    file(TO_CMAKE_PATH "$ENV{ARTEMIS_MOONLIGHT_DIR}" ml)
endif()
if(NOT EXISTS "${ml}/enet/CMakeLists.txt" OR NOT EXISTS "$ENV{ARTEMIS_MBEDTLS_DIR}/CMakeLists.txt")
    message(FATAL_ERROR "Missing recursive moonlight-common-c or ARTEMIS_MBEDTLS_DIR")
endif()
set(ENV{ML_SOURCE} "${ml}")
set(ENV{TLS_SOURCE} "$ENV{ARTEMIS_MBEDTLS_DIR}")
add_subdirectory("${root}/rust/crates/stream/native" streaming EXCLUDE_FROM_ALL)
file(READ "${ml}/src/Limelight.h" header)
string(FIND "${header}" "int LiSendExecServerCmd(" commands)
set(cfg "[]")
if(NOT commands EQUAL -1)
    set(cfg "['artemis_apollo_commands']")
endif()

# A staticlib bundles Rust, ring and the decoder shim. The final link below
# provides SDL, the media archives and the stream stack for this ABI.
string(REPLACE "-" "_" target_key "${triple}")
set(cargo_out "${CMAKE_CURRENT_BINARY_DIR}/cargo")
set(rust_archive "${cargo_out}/${triple}/release/libartemis_android.a")
add_custom_target(android_rust
    COMMAND "${CMAKE_COMMAND}" -E env
        "CC_SHELL_ESCAPED_FLAGS=1"
        "CC_${target_key}=${CMAKE_C_COMPILER}"
        "AR_${target_key}=${CMAKE_AR}"
        "CFLAGS_${target_key}=--target=${cc_target}${CMAKE_SYSTEM_VERSION} --sysroot=\"${CMAKE_SYSROOT}\" -fPIC"
        "FFMPEG_INCLUDE_DIR=${prefix}/include"
        "${CARGO}" build --locked --release --features native
        --config "target.${triple}.artemis_moonlight.rustc-cfg=${cfg}"
        --config "target.${triple}.rustflags=['--check-cfg=cfg(artemis_apollo_commands)']"
        --target "${triple}" --target-dir "${cargo_out}"
    WORKING_DIRECTORY "${CMAKE_CURRENT_SOURCE_DIR}"
    BYPRODUCTS "${rust_archive}"
    VERBATIM)
add_library(Artemis SHARED bridge.c)
add_dependencies(Artemis android_rust)
target_compile_features(Artemis PRIVATE c_std_11)
target_link_options(Artemis PRIVATE "-Wl,--exclude-libs,ALL" "-Wl,-z,max-page-size=16384")
target_link_libraries(Artemis PRIVATE "${rust_archive}" SDL3::SDL3
    moonlight-common-c enet mbedcrypto
    "${prefix}/lib/libavcodec.a" "${prefix}/lib/libavutil.a" "${prefix}/lib/libopus.a"
    android log dl m z atomic)
