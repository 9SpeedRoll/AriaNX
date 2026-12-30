#pragma once

// Main thread only. The text fallback is available at boot. Once video
// starts, the browser, startup screen and swapchain pass the default window
// directly to one another. Never attach a libnx console between owners.
static PrintConsole* console;
static const devoptab_t *boot_stdout, *console_stdout;
static enum { TextFallback, GraphicsOwned, GraphicsFree } window_state;

bool artemis_console_ready(void) {
    return window_state == TextFallback && console && console->consoleInitialised;
}

static void update_console(void) {
    if (artemis_console_ready())
        consoleUpdate(console);
}

bool artemis_window_available(void) {
    return window_state == GraphicsFree || artemis_console_ready();
}

bool artemis_claim_window(void) {
    if (events & EventExit)
        return false;
    if (window_state == GraphicsFree) {
        window_state = GraphicsOwned;
        return true;
    }
    if (!console)
        return false;
    consoleExit(console);
    console = NULL;
    return true;
}

void artemis_use_graphics(void) {
    // A second launch may already own the browser framebuffer. A timed-out
    // renderer also stays claimed until the original fence retires.
    if (window_state != TextFallback)
        return;
    if (console) {
        consoleExit(console);
        console = NULL;
        window_state = GraphicsFree;
    } else {
        window_state = GraphicsOwned;
    }
    // consoleExit leaves stdout pointing at the retired text framebuffer.
    // Restore the boot device only if libnx still owns stdout. Leave nxlink
    // and other debug redirections alone.
    if (console_stdout && devoptab_list[STD_OUT] == console_stdout)
        devoptab_list[STD_OUT] = boot_stdout;
}

static bool open_console(void) {
    if (window_state != TextFallback || (events & EventExit))
        return false;
    if (!console) {
        if (!console_stdout)
            boot_stdout = devoptab_list[STD_OUT];
        console = consoleInit(NULL);
        if (!console_stdout)
            console_stdout = devoptab_list[STD_OUT];
        if (!artemis_console_ready())
            console = NULL;
    }
    return artemis_console_ready();
}

bool artemis_release_window(void) {
    if (window_state == TextFallback)
        return open_console();
    if (window_state != GraphicsOwned)
        return false;
    window_state = GraphicsFree;
    return !(events & EventExit);
}
