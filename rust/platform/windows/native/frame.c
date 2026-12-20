// Keep AVFrame's version-dependent layout out of the Rust bindings.
#include <stdint.h>
#include <libavutil/frame.h>
#include <libavutil/hwcontext.h>
#include <libavutil/hwcontext_d3d11va.h>

// Borrow the frame texture and serialize access to the decoder's immediate
// context. The caller holds the AVFrame through the corresponding unlock.
void *ar_win_lock(const AVFrame *frame, void **texture, uint32_t *slice) {
    if (frame->format != AV_PIX_FMT_D3D11 || !frame->data[0] ||
        (uintptr_t)frame->data[1] > UINT32_MAX || !frame->hw_frames_ctx)
        return NULL;
    AVHWFramesContext *pool = (AVHWFramesContext *)frame->hw_frames_ctx->data;
    if (!pool || !pool->device_ctx || pool->device_ctx->type != AV_HWDEVICE_TYPE_D3D11VA)
        return NULL;
    AVD3D11VADeviceContext *device = pool->device_ctx->hwctx;
    if (!device || !device->lock || !device->unlock) return NULL;
    device->lock(device->lock_ctx);
    *texture = frame->data[0];
    *slice = (uint32_t)(uintptr_t)frame->data[1];
    return device;
}

void ar_win_unlock(AVD3D11VADeviceContext *device) {
    device->unlock(device->lock_ctx);
}
