#include "FFmpegVideoDecoderPlatformHelpers.hpp"

#include "borealis.hpp"

namespace ffmpeg::decoder {

#if defined(PLATFORM_SWITCH) && defined(BOREALIS_USE_DEKO3D)
AVHWDeviceType deko3dHardwareDeviceType() {
    return AV_HWDEVICE_TYPE_NVTEGRA;
}

int configureDeko3DDecoderContext(AVCodecContext* decoderContext, bool hw_decode_active) {
    if (!hw_decode_active) {
        brls::Logger::info("FFmpeg: Deko3D using software frame upload path");
        return 0;
    }

    decoderContext->pix_fmt = AV_PIX_FMT_NVTEGRA;
    return 0;
}

bool useDeko3DZeroCopyHolder(bool hw_decode_active) {
    (void)hw_decode_active;
    return true;
}

bool useDeko3DDirectHardwareFrames() {
    return true;
}
#endif

} // namespace ffmpeg::decoder