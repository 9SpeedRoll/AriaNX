# Also usable when preparing a prebuilt SDK (see README).
cmake_minimum_required(VERSION 3.18)
if(NOT DEFINED ML_SOURCE OR NOT DEFINED STAGE_DIR)
    message(FATAL_ERROR "Set ML_SOURCE and STAGE_DIR")
endif()
get_filename_component(src "${ML_SOURCE}/src" REALPATH)
get_filename_component(dest "${STAGE_DIR}" REALPATH)
if(src STREQUAL dest)
    message(FATAL_ERROR "Choose a staging directory outside the Moonlight sources")
endif()

# Accept the pinned ABI with or without the fork's Apollo command declaration.
# Read in text mode and hash the LF form so Git's autocrlf is immaterial.
file(READ "${src}/Limelight.h" header)
string(SHA256 abi "${header}")
if(NOT abi STREQUAL "d037200497c7be643f2a75abc76e1aa56daf9c953296d936bc072dd89c43806a"
   AND NOT abi STREQUAL "53cee850c3aa13688664b7319d5642eb5edce723464dbcb9e1d604fcf5f40e6a")
    message(FATAL_ERROR "Unrecognized Limelight.h. Review the Rust ABI before upgrading.")
endif()
file(READ "${src}/Connection.c" conn)
string(SHA256 revision "${conn}")
if(NOT revision STREQUAL "3e95815001e259f4a0102b4c40754dff90acf7105824ee79f7d48ee1068e5488")
    message(FATAL_ERROR "Expected Connection.c from moonlight-common-c 206c79c")
endif()

# Connection.c normally detaches AsyncTerm and reads global state after launch.
# Rust never stops from a callback. Deliver on the reporting worker instead,
# so the existing worker joins in LiStopConnection drain all notifications.
# Rust handles duplicate suppression with a per-session atomic.
string(FIND "${conn}" "static void terminationCallbackThreadFunc" first)
string(FIND "${conn}" "static bool parseRtspPortNumberFromUrl" last)
string(SUBSTRING "${conn}" 0 ${first} before)
string(SUBSTRING "${conn}" ${last} -1 after)
set(conn "${before}static void ClInternalConnectionTerminated(int errorCode) {
    if (!ConnectionInterrupted) {
        originalTerminationCallback(errorCode);
    }
}

${after}")
string(REPLACE "static bool alreadyTerminated;\nstatic PLT_THREAD terminationCallbackThread;\nstatic int terminationCallbackErrorCode;\n" "" conn "${conn}")
string(REPLACE "    // Disable termination callbacks now\n    alreadyTerminated = true;\n\n" "" conn "${conn}")
string(REPLACE "    alreadyTerminated = false;\n" "" conn "${conn}")
# Force a link failure with an unmodified archive.
string(PREPEND conn "#define LiStartConnection ArtemisStartConnection\n")
file(MAKE_DIRECTORY "${dest}")
file(CONFIGURE OUTPUT "${dest}/ArtemisConnection.c" CONTENT "@conn@" @ONLY)
