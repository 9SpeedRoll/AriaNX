// The Java activity loads SDL3 first and asks it to call SDL_main here.
// Keep the desktop ABI for events, textures, touch, IME and gamepad hotplug.
#include <SDL3/SDL.h>

extern int artemis_android_main(int argc, char **argv);

static SDL_AtomicInt background, release_pending, terminating;
static bool streaming, suspended, reset_textures;
static SDL_Scancode back_key;

static bool SDLCALL lifecycle(void *context, SDL_Event *event) {
    (void)context;
    // Android can notify SDL from the Java thread. Never call Rust or touch
    // a window here. Preserve a pause even when resume races the next poll.
    switch (event->type) {
    case SDL_EVENT_WILL_ENTER_BACKGROUND:
        SDL_SetAtomicInt(&background, 1);
        SDL_SetAtomicInt(&release_pending, 1);
        break;
    case SDL_EVENT_DID_ENTER_FOREGROUND:
        SDL_SetAtomicInt(&background, 0);
        break;
    case SDL_EVENT_TERMINATING:
    case SDL_EVENT_QUIT:
        SDL_SetAtomicInt(&terminating, 1);
        break;
    }
    return true;
}

static bool next_event(SDL_Event *e) {
    if (!SDL_PollEvent(e)) return false;
    if (e->type == SDL_EVENT_RENDER_DEVICE_RESET) reset_textures = true;
    if (reset_textures || e->type == SDL_EVENT_RENDER_TARGETS_RESET) {
        e->type = SDL_EVENT_WINDOW_EXPOSED;
    }
    if ((e->type == SDL_EVENT_KEY_DOWN || e->type == SDL_EVENT_KEY_UP) &&
        e->key.scancode == SDL_SCANCODE_AC_BACK) {
        // Match the release to the press even if the press opened a menu.
        if (e->key.down && !e->key.repeat) {
            SDL_Window *window = SDL_GetKeyboardFocus();
            back_key = streaming && window && !SDL_TextInputActive(window)
                ? SDL_SCANCODE_F10 : SDL_SCANCODE_ESCAPE;
        }
        e->key.scancode = back_key;
    }
    return true;
}

#define SDL_PollEvent next_event
#define desktop_open shared_open
#define desktop_close shared_close
#define desktop_poll shared_poll
#define desktop_mouse shared_mouse
#define desktop_upload shared_upload
#define desktop_draw shared_draw
#define desktop_overlay shared_overlay
#include "../../crates/desktop/native/desktop.c"
#undef SDL_PollEvent
#undef desktop_open
#undef desktop_close
#undef desktop_poll
#undef desktop_mouse
#undef desktop_upload
#undef desktop_draw
#undef desktop_overlay

Desktop *desktop_open(int fixture) {
    Desktop *d = shared_open(fixture);
    if (d && !SDL_AddEventWatch(lifecycle, NULL)) {
        shared_close(d);
        return NULL;
    }
    return d;
}

void desktop_close(Desktop *d) {
    SDL_RemoveEventWatch(lifecycle, NULL);
    shared_close(d);
}

int desktop_mouse(Desktop *d, int enabled) {
    streaming = enabled != 0;
    // Relative mouse capture is optional on Android. Lack of a physical
    // pointer must not abort a touchscreen or controller session.
    shared_mouse(d, enabled);
    return 1;
}

int desktop_poll(Desktop *d, Event *out) {
    if (SDL_GetAtomicInt(&terminating)) return 1;
    if (SDL_CompareAndSwapAtomicInt(&release_pending, 1, 0)) {
        suspended = true;
        d->tracking = false;
        out->down = 0;
        return 3; // focus lost, release input on the SDL owner thread
    }
    if (suspended) {
        if (SDL_GetAtomicInt(&background)) {
            SDL_PumpEvents();
            SDL_Delay(10);
            return 0;
        }
        suspended = false;
        // Discard input accumulated while unfocused. Keep hotplug and quit
        // events so the existing SDL device owner can reconcile its handles.
        SDL_FlushEvents(SDL_EVENT_KEY_DOWN, SDL_EVENT_TEXT_INPUT);
        SDL_FlushEvents(SDL_EVENT_MOUSE_MOTION, SDL_EVENT_MOUSE_WHEEL);
        SDL_FlushEvents(SDL_EVENT_FINGER_DOWN, SDL_EVENT_FINGER_CANCELED);
        SDL_FlushEvent(SDL_EVENT_GAMEPAD_BUTTON_DOWN);
        out->down = 1;
        SDL_Event expose = {0};
        expose.type = SDL_EVENT_WINDOW_EXPOSED;
        SDL_PushEvent(&expose);
        return 3;
    }
    int event = shared_poll(d, out);
    if (reset_textures) {
        if (d->texture) SDL_DestroyTexture(d->texture);
        if (d->overlay) SDL_DestroyTexture(d->overlay);
        d->texture = d->overlay = NULL;
        reset_textures = false;
    }
    return event;
}

static bool inactive(void) {
    return suspended || SDL_GetAtomicInt(&background);
}

int desktop_draw(Desktop *d, const float *rects, int degrees, Uint8 *probe) {
    return inactive() || !d->texture || shared_draw(d, rects, degrees, probe);
}

int desktop_upload(Desktop *d, int w, int h, const Uint8 *pixels, const Uint8 *uv,
                   int bt709, int full) {
    return inactive() || shared_upload(d, w, h, pixels, uv, bt709, full);
}

int desktop_overlay(Desktop *d, const Uint8 *pixels) {
    return inactive() || shared_overlay(d, pixels);
}

SDL_DECLSPEC int SDLCALL SDL_main(int argc, char **argv) {
    SDL_SetAtomicInt(&background, 0);
    SDL_SetAtomicInt(&release_pending, 0);
    SDL_SetAtomicInt(&terminating, 0);
    streaming = suspended = reset_textures = false;
    back_key = SDL_SCANCODE_ESCAPE;
    SDL_SetHint(SDL_HINT_ANDROID_BLOCK_ON_PAUSE, "0");
    SDL_SetHint(SDL_HINT_ANDROID_TRAP_BACK_BUTTON, "1");
    SDL_SetHint(SDL_HINT_ANDROID_ALLOW_RECREATE_ACTIVITY, "1");
    int status = artemis_android_main(argc, argv);
    if (status != 0) SDL_LogError(SDL_LOG_CATEGORY_APPLICATION, "Artemis stopped with a client error");
    return status;
}
