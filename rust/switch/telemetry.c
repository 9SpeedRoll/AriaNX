// Read-only Switch services and Moonlight diagnostics. Link with the media objects.
#include <switch.h>
#include <Limelight.h>
#include <stdint.h>

// One pre-launch check for RTSP and the Wi-Fi comparison. No service calls in the
// presentation loop and no dependence on Internet reachability.
bool aria_wifi_at_launch(void) {
    if (R_FAILED(nifmInitialize(NifmServiceType_User))) return false;
    NifmInternetConnectionType type;
    NifmInternetConnectionStatus status;
    u32 signal;
    Result rc = nifmGetInternetConnectionStatus(&type, &signal, &status);
    nifmExit();
    return R_SUCCEEDED(rc) && type == NifmInternetConnectionType_WiFi;
}

// The diagnostic heartbeat is the only caller. Return raw ticks so the
// reader uses the same timebase for CPU time and elapsed time. Missing or
// retired handles and unsupported queries are unavailable, never 0% load.
void ar_stream_cpu_ticks(uint64_t *values, uint32_t main_thread, uint32_t tunnel) {
    extern void ariaVideoThreads(uint32_t *out);
    uint32_t threads[4] = {main_thread, 0, 0, tunnel};
    ariaVideoThreads(threads + 1);
    const u32 kind = hosversionAtLeast(13, 0, 0)
        ? InfoType_ThreadTickCount : InfoType_ThreadTickCountDeprecated;
    values[0] = armGetSystemTick();
    for (unsigned i = 0; i < 4; ++i) {
        u64 ticks;
        values[i+1] = threads[i] && R_SUCCEEDED(svcGetInfo(&ticks, kind, threads[i], TickCountInfo_Total))
            ? ticks : UINT64_MAX;
    }
    values[5] = armGetSystemTickFreq();
}

#ifndef ARTEMIS_SWITCH_RUNTIME_CLOCKS
#define ARTEMIS_SWITCH_RUNTIME_CLOCKS 1
#endif

typedef struct {
    uint32_t mode, battery, charging_enabled, cpu_hz, gpu_hz, memory_hz, link, signal;
    uint32_t charger_type, charging;
    int32_t wifi_rssi_dbm; // Zero when unavailable. Never derive dBm from bars.
} ArtemisDevice;

typedef struct {
    uint32_t has_rtt, rtt_ms, variance_ms;
    int32_t video_frames, audio_ms;
} ArtemisNetwork;

_Static_assert(sizeof(ArtemisDevice) == 44, "device telemetry ABI");
_Static_assert(sizeof(ArtemisNetwork) == 20, "stream telemetry ABI");

// Only called by the connected stream owner, before LiStopConnection.
void artemis_network_stats(ArtemisNetwork *out) {
    *out = (ArtemisNetwork){0};
    out->has_rtt = LiGetEstimatedRttInfo(&out->rtt_ms, &out->variance_ms);
    out->video_frames = LiGetPendingVideoFrames();
    out->audio_ms = LiGetPendingAudioDuration();
}

#if ARTEMIS_SWITCH_RUNTIME_CLOCKS
static uint32_t clock_rate(PcvModuleId module) {
    ClkrstSession session = {0};
    if (R_FAILED(clkrstOpenSession(&session, module, 3))) return 0;
    u32 hz = 0;
    Result rc = clkrstGetClockRate(&session, &hz);
    clkrstCloseSession(&session);
    return R_SUCCEEDED(rc) ? hz : 0;
}

static uint32_t legacy_clock(PcvModule module) {
    u32 hz = 0;
    return R_SUCCEEDED(pcvGetClockRate(module, &hz)) ? hz : 0;
}
#endif

void artemis_device_stats(ArtemisDevice *out) {
    *out = (ArtemisDevice){.battery = UINT32_MAX, .charging_enabled = UINT32_MAX,
                           .charger_type = UINT32_MAX, .charging = UINT32_MAX};
#if ARTEMIS_SWITCH_RUNTIME_CLOCKS
    switch (appletGetOperationMode()) {
        case AppletOperationMode_Handheld: out->mode = 1; break;
        case AppletOperationMode_Console: out->mode = 2; break;
        default: break;
    }
    if (R_SUCCEEDED(psmInitialize())) {
        u32 battery = 0;
        bool enabled = false;
        if (R_SUCCEEDED(psmGetBatteryChargePercentage(&battery))) out->battery = battery;
        // Charging permission is benchmark metadata, independent of the power source.
        if (R_SUCCEEDED(psmIsBatteryChargingEnabled(&enabled))) out->charging_enabled = enabled;
        // Recheck attachment independently. Charge info can lag an unplug.
        PsmChargerType type;
        PsmBatteryChargeInfoFields info = {0};
        bool valid = R_SUCCEEDED(psmGetBatteryChargeInfoFields(&info));
        if (R_SUCCEEDED(psmGetChargerType(&type))) {
            out->charger_type = type;
            if (valid && info.charger_type == type && !info.hi_z_mode)
                out->charging = info.battery_charging;
        }
        psmExit();
    }
    if (hosversionAtLeast(8, 0, 0)) {
        if (R_SUCCEEDED(clkrstInitialize())) {
            out->cpu_hz = clock_rate(PcvModuleId_CpuBus);
            out->gpu_hz = clock_rate(PcvModuleId_GPU);
            out->memory_hz = clock_rate(PcvModuleId_EMC);
            clkrstExit();
        }
    } else if (R_SUCCEEDED(pcvInitialize())) {
        out->cpu_hz = legacy_clock(PcvModule_CpuBus);
        out->gpu_hz = legacy_clock(PcvModule_GPU);
        out->memory_hz = legacy_clock(PcvModule_EMC);
        pcvExit();
    }
#endif
    // Link status is independent of the optional runtime metadata.
    if (R_SUCCEEDED(nifmInitialize(NifmServiceType_User))) {
        NifmInternetConnectionType type;
        NifmInternetConnectionStatus status;
        u32 signal = 0;
        // LAN streaming can work without an Internet connectivity test.
        if (R_SUCCEEDED(nifmGetInternetConnectionStatus(&type, &signal, &status))) {
            if (type == NifmInternetConnectionType_WiFi) {
                out->link = 1;
                out->signal = signal;
                // wlan:inf was removed in 15.0.0. Only the device sampler
                // queries it, never the frame or HUD rendering loops.
                if (hosversionBefore(15, 0, 0) && R_SUCCEEDED(wlaninfInitialize())) {
                    WlanInfState state;
                    s32 dbm;
                    if (R_SUCCEEDED(wlaninfGetState(&state)) && state == WlanInfState_Connected &&
                        R_SUCCEEDED(wlaninfGetRSSI(&dbm)))
                        out->wifi_rssi_dbm = dbm;
                    wlaninfExit();
                }
            } else if (type == NifmInternetConnectionType_Ethernet) {
                out->link = 2;
            }
        }
        nifmExit();
    }
}
