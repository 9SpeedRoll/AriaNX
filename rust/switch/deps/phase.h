// Included once by the Switch build of ControlStream.c. Wire format and delivery
// follow RamazanKara/Nightjar (protocol/core/src/phase_lock.rs and
// protocol/client/src/control/messages.rs), compatible with Rubylight.
#pragma once
#include <stdbool.h>
#include <stdint.h>
#include <stdatomic.h>
#include <string.h>

// DESCRIBE and initialization run in order on the connection thread.
// Do not infer capabilities from the name, version, or other extensions.
static bool videoRequested, wirelessRoute, autoFecRequested;
static bool phaseOffered, fecOffered, timingOffered;

void ArtemisRubylightSetup(bool video, bool wireless, bool autoFec) {
    videoRequested = video;
    wirelessRoute = video && wireless;
    autoFecRequested = video && autoFec;
}

// Called from the Sunshine branch of ANNOUNCE, after DESCRIBE.
bool ArtemisClientWireless(void) {
    return wirelessRoute && (phaseOffered || fecOffered || timingOffered);
}

void ArtemisPhaseDescribe(const char* sdp, int length) {
    static const char key[] = "a=x-rl-control:";
    phaseOffered = fecOffered = timingOffered = false;
    if (!sdp || length <= 0) return;
    const char* end = sdp + length;
    while (sdp < end) {
        const char* line = sdp;
        while (sdp < end && *sdp != '\n' && *sdp != '\r') sdp++;
        const char* stop = sdp;
        if (sdp < end) sdp++;
        if (stop - line < (int)sizeof(key) - 1 || memcmp(line, key, sizeof(key) - 1)) continue;
        line += sizeof(key) - 1;
        while (line < stop) {
            const char* token = line;
            while (line < stop && *line != ',') line++;
            const char* tail = line;
            if (line < stop) line++;
            while (token < tail && (*token == ' ' || *token == '\t')) token++;
            while (tail > token && (tail[-1] == ' ' || tail[-1] == '\t')) tail--;
            if (tail - token == 6 && token[0] == '0' && (token[1] == 'x' || token[1] == 'X')
                && !memcmp(token + 2, "553", 3)) {
                phaseOffered |= token[5] == '0';
                timingOffered |= token[5] == '6';
                fecOffered |= token[5] == '9';
            } else if (tail - token == 5) {
                phaseOffered |= !memcmp(token, "21808", 5);
                timingOffered |= !memcmp(token, "21814", 5);
                fecOffered |= !memcmp(token, "21817", 5);
            }
        }
    }
}

// The video owner and LossStats each own a private slot. Exchange with
// the third slot to hand over a complete snapshot without waiting. A slow
// sender sees only the newest one. Slot ownership persists across sessions.
typedef struct {
    uint32_t session;
    uint64_t publishedMs;
    uint8_t bytes[16];
} PhaseReport;
static PhaseReport phaseReports[3];
enum { PHASE_PENDING = 4 };
static _Atomic unsigned phaseMiddle = 1;
static _Atomic uint32_t phaseSession;

static void phasePut32(uint8_t* dest, uint32_t value) {
    for (unsigned i = 0; i < 4; ++i) dest[i] = (uint8_t)(value >> (8 * i));
}

#include "rubylight-fec.h"
#include "rubylight-timing.h"

static void phaseBegin(bool encryptedSunshine) {
    static uint32_t serial;
    if (++serial == 0) ++serial;
    bool enabled = videoRequested && encryptedSunshine;
    atomic_store(&phaseSession, phaseOffered && enabled ? serial : 0);
    fecBegin(enabled && autoFecRequested && fecOffered);
    timingBegin(enabled && timingOffered);
    phaseOffered = fecOffered = timingOffered = false;
}

static void phaseEnd(void) {
    atomic_store(&phaseSession, 0);
    atomic_store(&timingEnabled, false);
}

bool ArtemisPhaseSupported(void) {
    return atomic_load(&phaseSession) != 0;
}

// Single producer. The zero tuple explicitly releases host pacing.
void ArtemisPhasePublish(uint16_t samples, uint32_t periodNs, int32_t leadNs, uint32_t spreadNs) {
    static unsigned writer = 0;
    uint32_t session = atomic_load(&phaseSession);
    if (!session) return;
    if (!samples && (periodNs || leadNs || spreadNs)) return;
    PhaseReport* report = &phaseReports[writer];
    report->session = session;
    report->publishedMs = PltGetMillis();
    report->bytes[0] = 1;
    report->bytes[1] = 0;
    report->bytes[2] = (uint8_t)samples;
    report->bytes[3] = (uint8_t)(samples >> 8);
    phasePut32(report->bytes + 4, periodNs);
    phasePut32(report->bytes + 8, (uint32_t)leadNs);
    phasePut32(report->bytes + 12, spreadNs);
    writer = atomic_exchange(&phaseMiddle, writer | PHASE_PENDING) & ~PHASE_PENDING;
}

// Called only by the existing 100 ms ping loop. Batch with the ping so
// even a reliable release cannot add a separate wait for a packet send.
static void phaseFlush(void) {
    timingFlush();
    fecFlush();
    static unsigned reader = 2;
    if (!(atomic_load(&phaseMiddle) & PHASE_PENDING)) return;
    reader = atomic_exchange(&phaseMiddle, reader) & ~PHASE_PENDING;
    const PhaseReport* report = &phaseReports[reader];
    if (report->session != atomic_load(&phaseSession)) return;
    bool release = !report->bytes[2] && !report->bytes[3];
    if (!release && PltGetMillis() - report->publishedMs > 500) return;
    // A lost report is harmless. The host times out if reports stop.
    (void)sendMessageEnet(0x5530, sizeof(report->bytes), report->bytes,
                          CTRL_CHANNEL_GENERIC, release ? ENET_PACKET_FLAG_RELIABLE : 0, true);
}
