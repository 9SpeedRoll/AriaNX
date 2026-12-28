// Desktop-only subset of libnx used by pad.c. No device access.
#pragma once
#include <assert.h>
#include <stdbool.h>
#include <stdint.h>
#include <string.h>

typedef uint8_t u8;
typedef uint16_t u16;
typedef uint32_t u32;
typedef uint64_t u64;
typedef int32_t s32;
typedef int64_t s64;
typedef u32 Result, HidNpadIdType, HidNpadStyleTag;
#define MAKERESULT(module, code) 1u
static inline bool R_FAILED(Result result) { return result != 0; }
static inline bool R_SUCCEEDED(Result result) { return result == 0; }
static u64 tick;
#define armGetSystemTick() tick
#define armNsToTicks(ns) (ns)

enum {
    HidNpadIdType_No1, HidNpadIdType_No2, HidNpadIdType_No3,
    HidNpadIdType_No4, HidNpadIdType_No5, HidNpadIdType_Handheld = 32,
    HidNpadStyleTag_NpadFullKey = 1, HidNpadStyleTag_NpadHandheld = 2,
    HidNpadStyleTag_NpadJoyDual = 4, HidNpadStyleTag_NpadJoyLeft = 8,
    HidNpadStyleTag_NpadJoyRight = 16, HidNpadStyleSet_NpadStandard = 31,
    HidNpadAttribute_IsConnected = 1, HidNpadAttribute_IsLeftConnected = 4, HidNpadAttribute_IsRightConnected = 16,
    HidSixAxisSensorAttribute_IsConnected = 1, HidMouseAttribute_IsConnected = 2,
    HidTouchAttribute_End = 2, AppletOperationMode_Handheld = 0
};

typedef struct { u32 style, attrs; u64 buttons; } Physical;
typedef struct { s32 x, y; } HidAnalogStickState;
typedef struct { u8 battery_level; bool is_powered, is_charging; } HidPowerInfo;
static Physical physical[33];
static s32 supported;
static Result hidSetSupportedNpadIdType(const HidNpadIdType *ids, s32 count) {
    if (count == 2) {
        assert(ids[0] == HidNpadIdType_No1 && ids[1] == HidNpadIdType_Handheld);
    } else {
        assert(count == 6 && ids[0] == HidNpadIdType_Handheld && ids[1] == HidNpadIdType_No1);
    }
    supported = count;
    return 0;
}
typedef struct {
    u64 sampling_number, buttons;
    HidAnalogStickState analog_stick_l, analog_stick_r;
    u32 attributes, reserved;
} HidNpadCommonState;
static HidNpadCommonState pad_ring[17];
static size_t pad_samples;
#define hidGetNpadStyleSet(id) physical[id].style
static size_t read_pad(u32 id, HidNpadCommonState *out, size_t n) {
    if (!physical[id].style) return 0;
    if (pad_samples && id == HidNpadIdType_No1) {
        if (n > pad_samples) n = pad_samples;
        memcpy(out, pad_ring, n * sizeof(*out));
        return n;
    }
    *out = (HidNpadCommonState){ .attributes = physical[id].attrs | HidNpadAttribute_IsConnected,
                                 .buttons = physical[id].buttons };
    return 1;
}
#define hidGetNpadStatesFullKey read_pad
#define hidGetNpadStatesHandheld read_pad
#define hidGetNpadStatesJoyDual read_pad
#define hidGetNpadStatesJoyLeft read_pad
#define hidGetNpadStatesJoyRight read_pad
#define hidGetNpadPowerInfoSplit(id, a, b) ((void)(id))
#define hidGetNpadPowerInfoSingle(id, a) ((void)(id))

