// Link check only. No networking, device APIs or decoder operations run on the build host.
#include <switch.h>
#include <deko3d.h>
#include <Limelight.h>
#include <opus/opus_multistream.h>
#include <curl/curl.h>
#include <libavcodec/avcodec.h>
#include <libavutil/hwcontext.h>

int main(void) {
    return AV_HWDEVICE_TYPE_NVTEGRA == AV_HWDEVICE_TYPE_NONE;
}
