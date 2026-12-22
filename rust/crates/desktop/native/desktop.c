// SDL types stay on this side of the ABI. All calls run on the main thread.
#include <SDL3/SDL.h>
#ifdef _WIN32
#define COBJMACROS
#include <d3d11.h>
#endif

typedef struct {
    SDL_Window *window;
    SDL_Renderer *renderer;
    SDL_Texture *texture;
    SDL_Texture *overlay;
#ifdef _WIN32
    ID3D11RenderTargetView *wake;
#endif
    int width, height;
    SDL_Colorspace color;
    SDL_Gamepad *pads[8];
    SDL_JoystickID ids[8];
#ifdef ARTEMIS_EVENT_INPUT
    struct { Uint32 buttons; float axes[6]; } state[8];
#endif
    int count;
    bool tracking;
#ifdef ARTEMIS_EVENT_INPUT
    Uint32 video_event;
#endif
} Desktop;

typedef struct {
    int code, down, mods;
    float x, y;
    const char *text;
    Uint64 finger;
} Event;

void desktop_close(Desktop *d) {
    for (int i = 0; i < d->count; ++i) SDL_CloseGamepad(d->pads[i]);
    if (d->overlay) SDL_DestroyTexture(d->overlay);
    if (d->texture) SDL_DestroyTexture(d->texture);
#ifdef _WIN32
    if (d->wake) ID3D11RenderTargetView_Release(d->wake);
#endif
    SDL_DestroyRenderer(d->renderer);
    SDL_DestroyWindow(d->window);
    SDL_free(d);
    SDL_Quit();
}

Desktop *desktop_open(int fixture, const char *title, int hidden) {
    SDL_SetHint(SDL_HINT_TOUCH_MOUSE_EVENTS, "0");
    // The decoder shares this device from its own thread.
    SDL_SetHint(SDL_HINT_RENDER_DIRECT3D_THREADSAFE, "1");
    if (fixture &&
        (!SDL_SetHintWithPriority(SDL_HINT_VIDEO_DRIVER, "dummy", SDL_HINT_OVERRIDE) ||
         !SDL_SetHintWithPriority(SDL_HINT_AUDIO_DRIVER, "dummy", SDL_HINT_OVERRIDE) ||
         !SDL_SetHintWithPriority(SDL_HINT_RENDER_DRIVER, "software", SDL_HINT_OVERRIDE))) {
        SDL_SetError("Cannot isolate SDL test drivers");
        return NULL;
    }
    Desktop *d = SDL_calloc(1, sizeof(Desktop));
    if (!d) return NULL;
    SDL_WindowFlags flags = SDL_WINDOW_RESIZABLE | SDL_WINDOW_HIGH_PIXEL_DENSITY;
    if (fixture || hidden) flags |= SDL_WINDOW_HIDDEN;
    if (!SDL_Init(SDL_INIT_VIDEO | (fixture ? 0 : SDL_INIT_GAMEPAD)) ||
        !SDL_CreateWindowAndRenderer(title, 1280, 720, flags, &d->window, &d->renderer)) {
        desktop_close(d);
        return NULL;
    }
#ifdef ARTEMIS_EVENT_INPUT
    // One type per window lifetime, reused across connections.
    d->video_event = SDL_RegisterEvents(1);
#endif
    return d;
}

#ifdef ARTEMIS_EVENT_INPUT
Uint32 desktop_video_event(Desktop *d) { return d->video_event; }

// Called from the stream or decoder thread. The queue owns the picture.
// This event carries no pointer and is harmless after a disconnect.
void desktop_wake_video(Uint32 type) {
    SDL_Event event;
    SDL_zero(event);
    event.type = type;
    SDL_PushEvent(&event);
}
#endif

