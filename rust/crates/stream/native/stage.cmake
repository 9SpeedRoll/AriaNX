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
# Session paths and queries can contain colons. Only read a decimal port
# at the end of the authority. Leave the original OPTIONS target untouched.
string(FIND "${conn}" "    // Pick the last colon" begin)
string(FIND "${conn}" "    // Validate the port number" end)
if(begin LESS 0 OR end LESS_EQUAL begin)
    message(FATAL_ERROR "Missing pinned RTSP port parser")
endif()
string(SUBSTRING "${conn}" 0 ${begin} before)
string(SUBSTRING "${conn}" ${end} -1 after)
set(port_parser [=[
    const char* authority = strstr(rtspSessionUrl, "://");
    if (!authority) return false;
    authority += 3;
    const char* end = authority + strcspn(authority, "/?#");
    const char* portNumberStart = end;
    while (portNumberStart > authority && portNumberStart[-1] >= '0' && portNumberStart[-1] <= '9') {
        portNumberStart--;
    }
    if (portNumberStart == end || portNumberStart == authority || portNumberStart[-1] != ':') {
        return false;
    }

]=])
set(conn "${before}${port_parser}${after}")

# The RTSP Host header parser has the same last-colon assumption. Trim
# only its private scratch copy, before it looks for the port or IPv6 ']'.
file(READ "${src}/RtspConnection.c" rtsp)
string(SHA256 rtsp_revision "${rtsp}")
if(NOT rtsp_revision STREQUAL "44cfd110f637c64c1108a10e1c0efbc4dd2c938613979a645a61346d1979e75f"
   AND NOT rtsp_revision STREQUAL "fb2fac905300206feafd922629e1300a3d96366ef35991c2634b2329619290de")
    message(FATAL_ERROR "Expected pinned RtspConnection.c with or without the Switch port patch")
endif()
string(REPLACE "    portSeparator = strrchr(rtspUrlScratchBuffer, ':');" [=[
    char* authority = strstr(rtspUrlScratchBuffer, "://");
    if (authority) {
        authority += 3;
        authority[strcspn(authority, "/?#")] = 0;
    }
    portSeparator = strrchr(rtspUrlScratchBuffer, ':');]=] rtsp "${rtsp}")

# Accept the pin, the NetBird variant and the Switch NetBird + timing variant.
file(READ "${src}/InputStream.c" input)
string(SHA256 input_revision "${input}")
if(input_revision STREQUAL "e2c25e37d69270ba27de1c2a45db77a532d9ef0841c3a6a96565789053186b68")
    set(offer "queueTimedInput(holder)")
elseif(input_revision STREQUAL "9e76a7aef0f5fb06848562e669e72ac751db1ec272d2377281b852dc86b3d23b"
       OR input_revision STREQUAL "22eb1a0a9a05a6da18cc7ef665ec4cb7bfe2fcbff3c4f3721c9ff1bd84a7fe3a")
    set(offer "LbqOfferQueueItem(&packetQueue, holder, &holder->entry)")
else()
    message(FATAL_ERROR "Unexpected InputStream.c. Recheck controller queue ownership before upgrading.")
endif()

