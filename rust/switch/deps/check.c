// Link check only. No networking, device APIs or decoder operations run on the build host.
#include <switch.h>
#include "../nbx.h" // The app supplies artemis_adaptive_buffer to PlatformSockets.
#include <deko3d.h>
#include <stddef.h>
#define LiStartConnection ArtemisStartConnection
#include <Limelight.h>
#undef LiStartConnection
#include <opus/opus_multistream.h>
#include <curl/curl.h>
#include <libavcodec/avcodec.h>
#include <libavutil/hwcontext.h>

// ARM64 newlib layouts for artemis-stream's repr(C) bindings. Unlike the
// desktop fixture these checks run at compile time, without executing an ELF.
_Static_assert(sizeof(void *) == 8, "expected aarch64");
_Static_assert(sizeof(SERVER_INFORMATION) == 40, "server ABI");
_Static_assert(sizeof(STREAM_CONFIGURATION) == 80 &&
               offsetof(STREAM_CONFIGURATION, remoteInputAesKey) == 48, "options ABI");
_Static_assert(sizeof(CONNECTION_LISTENER_CALLBACKS) == 104 &&
               offsetof(CONNECTION_LISTENER_CALLBACKS, rumbleTriggers) == 72, "listener ABI");
_Static_assert(sizeof(DECODER_RENDERER_CALLBACKS) == 48, "video callbacks ABI");
_Static_assert(sizeof(AUDIO_RENDERER_CALLBACKS) == 48, "audio callbacks ABI");
_Static_assert(sizeof(OPUS_MULTISTREAM_CONFIGURATION) == 28, "Opus ABI");
_Static_assert(sizeof(LENTRY) == 24 && sizeof(DECODE_UNIT) == 64 &&
               offsetof(DECODE_UNIT, receiveTimeUs) == 16 &&
               offsetof(DECODE_UNIT, bufferList) == 48, "video frame ABI");
typedef int (*StreamStart)(SERVER_INFORMATION *, STREAM_CONFIGURATION *,
                           CONNECTION_LISTENER_CALLBACKS *, DECODER_RENDERER_CALLBACKS *,
                           AUDIO_RENDERER_CALLBACKS *, void *, int, void *, int);
_Static_assert(_Generic(&ArtemisStartConnection, StreamStart: 1, default: 0), "start signature");
_Static_assert(_Generic(&LiSendExecServerCmd, int (*)(uint8_t): 1, default: 0), "Apollo signature");

int main(void) {
    return AV_HWDEVICE_TYPE_NVTEGRA == AV_HWDEVICE_TYPE_NONE;
}
