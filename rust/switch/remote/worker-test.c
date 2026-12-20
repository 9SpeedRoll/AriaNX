// Host-only C11 regression for the NetBird login worker and lwIP diagnostics.
// Run with assertions enabled. This file never connects to a network.
#include <assert.h>
#include <stdio.h>
#include <string.h>
#ifdef NDEBUG
#error These tests require assertions
#endif

static unsigned swaps;
static void consoleUpdate(void *console) {
    (void)console;
    ++swaps;
}

static void main_thread_update(void) {
    consoleUpdate(NULL);
}

#include "worker-output.h"

int main(void) {
    // The browser/renderer now owns the window. A progress print would use
    // the libnx stdout writer, which still points at the closed framebuffer.
    main_thread_update();
    int written = printf("  [Sync] Sending...\n");
    consoleUpdate(NULL);
    assert(swaps == 1);
    assert(written == 0);

    // The lwIP callback form passes a parenthesized argument list.
#define TEST_DIAG(args) do { printf args; } while (0)
    TEST_DIAG(("packet %u\n", 4u));
    char buffer[32];
    assert(snprintf(buffer, sizeof(buffer), "status=%u", 4u) == 8);
    assert(strcmp(buffer, "status=4") == 0);
    main_thread_update();
    assert(swaps == 2);
    return 0;
}