# A stopped sender may have left packets queued when the old queue was freed.
string(REPLACE "    memset(currentGamepadSensorState,"
    "    memset(currentQueuedControllerPacket, 0, sizeof(currentQueuedControllerPacket));
    memset(currentGamepadSensorState," input "${input}")
# Preserve flicks through neutral or across directions. Consecutive movement
# in the same direction can still batch. Values are after Rust deadzones.
string(REPLACE "static int sendControllerEventInternal("
    "static bool artemisAxisEdge(short previousLE, short next) {
    short previous = (short)LE16(previousLE);
    return (previous == 0) != (next == 0) || (previous < 0) != (next < 0);
}

static int sendControllerEventInternal(" input "${input}")
# Switch ZL/ZR are digital, but travel as analog triggers.
string(REPLACE "if (holder->packet.multiController.buttonFlags !="
    "if (holder->packet.multiController.activeGamepadMask != LE16(activeGamepadMask) ||
            holder->packet.multiController.leftTrigger != leftTrigger ||
            holder->packet.multiController.rightTrigger != rightTrigger ||
            artemisAxisEdge(holder->packet.multiController.leftStickX, leftStickX) ||
            artemisAxisEdge(holder->packet.multiController.leftStickY, leftStickY) ||
            artemisAxisEdge(holder->packet.multiController.rightStickX, rightStickX) ||
            artemisAxisEdge(holder->packet.multiController.rightStickY, rightStickY) ||
            holder->packet.multiController.buttonFlags !=" input "${input}")

# Publish a batch only after the queue owns it. The consumer releases the
# queue mutex before it takes batchedInputMutex to latch the packet.
string(FIND "${input}" "        if (enqueueHolder) {\n            // Make this new packet" begin)
string(FIND "${input}" "// Send a controller event to the streaming machine" end)
if(begin LESS 0 OR end LESS_EQUAL begin)
    message(FATAL_ERROR "Missing pinned controller enqueue block")
endif()
string(SUBSTRING "${input}" 0 ${begin} before)
string(SUBSTRING "${input}" ${end} -1 after)
set(input "${before}    }

    if (!enqueueHolder) {
        PltUnlockMutex(&batchedInputMutex);
        return LBQ_SUCCESS;
    }
    err = ${offer};
    if (err == LBQ_SUCCESS && AppVersionQuad[0] > 3) {
        currentQueuedControllerPacket[controllerNumber] = holder;
    }
    PltUnlockMutex(&batchedInputMutex);
    if (err != LBQ_SUCCESS) {
        freePacketHolder(holder);
    }
    return err;
}

${after}")

# The Rust stream owner is the sole producer. After this locked check the
# consumer can only increase available space. A full queue must reject both
# packets before either is sent, so retrying arrival never replays metadata.
string(REPLACE "    // The arrival event is only supported by Sunshine\n    if (IS_SUNSHINE()) {"
    "    if (IS_SUNSHINE()) {
        PltLockMutex(&packetQueue.mutex);
        bool full = packetQueue.sizeBound - packetQueue.currentSize < 2;
        PltUnlockMutex(&packetQueue.mutex);
        if (full) return LBQ_BOUND_EXCEEDED;
" input "${input}")
# The neutral fallback belongs after the metadata, never in an earlier batch.
string(REPLACE "    // Send a MC event just in case"
    "    PltLockMutex(&batchedInputMutex);
    currentQueuedControllerPacket[controllerNumber] = NULL;
    PltUnlockMutex(&batchedInputMutex);

    // Send a MC event just in case" input "${input}")

# stopInputStream drains the queue without interrupting the sender. A pending
# Unicode packet must not wait forever for an ACK or delay later releases.
# Read the drain flag under the same mutex used by LbqSignalQueueDrain.
set(helper [=[
static bool artemisTextCancelled(void) {
    PltLockMutex(&packetQueue.mutex);
    bool stopping = packetQueue.draining || packetQueue.shutdown;
    PltUnlockMutex(&packetQueue.mutex);
    return stopping || PltIsThreadInterrupted(&inputSendThread);
}

]=])
string(REPLACE "static void inputSendThreadProc("
    "${helper}static void inputSendThreadProc(" input "${input}")
string(FIND "${input}" "            flushInputOnControlStream();
            while (!PltIsThreadInterrupted(&inputSendThread) && isControlDataInTransit()) {" begin)
string(FIND "${input}" "                uint32_t codePointLength;" end)
string(FIND "${input}" "static bool artemisTextCancelled(" helper_pos)
if(helper_pos LESS 0 OR begin LESS 0 OR end LESS_EQUAL begin)
    message(FATAL_ERROR "Missing pinned Unicode send path")
endif()
string(SUBSTRING "${input}" 0 ${begin} before)
string(SUBSTRING "${input}" ${end} -1 after)
set(wait_text [=[
            if (!artemisTextCancelled()) {
                flushInputOnControlStream();
                while (!artemisTextCancelled() && isControlDataInTransit()) {
                    PltSleepMs(5);
                }

                // Preserve the GFE processing delay during normal playback.
                uint64_t start = PltGetMillis();
                while (!artemisTextCancelled() && PltGetMillis() - start < 50) {
                    PltSleepMs(5);
                }
            }

            // Cancel between complete code points, then free the holder once
            // and continue draining any queued releases.
            while (i < totalLength && !artemisTextCancelled()) {
]=])
set(input "${before}${wait_text}${after}")

# Refuse a mix of the new connection owner and the unsafe stock input queue.
string(PREPEND conn "#define LiStartConnection ArtemisStartConnection\n#define initializeInputStream ArtemisInitializeInputStream\n")
string(PREPEND input "#define initializeInputStream ArtemisInitializeInputStream\n")
file(MAKE_DIRECTORY "${dest}")
# Built in place of ControlStream.c, which it includes.
file(COPY "${CMAKE_CURRENT_LIST_DIR}/ArtemisControlStream.c" DESTINATION "${dest}")
file(CONFIGURE OUTPUT "${dest}/RtspConnection.c" CONTENT "@rtsp@" @ONLY)
file(CONFIGURE OUTPUT "${dest}/ArtemisConnection.c" CONTENT "@conn@" @ONLY)
file(CONFIGURE OUTPUT "${dest}/ArtemisInputStream.c" CONTENT "@input@" @ONLY)
