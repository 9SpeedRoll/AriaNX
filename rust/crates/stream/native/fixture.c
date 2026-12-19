#include "Limelight.h"
#include <stddef.h>
#include <string.h>

// Compiled against the same headers as the real native library.
int stream_layout(const size_t *rust) {
    const size_t native[] = {
        sizeof(SERVER_INFORMATION), sizeof(STREAM_CONFIGURATION),
        sizeof(CONNECTION_LISTENER_CALLBACKS), sizeof(DECODER_RENDERER_CALLBACKS),
        sizeof(AUDIO_RENDERER_CALLBACKS), sizeof(OPUS_MULTISTREAM_CONFIGURATION),
        sizeof(DECODE_UNIT), sizeof(LENTRY),
        offsetof(STREAM_CONFIGURATION, remoteInputAesKey),
        offsetof(DECODE_UNIT, receiveTimeUs), offsetof(DECODE_UNIT, bufferList),
        offsetof(CONNECTION_LISTENER_CALLBACKS, rumbleTriggers)
    };
    return memcmp(native, rust, sizeof(native)) == 0;
}

static DECODER_RENDERER_CALLBACKS video;
static AUDIO_RENDERER_CALLBACKS audio;
static ConnListenerConnectionTerminated terminated;

int stream_fake_start(PSERVER_INFORMATION s, PSTREAM_CONFIGURATION cfg,
                      PCONNECTION_LISTENER_CALLBACKS l, PDECODER_RENDERER_CALLBACKS v,
                      PAUDIO_RENDERER_CALLBACKS a, void *vc, int vf, void *ac, int af) {
    if (strcmp(s->address, "127.0.0.1") || strcmp(s->serverInfoAppVersion, "7.1.431.-1") ||
        s->serverInfoGfeVersion || strcmp(s->rtspSessionUrl, "rtsp://127.0.0.1:44444") ||
        s->serverCodecModeSupport != (SCM_H264 | SCM_HEVC_MAIN10) ||
        cfg->streamingRemotely != STREAM_CFG_AUTO || cfg->packetSize != 1024 ||
        cfg->audioConfiguration != AUDIO_CONFIGURATION_51_SURROUND ||
        cfg->supportedVideoFormats != (VIDEO_FORMAT_H264 | VIDEO_FORMAT_H265_MAIN10) ||
        cfg->clientRefreshRateX100 != 5994 || cfg->encryptionFlags != ENCFLG_ALL ||
        cfg->remoteInputAesKey[15] != 11 || cfg->remoteInputAesIv[0] != 22 ||
        v->capabilities != CAPABILITY_DIRECT_SUBMIT || a->capabilities != CAPABILITY_SLOW_OPUS_DECODER)
        return -2;

    video = *v;
    audio = *a;
    terminated = l->connectionTerminated;
    l->stageStarting(STAGE_VIDEO_STREAM_START);
    if (v->setup(VIDEO_FORMAT_H265_MAIN10, cfg->width, cfg->height, cfg->fps, vc, vf))
        return -3;
    v->start();
    l->stageComplete(STAGE_VIDEO_STREAM_START);
    OPUS_MULTISTREAM_CONFIGURATION opus = {48000, 6, 4, 2, 240, {0, 4, 1, 2, 3, 5}};
    if (a->init(cfg->audioConfiguration, &opus, ac, af))
        return -4;
    a->start();
    l->connectionStarted();
    l->connectionStatusUpdate(CONN_STATUS_POOR);
    l->rumble(2, 65535, 32768);
    l->rumbleTriggers(3, 10, 20);
    l->setHdrMode(true);
    l->setMotionEventState(1, LI_MOTION_TYPE_GYRO, 100);
    LENTRY tail = {NULL, "abc", 3, BUFFER_TYPE_PICDATA};
    LENTRY head = {&tail, "xy", 2, BUFFER_TYPE_SPS};
    DECODE_UNIT frame = {42, FRAME_TYPE_IDR, 123, 100, 105, 0x100000003ULL,
                         0xdeadbeef, 5, &head, true, COLORSPACE_REC_2020};
    if (v->submitDecodeUnit(&frame) != DR_OK)
        return -5;
    frame.frameNumber++;
    if (v->submitDecodeUnit(&frame) != DR_NEED_IDR)
        return -6;
    frame.fullLength--;
    if (v->submitDecodeUnit(&frame) != DR_NEED_IDR)
        return -7;
    a->decodeAndPlaySample("a\0b", 3);
    a->decodeAndPlaySample(NULL, 0);
    return 0;
}

int stream_fake_controller(short n, short mask, int buttons, unsigned char lt, unsigned char rt,
                           short lx, short ly, short rx, short ry) {
    return n == 15 && (uint16_t)mask == 0x8001 && buttons == (A_FLAG | PADDLE1_FLAG) &&
           lt == 255 && rt == 128 && lx == -32768 && ly == 32767 && rx == 2 && ry == -3 ? 0 : -9;
}

void stream_fake_terminate(void) {
    terminated(ML_ERROR_NO_VIDEO_FRAME);
}

void stream_fake_stop(void) {
    audio.stop();
    audio.cleanup();
    video.stop();
    video.cleanup();
}