typedef struct { u32 id, style; s32 side; } HidVibrationDeviceHandle;
typedef struct { float amp_low, freq_low, amp_high, freq_high; } HidVibrationValue;
typedef struct {
    HidVibrationDeviceHandle first;
    s32 count;
    bool active;
} Output;
static Output log_events[128];
static u32 sends, initializations;
static bool unsupported, fail_neutral, fail_sensor_stop;
static Result hidInitializeVibrationDevices(HidVibrationDeviceHandle *h, s32 n,
                                            HidNpadIdType id, HidNpadStyleTag style) {
    ++initializations;
    if (unsupported) return 1;
    bool right = style == HidNpadStyleTag_NpadJoyRight;
    assert(n == ((right || style == HidNpadStyleTag_NpadJoyLeft) ? 1 : 2));
    for (s32 i = 0; i < n; ++i) h[i] = (HidVibrationDeviceHandle){id, style, right ? 1 : i};
    return 0;
}

static Result hidSendVibrationValues(const HidVibrationDeviceHandle *h,
                                    const HidVibrationValue *v, s32 n) {
    bool active = false;
    for (s32 i = 0; i < n; ++i) {
        assert(v[i].amp_low >= 0 && v[i].amp_low <= 1);
        assert(v[i].amp_high >= 0 && v[i].amp_high <= 1);
        active |= v[i].amp_low > 0 || v[i].amp_high > 0;
    }
    assert(sends < sizeof(log_events) / sizeof(*log_events));
    log_events[sends++] = (Output){h[0], n, active};
    return !active && fail_neutral;
}

typedef HidVibrationDeviceHandle HidSixAxisSensorHandle;
typedef struct { float x, y, z; } HidVector;
typedef struct {
    u32 attributes;
    u64 sampling_number;
    HidVector acceleration, angular_velocity;
} HidSixAxisSensorState;
static u32 starts, stops;
static HidSixAxisSensorHandle started, stopped;
static Result hidGetSixAxisSensorHandles(HidSixAxisSensorHandle *h, s32 n,
                                         HidNpadIdType id, HidNpadStyleTag style) {
    assert(n == (style == HidNpadStyleTag_NpadJoyDual ? 2 : 1));
    for (s32 i = 0; i < n; ++i) h[i] = (HidSixAxisSensorHandle){id, style, i};
    return 0;
}
#define hidStartSixAxisSensor(h) (started = (h), ++starts, 0u)
#define hidStopSixAxisSensor(h) (stopped = (h), ++stops, (u32)fail_sensor_stop)
#define hidGetSixAxisSensorStates(h, state, count) (memset(state, 0, sizeof(*(state))), 0u)

// Unused peripherals stay inactive.
typedef struct { u64 timestamp0, sampling_number; float unk_x18[10]; } HidSevenSixAxisSensorState;
typedef struct { u32 attributes, finger_id, x, y; } HidTouchState;
typedef struct { u64 sampling_number; s32 count; HidTouchState touches[16]; } HidTouchScreenState;
typedef struct { u64 sampling_number, keys[4], modifiers; } HidKeyboardState;
typedef struct { u64 sampling_number; u32 attributes, buttons; s32 delta_x, delta_y, wheel_delta_x, wheel_delta_y; } HidMouseState;
#define appletGetOperationMode() 1
#define appletGetAppletResourceUserId() 1u
static bool enable_touch;
#define serviceDispatchIn(service, command, id, ...) ((void)(id), (u32)((command) != 21 && !(enable_touch && (command) == 11)))
#define hidInitializeSevenSixAxisSensor() 1u
#define hidStartSevenSixAxisSensor() 1u
#define hidStopSevenSixAxisSensor() ((void)0)
#define hidFinalizeSevenSixAxisSensor() 0u
#define hidGetSevenSixAxisSensorStates(out, n, count) 1u
static HidTouchScreenState touch_ring[17];
static size_t touch_samples;
static size_t hidGetTouchScreenStates(HidTouchScreenState *out, size_t n) {
    assert(touch_samples <= n);
    memcpy(out, touch_ring, touch_samples * sizeof(*out));
    return touch_samples;
}
#define hidGetKeyboardStates(out, n) (memset(out, 0, sizeof(*(out)) * (n)), 0u)
static HidMouseState mouse_ring[17];
static size_t mouse_samples;
static size_t hidGetMouseStates(HidMouseState *out, size_t n) {
    assert(mouse_samples <= n);
    memcpy(out, mouse_ring, mouse_samples * sizeof(*out));
    return mouse_samples;
}
