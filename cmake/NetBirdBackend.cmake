# Builds libnetbird.a + handle_full.o from the pinned netbird-switch submodule.
#
# The upstream Makefile derives every path from $(CURDIR), so it cannot build a
# source tree whose path contains spaces -- which the default Artemis checkout
# ("New project") does. Rather than patch the vendored Makefile, stage the
# sources into a space-free directory and build there.
#
# Invoked in script mode: cmake -DNETBIRD_SRC=... -DNETBIRD_STAGE=... -P this

if (NOT DEFINED NETBIRD_SRC OR NOT DEFINED NETBIRD_STAGE OR
    NOT DEFINED NETBIRD_AR OR NOT DEFINED NETBIRD_NM OR
    NOT DEFINED NETBIRD_OBJCOPY)
    message(FATAL_ERROR
        "NETBIRD_SRC, NETBIRD_STAGE and binutils paths are required")
endif ()

if (NOT EXISTS "${NETBIRD_SRC}/Makefile")
    message(FATAL_ERROR "NetBird sources not found at ${NETBIRD_SRC}")
endif ()

if (NETBIRD_STAGE MATCHES " ")
    message(FATAL_ERROR
        "ARTEMIS_VPN_STAGE_ROOT must not contain spaces (got: ${NETBIRD_STAGE})")
endif ()

message(STATUS "Staging NetBird sources into ${NETBIRD_STAGE}")

get_filename_component(_netbird_stage_name "${NETBIRD_STAGE}" NAME)
if (NOT _netbird_stage_name STREQUAL "netbird-switch")
    message(FATAL_ERROR
        "Refusing to replace unexpected NetBird stage directory: ${NETBIRD_STAGE}")
endif ()
file(REMOVE_RECURSE "${NETBIRD_STAGE}")

# nghttp2 is a large submodule that the library build does not reference, so it
# is deliberately left out of the copy.
file(MAKE_DIRECTORY "${NETBIRD_STAGE}/library")
foreach (_file Makefile handle_full.c socket_fixed.c)
    file(COPY "${NETBIRD_SRC}/${_file}" DESTINATION "${NETBIRD_STAGE}")
endforeach ()
foreach (_dir include source)
    file(COPY "${NETBIRD_SRC}/${_dir}" DESTINATION "${NETBIRD_STAGE}")
endforeach ()
# Only crypto and lwIP are used by the wg-nx library target. Staging the
# standalone GUI and its SDL checkout takes minutes on Windows bind mounts.
file(COPY "${NETBIRD_SRC}/library/wg-nx" DESTINATION "${NETBIRD_STAGE}/library"
     PATTERN "borealis" EXCLUDE PATTERN "libsodium" EXCLUDE)

# Artemis fixes for the pinned backend. The submodule stays clean; patches are
# applied to the staged copy, exactly like the borealis and common-C patches.
set(_netbird_patches
    "${CMAKE_CURRENT_LIST_DIR}/../patches/netbird-switch-relay-use-after-free.patch"
    "${CMAKE_CURRENT_LIST_DIR}/../patches/netbird-switch-proxy-reliability.patch"
    "${CMAKE_CURRENT_LIST_DIR}/../patches/netbird-switch-peer-identity.patch")

find_program(_git_exe NAMES git REQUIRED)
execute_process(
    COMMAND "${_git_exe}" init --quiet
    WORKING_DIRECTORY "${NETBIRD_STAGE}"
    RESULT_VARIABLE _git_init)
if (NOT _git_init EQUAL 0)
    message(FATAL_ERROR "Failed to initialize NetBird patch workspace")
endif ()

