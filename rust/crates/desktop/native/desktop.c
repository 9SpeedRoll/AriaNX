// SDL types stay on this side of the ABI. All calls run on the main thread.
#include <SDL3/SDL.h>

typedef struct {
    SDL_Window *window;
    SDL_Renderer *renderer;
    SDL_Texture *texture;
    int width, height;
    SDL_Colorspace color;
    SDL_Gamepad *pads[8];
    int count;
    bool tracking;
    float press_x, press_y;
} Desktop;

typedef struct {
    int code, down, mods;
    float x, y;
    const char *text;
} Event;

void desktop_close(Desktop *d) {
    for (int i = 0; i < d->count; ++i) SDL_CloseGamepad(d->pads[i]);
    SDL_DestroyTexture(d->texture);
    SDL_DestroyRenderer(d->renderer);
    SDL_DestroyWindow(d->window);
    SDL_free(d);
    SDL_Quit();
}

Desktop *desktop_open(int fixture) {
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
    if (fixture) flags |= SDL_WINDOW_HIDDEN;
    if (!SDL_Init(SDL_INIT_VIDEO | (fixture ? 0 : SDL_INIT_GAMEPAD)) ||
        !SDL_CreateWindowAndRenderer("Artemis", 1280, 720, flags, &d->window, &d->renderer)) {
        desktop_close(d);
        return NULL;
    }
    return d;
}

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

// Pixels are either tightly packed RGBA32 or two planes of NV12.
int desktop_upload(Desktop *d, int w, int h, const Uint8 *pixels, const Uint8 *uv,
                   int bt709, int full) {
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
    if (uv) return SDL_UpdateNVTexture(d->texture, NULL, pixels, w, uv, (w + 1) & ~1);
    return SDL_UpdateTexture(d->texture, NULL, pixels, w * 4);
}

int desktop_draw(Desktop *d, float x, float y, float w, float h, Uint8 *probe) {
    SDL_FRect rect = {x, y, w, h};
    if (!SDL_SetRenderDrawColor(d->renderer, 0, 0, 0, 255) || !SDL_RenderClear(d->renderer) ||
        !SDL_RenderTexture(d->renderer, d->texture, NULL, &rect)) return 0;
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

// Event tags correspond to Window::poll. Text is valid until the next pump.
int desktop_poll(Desktop *d, Event *out) {
    SDL_Event e;
    while (SDL_PollEvent(&e)) {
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
        case SDL_EVENT_MOUSE_MOTION:
            out->x = e.motion.xrel;
            out->y = e.motion.yrel;
            return 7;
        case SDL_EVENT_MOUSE_BUTTON_DOWN:
        case SDL_EVENT_MOUSE_BUTTON_UP:
            if (e.button.button == SDL_BUTTON_LEFT && !SDL_GetWindowRelativeMouseMode(d->window)) {
                if (e.button.down) {
                    d->tracking = true;
                    d->press_x = e.button.x;
                    d->press_y = e.button.y;
                } else if (d->tracking) {
                    d->tracking = false;
                    int w, h;
                    if (SDL_fabsf(e.button.x - d->press_x) > 10 || SDL_fabsf(e.button.y - d->press_y) > 10 ||
                        !SDL_GetWindowSize(d->window, &w, &h) || w <= 0 || h <= 0) break;
                    float scale = SDL_min(w / 1280.0f, h / 720.0f);
                    out->x = (e.button.x - w / 2.0f) / scale + 640.0f;
                    out->y = (e.button.y - h / 2.0f) / scale + 360.0f;
                    return 11;
                }
                break;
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
        case SDL_EVENT_GAMEPAD_BUTTON_DOWN:
            out->code = e.gbutton.button;
            return 10;
        case SDL_EVENT_GAMEPAD_ADDED:
            if (d->count < 8) {
                SDL_Gamepad *pad = SDL_OpenGamepad(e.gdevice.which);
                if (pad) d->pads[d->count++] = pad;
            }
            break;
        case SDL_EVENT_GAMEPAD_REMOVED:
            for (int i = 0; i < d->count; ++i) {
                if (SDL_GetGamepadID(d->pads[i]) != e.gdevice.which) continue;
                SDL_CloseGamepad(d->pads[i]);
                --d->count;
                for (int j = i; j < d->count; ++j) d->pads[j] = d->pads[j+1];
                break;
            }
            break;
        }
    }
    return 0;
}

Uint32 desktop_pad(Desktop *d, int index, Uint32 *buttons, float *axes) {
    if (index >= d->count) return 0;
    SDL_Gamepad *pad = d->pads[index];
    *buttons = 0;
    for (int i = 0; i < 15; ++i)
        if (SDL_GetGamepadButton(pad, (SDL_GamepadButton)i)) *buttons |= 1u << i;
    for (int i = 0; i < 6; ++i)
        axes[i] = SDL_GetGamepadAxis(pad, (SDL_GamepadAxis)i) / 32768.0f;
    return SDL_GetGamepadID(pad);
}
void desktop_rumble(Desktop *d, Uint32 id, Uint16 low, Uint16 high) {
    for (int i = 0; i < d->count; ++i) {
        SDL_Gamepad *pad = d->pads[i];
        if (!id || SDL_GetGamepadID(pad) == id) SDL_RumbleGamepad(pad, low, high, 500);
    }
}
