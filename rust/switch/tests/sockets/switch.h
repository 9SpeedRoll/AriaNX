// Narrow host stand-in for the two socket setup paths. The default values
// are intentionally distinct so replacing any other field is detectable.
#pragma once
#include <assert.h>
#include <stdint.h>
#include <string.h>

typedef uint32_t Result;
typedef enum { AppletType_Application, AppletType_SystemApplication } AppletType;
typedef struct {
    uint32_t tcp_tx_buf_size, tcp_rx_buf_size, tcp_tx_buf_max_size, tcp_rx_buf_max_size;
    uint32_t udp_tx_buf_size, udp_rx_buf_size, sb_efficiency, num_bsd_sessions, bsd_service_type;
} SocketInitConfig;

static const SocketInitConfig defaults = {11, 22, 33, 44, 55, 66, 4, 3, 1};
static SocketInitConfig observed;
static unsigned calls;
static Result result;
static const SocketInitConfig *socketGetDefaultInitConfig(void) { return &defaults; }
static Result socketInitialize(const SocketInitConfig *cfg) {
    assert(cfg != NULL);
    ++calls;
    observed = *cfg;
    return result;
}

#ifdef COMPARE_BOREALIS
static AppletType mode;
#define appletGetAppletType() mode
#define appletLockExit() ((void)0)
#define appletUnlockExit() ((void)0)
#define romfsInit() ((void)0)
#define romfsExit() ((void)0)
#define hidsysInitialize() ((void)0)
#define hidsysExit() ((void)0)
#define inssInitialize() ((void)0)
#define inssExit() ((void)0)
#define plInitialize(type) ((void)0)
#define plExit() ((void)0)
#define setsysInitialize() ((void)0)
#define setsysExit() ((void)0)
#define setInitialize() ((void)0)
#define setExit() ((void)0)
#define psmInitialize() ((void)0)
#define psmExit() ((void)0)
#define nifmInitialize(type) ((void)0)
#define nifmExit() ((void)0)
#define lblInitialize() ((void)0)
#define lblExit() ((void)0)
#define socketExit() ((void)0)
#endif