const char *desktop_error(void) { return SDL_GetError(); }
char *desktop_home(void) { return SDL_GetPrefPath("9SpeedRoll", "Artemis"); }
void desktop_free(char *s) { SDL_free(s); }
int desktop_web(const char *url) { return SDL_OpenURL(url); }
int desktop_closed(void) { return SDL_WasInit(0) == 0; }
int desktop_dummy(void) {
    const char *audio = SDL_GetCurrentAudioDriver();
    const char *video = SDL_GetCurrentVideoDriver();
    return audio && video && !SDL_strcmp(audio, "dummy") && !SDL_strcmp(video, "dummy");
}
void desktop_raise(Desktop *d) { SDL_ShowWindow(d->window); SDL_RaiseWindow(d->window); }
int desktop_focused(Desktop *d) {
    return (SDL_GetWindowFlags(d->window) & SDL_WINDOW_INPUT_FOCUS) != 0;
}
int desktop_text(Desktop *d, int enabled) {
    return enabled ? SDL_StartTextInput(d->window) : SDL_StopTextInput(d->window);
}
int desktop_mouse(Desktop *d, int enabled) {
    d->tracking = false;
    return SDL_SetWindowRelativeMouseMode(d->window, enabled != 0);
}
int desktop_size(Desktop *d, int *width, int *height) {
    return SDL_GetCurrentRenderOutputSize(d->renderer, width, height);
}
int desktop_refresh(Desktop *d) {
    const SDL_DisplayMode *m = SDL_GetCurrentDisplayMode(SDL_GetDisplayForWindow(d->window));
    return m && m->refresh_rate >= 1 ? (int)(m->refresh_rate + 0.5f) : 60;
}

int desktop_overlay(Desktop *d, const Uint8 *pixels) {
    if (!pixels) {
        if (d->overlay) SDL_DestroyTexture(d->overlay);
        d->overlay = NULL;
        return 1;
    }
    if (!d->overlay) {
        d->overlay = SDL_CreateTexture(d->renderer, SDL_PIXELFORMAT_RGBA32,
                                       SDL_TEXTUREACCESS_STREAMING, 1280, 720);
        if (!d->overlay || !SDL_SetTextureBlendMode(d->overlay, SDL_BLENDMODE_BLEND)) return 0;
    }
    return SDL_UpdateTexture(d->overlay, NULL, pixels, 1280 * 4);
}

// Direct3D 11 device behind the renderer, or NULL for any other backend.
void *desktop_d3d11(Desktop *d) {
#ifdef _WIN32
    return SDL_GetPointerProperty(SDL_GetRendererProperties(d->renderer),
                                  SDL_PROP_RENDERER_D3D11_DEVICE_POINTER, NULL);
#else
    (void)d;
    return NULL;
#endif
}

// Pixels are either tightly packed RGBA32 or two planes of NV12.
static int video_texture(Desktop *d, int w, int h, int uv, int bt709, int full) {
    SDL_Colorspace color = SDL_COLORSPACE_SRGB;
    if (uv) color = bt709 ? (full ? SDL_COLORSPACE_BT709_FULL : SDL_COLORSPACE_BT709_LIMITED)
                          : (full ? SDL_COLORSPACE_BT601_FULL : SDL_COLORSPACE_BT601_LIMITED);
    if (!d->texture || w != d->width || h != d->height || color != d->color) {
        SDL_PropertiesID p = SDL_CreateProperties();
        if (!p) return 0;
        SDL_SetNumberProperty(p, SDL_PROP_TEXTURE_CREATE_WIDTH_NUMBER, w);
        SDL_SetNumberProperty(p, SDL_PROP_TEXTURE_CREATE_HEIGHT_NUMBER, h);
        SDL_SetNumberProperty(p, SDL_PROP_TEXTURE_CREATE_FORMAT_NUMBER,
                              uv ? SDL_PIXELFORMAT_NV12 : SDL_PIXELFORMAT_RGBA32);
        SDL_SetNumberProperty(p, SDL_PROP_TEXTURE_CREATE_COLORSPACE_NUMBER, color);
        SDL_SetNumberProperty(p, SDL_PROP_TEXTURE_CREATE_ACCESS_NUMBER, SDL_TEXTUREACCESS_STREAMING);
        SDL_Texture *next = SDL_CreateTextureWithProperties(d->renderer, p);
        SDL_DestroyProperties(p);
        if (!next) return 0;
        SDL_DestroyTexture(d->texture);
        d->texture = next;
        d->width = w;
        d->height = h;
        d->color = color;
    }
    return 1;
}

int desktop_upload(Desktop *d, int w, int h, const Uint8 *pixels, const Uint8 *uv,
                   int bt709, int full) {
    if (!video_texture(d, w, h, uv != NULL, bt709, full)) return 0;
    if (uv) return SDL_UpdateNVTexture(d->texture, NULL, pixels, w, uv, (w + 1) & ~1);
    return SDL_UpdateTexture(d->texture, NULL, pixels, w * 4);
}

