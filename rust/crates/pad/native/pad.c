// The app owns HID, padConfigureInput and appletMainLoop. All calls here
// run on its UI thread, including queued rumble and motion feedback.
#include <switch.h>
#include <string.h>

typedef struct {
    u64 buttons;
    s32 sticks[4];
    u32 device;
    u8 level, powered, charging, motion;
    float accel[3], gyro[3];
} PadSample;

_Static_assert(sizeof(PadSample) == 56, "Rust Raw ABI");

static const HidNpadIdType ids[] = {
    HidNpadIdType_Handheld, HidNpadIdType_No1, HidNpadIdType_No2,
    HidNpadIdType_No3, HidNpadIdType_No4, HidNpadIdType_No5,
};
enum { ID_COUNT = sizeof(ids) / sizeof(ids[0]) };

typedef struct {
    u32 token;
    HidNpadStyleTag style;
    bool right_only, retiring;
    HidSixAxisSensorHandle sensor;
    bool attempted, running, have_sample;
    u64 last;
    HidVibrationDeviceHandle handles[2];
    s32 motors;
    bool vibrating;
} Device;

static PadState pads[ID_COUNT];
static Device devices[ID_COUNT];
static u32 generation;

Result artemis_pad_open(void) {
    Result rc = hidSetSupportedNpadIdType(ids, ID_COUNT);
    if (R_FAILED(rc)) return rc;
    memset(devices, 0, sizeof(devices));
    for (unsigned i = 0; i < ID_COUNT; ++i)
        padInitialize(&pads[i], ids[i]);
    return 0;
}

static u16 louder(u16 a, u16 b) {
    return a > b ? a : b;
}

Result artemis_pad_rumble(u32 device, u16 low, u16 high, u16 left, u16 right) {
    unsigned i = device & 0xff;
    bool active = low || high || left || right;
    // A retired token has already been stopped. Never address a replacement.
    if (!device || i >= ID_COUNT || devices[i].token != device)
        return active ? MAKERESULT(Module_Libnx, LibnxError_BadInput) : 0;
    Device *d = &devices[i];
    if (active && d->retiring) return MAKERESULT(Module_Libnx, LibnxError_BadInput);
    if (!active && !d->vibrating) return 0;
    if (!d->motors) {
        s32 n = (d->style == HidNpadStyleTag_NpadJoyLeft ||
                 d->style == HidNpadStyleTag_NpadJoyRight) ? 1 : 2;
        Result rc = hidInitializeVibrationDevices(d->handles, n, ids[i], d->style);
        if (R_FAILED(rc)) return rc;
        d->motors = n;
    }
    // Switch has no separate trigger motors. Fold each trigger into its side.
    HidVibrationValue values[2];
    for (s32 side = 0; side < d->motors; ++side) {
        u16 trigger = d->motors == 1 ? louder(left, right) : (side ? right : left);
        values[side] = (HidVibrationValue){
            .amp_low = louder(low, trigger) / 65535.f, .freq_low = 160.f,
            .amp_high = high / 65535.f, .freq_high = 320.f,
        };
    }
    Result rc = hidSendVibrationValues(d->handles, values, d->motors);
    if (R_SUCCEEDED(rc)) d->vibrating = active;
    return rc;
}

static Result stop(Device *d) {
    Result rc = artemis_pad_rumble(d->token, 0, 0, 0, 0);
    if (d->running) {
        Result sensor_rc = hidStopSixAxisSensor(d->sensor);
        if (R_SUCCEEDED(sensor_rc)) d->running = false;
        if (R_SUCCEEDED(rc)) rc = sensor_rc;
    }
    d->attempted = d->running;
    return rc;
}

Result artemis_pad_suspend(void) {
    Result first = 0;
    for (unsigned i = 0; i < ID_COUNT; ++i) {
        Result rc = stop(&devices[i]);
        if (R_SUCCEEDED(first)) first = rc;
    }
    return first;
}