foreach (_patch IN LISTS _netbird_patches)
    get_filename_component(_patch_name "${_patch}" NAME)
    execute_process(
        COMMAND "${_git_exe}" apply --check "${_patch}"
        WORKING_DIRECTORY "${NETBIRD_STAGE}"
        RESULT_VARIABLE _patch_check
        OUTPUT_QUIET ERROR_QUIET)
    if (_patch_check EQUAL 0)
        execute_process(
            COMMAND "${_git_exe}" apply "${_patch}"
            WORKING_DIRECTORY "${NETBIRD_STAGE}"
            RESULT_VARIABLE _patch_result)
        if (NOT _patch_result EQUAL 0)
            message(FATAL_ERROR "Failed to apply NetBird patch ${_patch_name}")
        endif ()
        message(STATUS "Applied NetBird patch ${_patch_name}")
    else ()
        execute_process(
            COMMAND "${_git_exe}" apply --reverse --check "${_patch}"
            WORKING_DIRECTORY "${NETBIRD_STAGE}"
            RESULT_VARIABLE _already_applied
            OUTPUT_QUIET ERROR_QUIET)
        if (NOT _already_applied EQUAL 0)
            message(FATAL_ERROR
                    "NetBird patch ${_patch_name} no longer applies to the pinned submodule")
        endif ()
    endif ()
endforeach ()

# Current NetBird clients negotiate a common exact relay instance through the
# Signal stream. The pinned Switch PoC predates that behavior, so apply the
# compatibility rewrites to the staged sources after normal patching.
include("${CMAKE_CURRENT_LIST_DIR}/NetBirdCurrentRelayCompat.cmake")
artemis_apply_netbird_current_relay_compat("${NETBIRD_STAGE}")

# This patch targets the Signal and Relay implementations produced above.
file(COPY "${CMAKE_CURRENT_LIST_DIR}/../lib/netbird/nb_protocol.c"
     DESTINATION "${NETBIRD_STAGE}/source")
file(COPY "${CMAKE_CURRENT_LIST_DIR}/../lib/netbird/nb_protocol.h"
          "${CMAKE_CURRENT_LIST_DIR}/../lib/netbird/nb_ports.h"
     DESTINATION "${NETBIRD_STAGE}/include")
execute_process(
    COMMAND "${_git_exe}" apply --ignore-space-change
            "${CMAKE_CURRENT_LIST_DIR}/../patches/netbird-switch-protocol.patch"
    WORKING_DIRECTORY "${NETBIRD_STAGE}"
    COMMAND_ERROR_IS_FATAL ANY)
execute_process(
    COMMAND "${_git_exe}" apply --ignore-space-change
            "${CMAKE_CURRENT_LIST_DIR}/../patches/netbird-switch-stream-launch.patch"
    WORKING_DIRECTORY "${NETBIRD_STAGE}"
    COMMAND_ERROR_IS_FATAL ANY)