#ifdef _WIN32
// The 3D engine can sleep between pictures and take about 0.3 ms to wake. Give
// it a tiny job now, so that it wakes while the video engine is still decoding.
// Failure only costs that delay.
static void wake_3d(Desktop *d, ID3D11Device *device, ID3D11DeviceContext *context) {
    if (!d->wake) {
        D3D11_TEXTURE2D_DESC desc = {1, 1, 1, 1, DXGI_FORMAT_R8G8B8A8_UNORM, {1, 0},
                                     D3D11_USAGE_DEFAULT, D3D11_BIND_RENDER_TARGET, 0, 0};
        ID3D11Texture2D *texture;
        if (FAILED(ID3D11Device_CreateTexture2D(device, &desc, NULL, &texture))) return;
        HRESULT hr = ID3D11Device_CreateRenderTargetView(device, (ID3D11Resource *)texture, NULL,
                                                         &d->wake);
        ID3D11Texture2D_Release(texture);
        if (FAILED(hr)) return;
    }
    static const float black[4] = {0};
    ID3D11DeviceContext_ClearRenderTargetView(context, d->wake, black);
    ID3D11DeviceContext_Flush(context);
}
#endif

// Copy one decoder surface inside the GPU. The source must be NV12 on the
// device from desktop_d3d11.
int desktop_surface(Desktop *d, int w, int h, void *source, unsigned slice, int bt709, int full) {
#ifdef _WIN32
    ID3D11Device *device = desktop_d3d11(d);
    if (!device || !video_texture(d, w, h, 1, bt709, full)) return 0;
    ID3D11Resource *target = SDL_GetPointerProperty(SDL_GetTextureProperties(d->texture),
                                                    SDL_PROP_TEXTURE_D3D11_TEXTURE_POINTER, NULL);
    // Draws already queued still refer to the previous picture.
    if (!target || !SDL_FlushRenderer(d->renderer)) return 0;
    ID3D11DeviceContext *context;
    ID3D11Device_GetImmediateContext(device, &context);
    wake_3d(d, device, context);
    // NV12 needs even edges. The visible size can be odd.
    D3D11_BOX box = {0, 0, 0, (w + 1) & ~1, (h + 1) & ~1, 1};
    ID3D11DeviceContext_CopySubresourceRegion(context, target, 0, 0, 0, 0,
                                              (ID3D11Resource *)source, slice, &box);
    ID3D11DeviceContext_Release(context);
    return 1;
#else
    (void)d; (void)w; (void)h; (void)source; (void)slice; (void)bt709; (void)full;
    return 0;
#endif
}

int desktop_draw(Desktop *d, const float *rects, int degrees, Uint8 *probe) {
    SDL_FRect src = {rects[0], rects[1], rects[2], rects[3]};
    SDL_FRect dst = {rects[4], rects[5], rects[6], rects[7]};
    if (!SDL_SetRenderDrawColor(d->renderer, 0, 0, 0, 255) || !SDL_RenderClear(d->renderer) ||
        !SDL_RenderTextureRotated(d->renderer, d->texture, &src, &dst, degrees, NULL, SDL_FLIP_NONE)) return 0;
    if (d->overlay) {
        int w, h;
        if (!desktop_size(d, &w, &h)) return 0;
        float scale = SDL_min(w / 1280.0f, h / 720.0f);
        SDL_FRect area = {(w - scale * 1280) / 2, (h - scale * 720) / 2,
                          scale * 1280, scale * 720};
        if (!SDL_RenderTexture(d->renderer, d->overlay, NULL, &area)) return 0;
    }
    if (probe) {
        SDL_Surface *s = SDL_RenderReadPixels(d->renderer, NULL);
        if (!s) return 0;
        bool ok = SDL_ReadSurfacePixel(s, s->w / 2, s->h / 2, probe, probe+1, probe+2, probe+3)
               && SDL_ReadSurfacePixel(s, 0, s->h / 2, probe+4, probe+5, probe+6, probe+7);
        SDL_DestroySurface(s);
        if (!ok) return 0;
    }
    return SDL_RenderPresent(d->renderer);
}

static void read_pad(Desktop *d, int index, Uint32 *buttons, float *axes) {
    SDL_Gamepad *pad = d->pads[index];
    *buttons = 0;
    for (int i = 0; i < 15; ++i)
        if (SDL_GetGamepadButton(pad, (SDL_GamepadButton)i)) *buttons |= 1u << i;
    for (int i = 0; i < 6; ++i)
        axes[i] = SDL_GetGamepadAxis(pad, (SDL_GamepadAxis)i) / 32768.0f;
}

#ifdef ARTEMIS_EVENT_INPUT
// SDL's live getters may already reflect a later release in the same pump.
// Seed on attach/remap, then advance only as the owner consumes events.
static void sync_pad(Desktop *d, int i) {
    read_pad(d, i, &d->state[i].buttons, d->state[i].axes);
}

