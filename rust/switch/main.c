#include <switch.h>
#include <netinet/in.h>
#include <stdlib.h>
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

static PadState pad;

uint64_t artemis_poll_input(void) {
    if (!appletMainLoop())
        return UINT64_MAX;
    consoleUpdate(NULL);
    padUpdate(&pad);
    return padGetButtonsDown(&pad);
}

int main(int argc, char **argv) {
    PrintConsole *console = consoleInit(NULL);
    if (!console || !console->consoleInitialised)
        return EXIT_FAILURE;

    if (R_FAILED(socketInitializeDefault())) {
        consoleExit(console);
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
    consoleExit(console);
    return status;
}