# A lost Wi-Fi link can leave a half-open TLS socket. Only the relay writer
# owns g_relay. Publish recovery state without touching its socket elsewhere.
set(_core "${NETBIRD_STAGE}/source/netbird_core.c")
_artemis_nb_replace("${_core}" "relay recovery state"
    "static void relay_writer_thread(void *arg) {"
    [=[#include <stdatomic.h>
enum { NB_ONLINE, NB_OFFLINE, NB_RECONNECT };
static atomic_int nb_link;
void netbird_link_changed(bool online) {
    atomic_store(&nb_link, online ? NB_RECONNECT : NB_OFFLINE);
}
bool netbird_recovering(void) {
    return atomic_load(&nb_link) != NB_ONLINE;
}
static void relay_writer_thread(void *arg) {]=])
_artemis_nb_replace("${_core}" "reset recovery on login"
    "mutexInit(&g_relay_switch_mutex);"
    "mutexInit(&g_relay_switch_mutex);\n    atomic_store(&nb_link, NB_ONLINE);")
_artemis_nb_replace("${_core}" "reconnect after link loss"
    "if ((!g_relay || relay_needs_reconnect(g_relay)) && g_login && g_selected_relay_url[0]) {"
    [=[int expected = NB_ONLINE;
        if (!g_relay || relay_needs_reconnect(g_relay))
            atomic_compare_exchange_strong(&nb_link, &expected, NB_RECONNECT);
        if (atomic_load(&nb_link) == NB_RECONNECT && g_login && g_selected_relay_url[0]) {]=])
_artemis_nb_replace("${_core}" "publish relay recovery"
    [=[NB_INFO("[RELAY] reconnected to %s\n", g_selected_relay_url);]=]
    [=[expected = NB_RECONNECT;
                    atomic_compare_exchange_strong(&nb_link, &expected, NB_ONLINE);
                    NB_INFO("[RELAY] reconnected to %s\n", g_selected_relay_url);]=])

# Normalize the staged copy and patch so Windows checkouts work in Docker.
foreach(_file source/netbird_core.c source/signal_client.c source/netbird_login.c
              source/relay_client.c include/netbird_login.h
              library/wg-nx/src/platform_switch.c library/wg-nx/src/wg_thread.c
              library/wg-nx/src/wireguard.c)
    file(READ "${NETBIRD_STAGE}/${_file}" _text)
    if(_file MATCHES "platform_switch.c$")
        string(REGEX REPLACE " +\n" "\n" _text "${_text}")
    endif()
    file(WRITE "${NETBIRD_STAGE}/${_file}" "${_text}")
endforeach()
configure_file("${CMAKE_CURRENT_LIST_DIR}/../patches/netbird-switch-ice.patch"
               "${NETBIRD_STAGE}/ice.patch" @ONLY NEWLINE_STYLE LF)
execute_process(COMMAND "${_git_exe}" apply ice.patch
                WORKING_DIRECTORY "${NETBIRD_STAGE}" COMMAND_ERROR_IS_FATAL ANY)
file(COPY "${CMAKE_CURRENT_LIST_DIR}/../lib/netbird/nb_ice.inc"
          "${CMAKE_CURRENT_LIST_DIR}/../lib/netbird/nb_stun.h"
     DESTINATION "${NETBIRD_STAGE}/include")

# The nested Makefile searches lwip-relay/include, while netbird_core.c
# searches include first. Both must agree on pool sizes and tcp_pcb layout.
configure_file("${NETBIRD_STAGE}/include/lwipopts.h"
               "${NETBIRD_STAGE}/library/wg-nx/lwip-relay/include/lwipopts.h"
               COPYONLY)

find_program(_make_exe NAMES make gmake REQUIRED)

include(ProcessorCount)
ProcessorCount(_jobs)
if (_jobs EQUAL 0)
    set(_jobs 4)
endif ()

message(STATUS "Building NetBird backend (-j${_jobs})")

# devkitA64's linker writes temporaries into $TMP; the Windows default is not
# writable from the MSYS2 shell, so point it somewhere that is.
execute_process(
    COMMAND ${CMAKE_COMMAND} -E env TMP=/tmp TEMP=/tmp TMPDIR=/tmp
            "${_make_exe}" libnetbird.a handle_full.o -j${_jobs}
    WORKING_DIRECTORY "${NETBIRD_STAGE}"
    RESULT_VARIABLE _result
    OUTPUT_VARIABLE _stdout
    ERROR_VARIABLE _stderr)

if (NOT _result EQUAL 0)
    message("${_stdout}")
    message("${_stderr}")
    message(FATAL_ERROR "NetBird backend build failed (exit ${_result})")
endif ()

foreach (_artifact libnetbird.a handle_full.o)
    if (NOT EXISTS "${NETBIRD_STAGE}/${_artifact}")
        message(FATAL_ERROR
            "NetBird build reported success but ${_artifact} is missing")
    endif ()
endforeach ()

set(NETBIRD_ARCHIVE "${NETBIRD_STAGE}/libnetbird.a")
include("${CMAKE_CURRENT_LIST_DIR}/NetBirdNamespace.cmake")

message(STATUS "NetBird backend ready: ${NETBIRD_STAGE}/libnetbird.a")
