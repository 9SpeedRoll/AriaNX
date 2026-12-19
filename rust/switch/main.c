#include <switch.h>
#include <errno.h>
#include <netinet/in.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

extern int artemis_main(int argc, const char *const *argv);

// Keep IPC requests bounded. Never substitute pseudo-random data on service failure.
bool artemis_csrng(uint8_t *dest, size_t len) {
    if (R_FAILED(csrngInitialize()))
        return false;
    while (len) {
        size_t chunk = len < 4096 ? len : 4096;
        if (R_FAILED(csrngGetRandomBytes(dest, chunk)))
            break;
        dest += chunk;
        len -= chunk;
    }
    csrngExit();
    return len == 0;
}

// Horizon's Rust std calls these POSIX entries when hashing map keys and
// configuring worker stacks. They are absent from devkitA64 newlib.
ssize_t getrandom(void *dest, size_t len, unsigned int flags) {
    if (flags || len > (size_t)PTRDIFF_MAX) {
        errno = EINVAL;
        return -1;
    }
    if (!len || artemis_csrng(dest, len))
        return (ssize_t)len;
    errno = EIO;
    return -1;
}

long sysconf(int key) {
    if (key == _SC_PAGESIZE)
        return 4096;
    if (key == _SC_THREAD_STACK_MIN)
        return 16384;
    if (key == _SC_NPROCESSORS_ONLN || key == _SC_NPROCESSORS_CONF)
        return 3;
    errno = EINVAL;
    return -1;
}

static PadState pad;
static PrintConsole *console;

bool artemis_docked(void) {
    return appletGetOperationMode() == AppletOperationMode_Console;
}

bool artemis_stream_tick(void) {
    if (!appletMainLoop()) return false;
    if (console) consoleUpdate(console);
    return true;
}

bool artemis_network(uint8_t *ip, uint8_t *mask) {
    if (R_FAILED(nifmInitialize(NifmServiceType_User))) return false;
    uint32_t address, subnet;
    Result rc = nifmGetCurrentIpConfigInfo(&address, &subnet, NULL, NULL, NULL);
    nifmExit();
    if (R_FAILED(rc)) return false;
    memcpy(ip, &address, sizeof(address));
    memcpy(mask, &subnet, sizeof(subnet));
    return true;
}

bool artemis_open_web(const char *url) {
    WebCommonConfig config;
    if (R_FAILED(webPageCreate(&config, url))) return false;
    return R_SUCCEEDED(webConfigShow(&config, NULL));
}

bool artemis_suspend_console(void) {
    if (!console)
        return false;
    consoleExit(console);
    console = NULL;
    return true;
}

bool artemis_console_ready(void) {
    return console && console->consoleInitialised;
}

bool artemis_resume_console(void) {
    if (!console) {
        console = consoleInit(NULL);
        if (console && !console->consoleInitialised)
            console = NULL;
    }
    return artemis_console_ready();
}

bool artemis_host_keyboard(const char *title, const char *initial, char *out, size_t capacity) {
    SwkbdConfig keyboard;
    if (R_FAILED(swkbdCreate(&keyboard, 0)))
        return false;
    swkbdConfigMakePresetDefault(&keyboard);
    swkbdConfigSetHeaderText(&keyboard, title);
    swkbdConfigSetInitialText(&keyboard, initial);
    swkbdConfigSetStringLenMax(&keyboard, 254);
    Result result = swkbdShow(&keyboard, out, capacity);
    swkbdClose(&keyboard);
    return R_SUCCEEDED(result);
}

uint64_t artemis_poll_input(void) {
    if (!appletMainLoop())
        return UINT64_MAX;
    if (console)
        consoleUpdate(console);
    padUpdate(&pad);
    return padGetButtonsDown(&pad);
}

int main(int argc, char **argv) {
    artemis_resume_console();
    if (!console)
        return EXIT_FAILURE;

    if (R_FAILED(socketInitializeDefault())) {
        artemis_suspend_console();
        return EXIT_FAILURE;
    }

    padConfigureInput(1, HidNpadStyleSet_NpadStandard);
    padInitializeDefault(&pad);

    // Only redirect stderr on netloader launches. Keep stdout on the Switch.
    int debug = __nxlink_host.s_addr ? nxlinkStdioForDebug() : -1;
    int status = artemis_main(argc, (const char *const *)argv);
    if (debug >= 0)
        close(debug);
    socketExit();
    artemis_suspend_console();
    return status;
}
