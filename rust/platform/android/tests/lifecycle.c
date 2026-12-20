// Run through the real SDL queue and renderer without an Android device.
#include <assert.h>
#include "../bridge.c"

static void post(SDL_EventType type) {
    SDL_Event e = {0};
    e.type = type;
    assert(SDL_PushEvent(&e));
}

int artemis_android_main(int argc, char **argv) {
    assert(argc > 0 && argv[0]);
    Desktop *d = desktop_open(1);
    assert(d);
    Event e = {0};
    while (desktop_poll(d, &e)) {}
    Uint8 rgba[16] = {0};
    assert(desktop_upload(d, 2, 2, rgba, NULL, 0, 0));
    assert(d->texture);

    // An immediate resume must not swallow the release notification.
    post(SDL_EVENT_WILL_ENTER_BACKGROUND);
    post(SDL_EVENT_DID_ENTER_FOREGROUND);
    assert(desktop_poll(d, &e) == 3 && !e.down);
    assert(desktop_poll(d, &e) == 3 && e.down);
    while (desktop_poll(d, &e)) {}

    post(SDL_EVENT_RENDER_DEVICE_RESET);
    assert(desktop_poll(d, &e) == 2);
    assert(!d->texture);
    assert(desktop_upload(d, 2, 2, rgba, NULL, 0, 0));
    post(SDL_EVENT_WILL_ENTER_BACKGROUND);
    assert(desktop_poll(d, &e) == 3 && !e.down);
    post(SDL_EVENT_TERMINATING);
    assert(desktop_poll(d, &e) == 1);
    desktop_close(d);
    assert(desktop_closed());
    return 0;
}

int main(int argc, char **argv) {
    return SDL_main(argc, argv);
}
