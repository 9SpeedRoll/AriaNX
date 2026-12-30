#include <switch.h>
#include <string.h>

// One default window. Rust enforces exclusive ownership across resize and Drop.
static Framebuffer fb;
static bool touch_enabled;
static u32 font_users;
static PlFontData cache[PlSharedFontType_Total];
static bool queried[PlSharedFontType_Total];

bool ad_main_thread(void) {
    return threadGetCurHandle() == envGetMainThreadHandle();
}

bool ad_docked(void) {
    return appletGetOperationMode() == AppletOperationMode_Console;
}

// The framebuffer remains usable if optional touch activation fails.
void ad_enable_touch(void) {
    // libnx hidInitializeTouchScreen aborts on a failed ActivateTouchScreen.
    u64 aruid = appletGetAppletResourceUserId();
    Result rc = serviceDispatchIn(hidGetServiceSession(), 11, aruid, .in_send_pid = true);
    touch_enabled = R_SUCCEEDED(rc);
}

Result ad_open(u32 width, u32 height) {
    Result rc = framebufferCreate(&fb, nwindowGetDefault(), width, height,
                                  PIXEL_FORMAT_RGBA_8888, 2);
    if (R_FAILED(rc)) return rc;
    rc = framebufferMakeLinear(&fb);
    if (R_FAILED(rc)) {
        framebufferClose(&fb);
        return rc;
    }
    ad_enable_touch();
    return 0;
}

void ad_close(void) {
    framebufferClose(&fb);
    touch_enabled = false;
}

// Main-thread renderers can overlap (HUD, menu and keyboard). Font mappings
// are independent of the default window, including during resize and video.
bool ad_fonts_open(void) {
    if (!ad_main_thread() || font_users == UINT32_MAX) return false;
    if (!font_users && R_FAILED(plInitialize(PlServiceType_User))) return false;
    ++font_users;
    return true;
}

void ad_fonts_close(void) {
    if (!font_users || --font_users) return;
    memset(queried, 0, sizeof(queried));
    memset(cache, 0, sizeof(cache));
    plExit();
}

const u8 *ad_font(u32 type, u32 *size) {
    if (!font_users || type >= PlSharedFontType_Total) return NULL;
    if (!queried[type]) {
        queried[type] = true;
        if (R_FAILED(plGetSharedFontByType(&cache[type], type)))
            cache[type].address = NULL;
    }
    *size = cache[type].size;
    return cache[type].address;
}

Result ad_present(const u8 *rgba, u32 width, u32 height) {
    if (!fb.has_init || !fb.buf_linear)
        return MAKERESULT(Module_Libnx, LibnxError_NotInitialized);
    // framebufferBegin aborts on dequeue failure, including on the first
    // draw after video. Use its linear path directly and report the error.
    // Dequeue records cur_slot for framebufferEnd and waits for the fence.
    s32 slot;
    Result rc = nwindowDequeueBuffer(fb.win, &slot, NULL);
    if (R_FAILED(rc)) return rc;
    // Never address a third video slot in the two-buffer browser. Close
    // releases any outstanding slot through nwindowReleaseBuffers.
    if ((u32)slot >= fb.num_fbs)
        return MAKERESULT(Module_Libnx, LibnxError_BadGfxDequeueBuffer);
    u8 *dest = fb.buf_linear;
    for (u32 y = 0; y < height; ++y)
        memcpy(dest + y * fb.stride, rgba + y * width * 4, width * 4);
    framebufferEnd(&fb);
    return 0;
}

int ad_touch(u32 *x, u32 *y, u32 *finger) {
    if (!touch_enabled) return -1;
    HidTouchScreenState state;
    if (!hidGetTouchScreenStates(&state, 1)) return -1;
    if (state.count == 1) {
        *x = state.touches[0].x;
        *y = state.touches[0].y;
        *finger = state.touches[0].finger_id;
    }
    return state.count;
}

Result ad_keyboard(const char *title, const char *initial, u32 limit,
                   char *out, size_t size, bool *accepted) {
    SwkbdConfig config;
    Result rc = swkbdCreate(&config, 0);
    if (R_FAILED(rc)) return rc;
    swkbdConfigMakePresetDefault(&config);
    swkbdConfigSetType(&config, SwkbdType_Normal);
    swkbdConfigSetReturnButtonFlag(&config, false);
    swkbdConfigSetHeaderText(&config, title);
    swkbdConfigSetInitialText(&config, initial);
    swkbdConfigSetStringLenMax(&config, limit);
    rc = swkbdShow(&config, out, size);
    swkbdClose(&config);
    *accepted = R_SUCCEEDED(rc);
    // libnx reports both cancellation and abnormal applet exits as BadExit.
    return rc == MAKERESULT(Module_Libnx, LibnxError_LibAppletBadExit) ? 0 : rc;
}
