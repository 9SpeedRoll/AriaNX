# Desktop test only. Use the same RTSP patch and fail-closed SETUP checks
# as switch/deps/native.sh and switch/remote/combine.sh. Leave the platform
# socket, ENet and input implementations untouched.
cmake_minimum_required(VERSION 3.18)
find_package(Git REQUIRED)
get_filename_component(git_bin "${GIT_EXECUTABLE}" DIRECTORY)
find_program(rtsp_perl NAMES perl HINTS "${git_bin}/../usr/bin" REQUIRED)
set(root "${CMAKE_CURRENT_LIST_DIR}/../../../..")
set(patch "${root}/patches/moonlight-common-c-netbird-ports.patch")
set(check "${root}/rust/switch/remote/rtsp.pl")
set_property(DIRECTORY APPEND PROPERTY CMAKE_CONFIGURE_DEPENDS
    "${patch}" "${check}" "${ml}/src/RtspConnection.c")

# As with stage.cmake, hash LF text, including for source archives and
# worktrees with local edits. Always start from the pristine file.
file(READ "${ml}/src/RtspConnection.c" rtsp)
string(SHA256 hash "${rtsp}")
if(NOT hash STREQUAL "44cfd110f637c64c1108a10e1c0efbc4dd2c938613979a645a61346d1979e75f")
    message(FATAL_ERROR "Expected RtspConnection.c from moonlight-common-c 206c79c")
endif()
set(work "${STAGE_DIR}/rtsp")
file(MAKE_DIRECTORY "${work}/src")
# Retain the same authority-only Host parser as the Switch archive.
configure_file("${STAGE_DIR}/RtspConnection.c" "${work}/src/RtspConnection.c" COPYONLY)
file(READ "${patch}" diff)
file(WRITE "${work}/ports.patch" "${diff}")
execute_process(COMMAND "${CMAKE_COMMAND}" -E env "GIT_CEILING_DIRECTORIES=${STAGE_DIR}"
    "${GIT_EXECUTABLE}" -c core.autocrlf=false apply --no-index --ignore-whitespace
    --include=src/RtspConnection.c ports.patch
    WORKING_DIRECTORY "${work}" RESULT_VARIABLE applied)
if(NOT applied EQUAL 0)
    message(FATAL_ERROR "Cannot stage the Switch RTSP patch")
endif()
execute_process(COMMAND "${rtsp_perl}" "${check}" src/RtspConnection.c
    WORKING_DIRECTORY "${work}" OUTPUT_VARIABLE staged RESULT_VARIABLE checked)
if(NOT checked EQUAL 0)
    message(FATAL_ERROR "Cannot install checked UDP callbacks in the RTSP test")
endif()
# Audio starts pinging inside the handshake. Video and ENet start after PLAY.
string(FIND "${staged}" "AudioPortNumber = artemis_proxy_udp_port(" mapped)
string(FIND "${staged}" "notifyAudioPortNegotiationComplete();" ping)
if(mapped LESS 0 OR ping LESS_EQUAL mapped)
    message(FATAL_ERROR "Audio listener must be installed before starting pings")
endif()
file(CONFIGURE OUTPUT "${STAGE_DIR}/ArtemisTestRtsp.c" CONTENT "@staged@" @ONLY)