static int pad_index(Desktop *d, SDL_JoystickID id) {
    for (int i = 0; i < d->count; ++i)
        if (d->ids[i] == id) return i;
    return -1;
}
#endif

// Event tags correspond to Window::poll. Text is valid until the next pump.
int desktop_poll(Desktop *d, Event *out) {
    SDL_Event e;
    while (SDL_PollEvent(&e)) {
#ifdef ARTEMIS_EVENT_INPUT
        if (d->video_event && e.type == d->video_event) return 17;
#endif
        switch (e.type) {
        case SDL_EVENT_QUIT:
        case SDL_EVENT_WINDOW_CLOSE_REQUESTED: return 1;
        case SDL_EVENT_WINDOW_EXPOSED:
        case SDL_EVENT_WINDOW_PIXEL_SIZE_CHANGED: return 2;
        case SDL_EVENT_WINDOW_FOCUS_LOST:
        case SDL_EVENT_WINDOW_FOCUS_GAINED:
            d->tracking = false;
            out->down = e.type == SDL_EVENT_WINDOW_FOCUS_GAINED;
            return 3;
        case SDL_EVENT_KEY_DOWN:
        case SDL_EVENT_KEY_UP:
            if (e.key.scancode == SDL_SCANCODE_F11) {
                if (e.key.down && !e.key.repeat)
                    SDL_SetWindowFullscreen(d->window, !(SDL_GetWindowFlags(d->window) & SDL_WINDOW_FULLSCREEN));
                break;
            }
            out->code = e.key.scancode;
            out->down = e.key.down;
            out->mods = ((e.key.mod & SDL_KMOD_SHIFT) ? 1 : 0) |
                        ((e.key.mod & SDL_KMOD_CTRL) ? 2 : 0) |
                        ((e.key.mod & SDL_KMOD_ALT) ? 4 : 0) |
                        ((e.key.mod & SDL_KMOD_GUI) ? 8 : 0);
            return e.key.repeat ? 5 : 4;
        case SDL_EVENT_TEXT_INPUT:
            out->text = e.text.text;
            return 6;
        case SDL_EVENT_FINGER_DOWN:
        case SDL_EVENT_FINGER_UP:
        case SDL_EVENT_FINGER_MOTION:
        case SDL_EVENT_FINGER_CANCELED:
            out->finger = e.tfinger.fingerID;
            out->x = e.tfinger.x;
            out->y = e.tfinger.y;
            if (e.type == SDL_EVENT_FINGER_CANCELED) out->x = -1;
            out->down = e.type == SDL_EVENT_FINGER_DOWN || e.type == SDL_EVENT_FINGER_MOTION;
            return e.type == SDL_EVENT_FINGER_MOTION ? 14 : 12;
        case SDL_EVENT_MOUSE_MOTION:
            if (d->tracking) {
                int w, h;
                if (!SDL_GetWindowSize(d->window, &w, &h) || w <= 0 || h <= 0) break;
                out->finger = (Uint64)SDL_MOUSE_TOUCHID;
                out->down = 1;
                out->x = e.motion.x / w;
                out->y = e.motion.y / h;
                return 14;
            }
            out->x = e.motion.xrel;
            out->y = e.motion.yrel;
            return 7;
        case SDL_EVENT_MOUSE_BUTTON_DOWN:
        case SDL_EVENT_MOUSE_BUTTON_UP:
            if (e.button.button == SDL_BUTTON_LEFT && !SDL_GetWindowRelativeMouseMode(d->window)) {
                // Use the same normalized contact path as touch. A virtual
                // key can stay held until release, including outside the grid.
                if (!e.button.down && !d->tracking) break;
                d->tracking = e.button.down;
                int w, h;
                out->finger = (Uint64)SDL_MOUSE_TOUCHID;
                out->down = e.button.down;
                if (SDL_GetWindowSize(d->window, &w, &h) && w > 0 && h > 0) {
                    out->x = e.button.x / w;
                    out->y = e.button.y / h;
                } else {
                    out->down = 0;
                    out->x = out->y = -1;
                }
                return 12;
            }
            out->code = e.button.button;
            out->down = e.button.down;
            return 8;
        case SDL_EVENT_MOUSE_WHEEL:
            out->x = e.wheel.x;
            out->y = e.wheel.y;
            if (e.wheel.direction == SDL_MOUSEWHEEL_FLIPPED) {
                out->x *= -1; out->y *= -1;
            }
            return 9;
#ifdef ARTEMIS_EVENT_INPUT
        case SDL_EVENT_GAMEPAD_AXIS_MOTION: {
            int i = pad_index(d, e.gaxis.which);
            int axis = e.gaxis.axis;
            if (i < 0 || axis >= 6) break;
            float *value = &d->state[i].axes[axis];
            bool pressed = *value > 0.5f;
            *value = e.gaxis.value / 32768.0f;
            // Preserve crossings for trigger buttons. Combine stick samples.
            return axis >= 4 && pressed != (*value > 0.5f) ? 15 : 16;
        }
        case SDL_EVENT_GAMEPAD_BUTTON_UP:
        case SDL_EVENT_GAMEPAD_BUTTON_DOWN: {
            int i = pad_index(d, e.gbutton.which);
            if (i < 0) break;
            if (e.gbutton.button < 15) {
                Uint32 mask = 1u << e.gbutton.button;
                if (e.gbutton.down) d->state[i].buttons |= mask;
                else d->state[i].buttons &= ~mask;
            }
            if (!e.gbutton.down) return 15;
            out->code = e.gbutton.button;
            return 10;
        }
#else
        case SDL_EVENT_GAMEPAD_BUTTON_DOWN:
            out->code = e.gbutton.button;
            return 10;
#endif
        case SDL_EVENT_KEYBOARD_REMOVED:
        case SDL_EVENT_MOUSE_REMOVED:
            d->tracking = false;
            return 13;
        case SDL_EVENT_GAMEPAD_REMAPPED: {
#ifdef ARTEMIS_EVENT_INPUT
            int i = pad_index(d, e.gdevice.which);
            if (i >= 0) sync_pad(d, i);
#endif
            return 13;
        }
        case SDL_EVENT_GAMEPAD_ADDED:
            if (d->count < 8) {
                int i = 0;
                while (i < d->count && d->ids[i] != e.gdevice.which) ++i;
                if (i != d->count) break;
                SDL_Gamepad *pad = SDL_OpenGamepad(e.gdevice.which);
                if (pad) {
                    d->ids[i] = e.gdevice.which;
                    d->pads[i] = pad;
#ifdef ARTEMIS_EVENT_INPUT
                    sync_pad(d, i);
#endif
                    ++d->count;
                }
            }
            break;
        case SDL_EVENT_GAMEPAD_REMOVED:
            for (int i = 0; i < d->count; ++i) {
                // Cache the instance ID while attached. A disconnected
                // handle need not answer any further device queries.
                if (d->ids[i] != e.gdevice.which) continue;
                SDL_CloseGamepad(d->pads[i]);
                --d->count;
                for (int j = i; j < d->count; ++j) {
                    d->pads[j] = d->pads[j+1];
                    d->ids[j] = d->ids[j+1];
#ifdef ARTEMIS_EVENT_INPUT
                    d->state[j] = d->state[j+1];
#endif
                }
                d->pads[d->count] = NULL;
                d->ids[d->count] = 0;
                return 13;
            }
            break;
        }
    }
    return 0;
}