void artemis_pad_close(void) {
    artemis_pad_suspend();
    // Restore the app's default handheld + player one configuration.
    hidSetSupportedNpadIdType(ids, 2);
}

static void motion(Device *d, HidNpadIdType id, PadSample *out) {
    if (!d->attempted) {
        d->attempted = true;
        HidSixAxisSensorHandle handles[2];
        s32 n = d->style == HidNpadStyleTag_NpadJoyDual ? 2 : 1;
        if (R_FAILED(hidGetSixAxisSensorHandles(handles, n, id, d->style))) return;
        d->sensor = handles[d->right_only ? 1 : 0];
        d->running = R_SUCCEEDED(hidStartSixAxisSensor(d->sensor));
    }
    if (!d->running) return;
    HidSixAxisSensorState state;
    if (!hidGetSixAxisSensorStates(d->sensor, &state, 1) ||
        !(state.attributes & HidSixAxisSensorAttribute_IsConnected) ||
        (d->have_sample && d->last == state.sampling_number)) return;
    d->have_sample = true;
    d->last = state.sampling_number;
    HidVector a = state.acceleration, g = state.angular_velocity;
    // Ignore the handheld's stationary placeholder until HID supplies data.
    if (id == HidNpadIdType_Handheld && !a.x && !a.y && (!a.z || a.z == -1.f)
        && !g.x && !g.y && !g.z) return;
    out->motion = 1;
    out->accel[0] = a.x;
    out->accel[1] = a.y;
    out->accel[2] = a.z;
    out->gyro[0] = g.x;
    out->gyro[1] = g.y;
    out->gyro[2] = g.z;
}

static HidPowerInfo power(HidNpadIdType id, HidNpadStyleTag style, u32 attrs) {
    HidPowerInfo info = {0};
    if (style == HidNpadStyleTag_NpadJoyDual) {
        HidPowerInfo right = {0};
        hidGetNpadPowerInfoSplit(id, &info, &right);
        bool l = attrs & HidNpadAttribute_IsLeftConnected;
        bool r = attrs & HidNpadAttribute_IsRightConnected;
        if (l != r) return l ? info : right;
        if (right.battery_level < info.battery_level) return right;
    } else {
        hidGetNpadPowerInfoSingle(id, &info);
    }
    return info;
}

u32 artemis_pad_sample(PadSample *out, u32 capacity) {
    u32 count = 0;
    for (unsigned i = 0; i < ID_COUNT; ++i) {
        PadState *pad = &pads[i];
        Device *d = &devices[i];
        padUpdate(pad);
        u32 style = padGetStyleSet(pad) & HidNpadStyleSet_NpadStandard;
        if (!padIsConnected(pad) || count >= capacity) style = 0;
        u32 attrs = padGetAttributes(pad);
        bool right_only = style == HidNpadStyleTag_NpadJoyDual &&
            !(attrs & HidNpadAttribute_IsLeftConnected) && (attrs & HidNpadAttribute_IsRightConnected);
        if (d->retiring || d->style != style || d->right_only != right_only) {
            // Retry even if the same style reconnects before the next frame.
            d->retiring = true;
            if (R_FAILED(stop(d))) continue;
            *d = (Device){ .style = style, .right_only = right_only };
            if (style) {
                if (++generation > 0xffffff) generation = 1;
                d->token = (generation << 8) | i;
            }
        }
        if (!style) continue;
        HidAnalogStickState l = padGetStickPos(pad, 0), r = padGetStickPos(pad, 1);
        HidPowerInfo battery = power(ids[i], style, attrs);
        PadSample *sample = &out[count++];
        *sample = (PadSample){
            .buttons = padGetButtons(pad),
            .sticks = { l.x, l.y, r.x, r.y },
            .device = d->token,
            .level = battery.battery_level,
            .powered = battery.is_powered,
            .charging = battery.is_charging,
        };
        motion(d, ids[i], sample);
    }
    return count;
}