Uint32 desktop_pad(Desktop *d, int index, Uint32 *buttons, float *axes) {
    if (index < 0 || index >= d->count) return 0;
#ifdef ARTEMIS_EVENT_INPUT
    *buttons = d->state[index].buttons;
    SDL_memcpy(axes, d->state[index].axes, sizeof(d->state[index].axes));
#else
    read_pad(d, index, buttons, axes);
#endif
    return d->ids[index];
}
void desktop_rumble(Desktop *d, Uint32 id, Uint16 low, Uint16 high) {
    for (int i = 0; i < d->count; ++i) {
        SDL_Gamepad *pad = d->pads[i];
        if (!id || d->ids[i] == id) SDL_RumbleGamepad(pad, low, high, 500);
    }
}

// Offline smoke test only. Exercise SDL's queue and the same dispatch path
// used for physical peripherals, without opening any device or window.
int desktop_fixture_unplug(void) {
    const char *driver = SDL_GetCurrentVideoDriver();
    if (!driver || SDL_strcmp(driver, "dummy")) return 0;
    SDL_Event event;
    SDL_zero(event);
    event.type = SDL_EVENT_KEYBOARD_REMOVED;
    if (!SDL_PushEvent(&event)) return 0;
    event.type = SDL_EVENT_MOUSE_REMOVED;
    if (!SDL_PushEvent(&event)) return 0;
    event.type = SDL_EVENT_GAMEPAD_REMAPPED;
    return SDL_PushEvent(&event);
}
