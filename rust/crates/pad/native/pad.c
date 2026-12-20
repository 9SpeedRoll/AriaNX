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
    u8 single_joycon;
} PadSample;

_Static_assert(sizeof(PadSample) == 64, "Rust Raw ABI");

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
static bool touch_enabled, mouse_enabled, keyboard_enabled;
static bool mouse_seen, keyboard_seen;
static u64 mouse_last, keyboard_last;

// The console fallback owns transfer memory from initialize to finalize.
// A failed finalize leaves ownership uncertain. Do not initialize it twice.
static bool console_running, console_usable = true;
typedef struct {
    u64 timestamp, number;
    float raw[10];
} ConsoleSample;
_Static_assert(sizeof(ConsoleSample) == 56, "Rust ConsoleSample ABI");

u32 artemis_pad_console_start(void) {
    if (console_running || !console_usable ||
        appletGetOperationMode() != AppletOperationMode_Handheld ||
        R_FAILED(hidInitializeSevenSixAxisSensor())) return 0;
    if (R_FAILED(hidStartSevenSixAxisSensor())) {
        console_usable = R_SUCCEEDED(hidFinalizeSevenSixAxisSensor());
        return 0;
    }
    console_running = true;
    return 1;
}

void artemis_pad_console_stop(void) {
    if (!console_running) return;
    hidStopSevenSixAxisSensor();
    console_usable = R_SUCCEEDED(hidFinalizeSevenSixAxisSensor());
    console_running = false;
}

u32 artemis_pad_console_read(ConsoleSample *out) {
    HidSevenSixAxisSensorState state = {0};
    size_t count = 0;
    if (!console_running || appletGetOperationMode() != AppletOperationMode_Handheld ||
        R_FAILED(hidGetSevenSixAxisSensorStates(&state, 1, &count)) || count != 1) return 0;
    out->timestamp = state.timestamp0;
    out->number = state.sampling_number;
    memcpy(out->raw, state.unk_x18, sizeof(out->raw));
    return 1;
}

// libnx hidInitialize{TouchScreen,Mouse,Keyboard} abort on service errors.
// Use the same Activate commands as hid.c with recoverable results instead.
static bool activate(u32 command) {
    u64 aruid = appletGetAppletResourceUserId();
    Result rc = serviceDispatchIn(hidGetServiceSession(), command, aruid, .in_send_pid = true);
    return R_SUCCEEDED(rc);
}

Result artemis_pad_open(void) {
    Result rc = hidSetSupportedNpadIdType(ids, ID_COUNT);
    if (R_FAILED(rc)) return rc;
    touch_enabled = activate(11);
    mouse_enabled = activate(21);
    keyboard_enabled = activate(31);
    mouse_seen = keyboard_seen = false;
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
    artemis_pad_console_stop();
    mouse_seen = keyboard_seen = false;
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
            // A JoyDual missing its other half still uses the full layout.
            .single_joycon = style == HidNpadStyleTag_NpadJoyLeft ||
                             style == HidNpadStyleTag_NpadJoyRight,
        };
        motion(d, ids[i], sample);
    }
    return count;
}

// Mirrors Peripherals in peripherals.rs. libnx returns newest records first.
typedef struct {
    struct { u64 bits[4], modifiers; } keys[17];
    struct { u32 id, x, y; } touches[16];
    s32 dx, dy, wheel_x, wheel_y;
    u32 buttons, key_count, touch_count;
} Peripherals;
_Static_assert(sizeof(Peripherals) == 904, "Rust Peripherals ABI");

static s32 sum_delta(s32 a, s32 b) {
    s64 sum = (s64)a + b;
    return sum > INT32_MAX ? INT32_MAX : sum < INT32_MIN ? INT32_MIN : (s32)sum;
}

void artemis_pad_peripherals(Peripherals *out) {
    memset(out, 0, sizeof(*out));
    HidTouchScreenState screen;
    if (touch_enabled && hidGetTouchScreenStates(&screen, 1)) {
        for (s32 i = 0; i < screen.count && i < 16; ++i) {
            const HidTouchState *t = &screen.touches[i];
            if (t->attributes & HidTouchAttribute_End) continue;
            u32 index = out->touch_count++;
            out->touches[index].id = t->finger_id;
            out->touches[index].x = t->x;
            out->touches[index].y = t->y;
        }
    }
    HidKeyboardState keys[17];
    size_t n = keyboard_enabled ? hidGetKeyboardStates(keys, 17) : 0;
    if (n) {
        // Always provide the current state so rejected key-downs can retry.
        size_t fresh = 1;
        while (keyboard_seen && fresh < n && keys[fresh].sampling_number > keyboard_last)
            ++fresh;
        while (fresh) {
            const HidKeyboardState *k = &keys[--fresh];
            u32 index = out->key_count++;
            memcpy(out->keys[index].bits, k->keys, sizeof(k->keys));
            out->keys[index].modifiers = k->modifiers;
        }
        keyboard_last = keys[0].sampling_number;
    }
    keyboard_seen = n != 0;

    HidMouseState mouse[17];
    n = mouse_enabled ? hidGetMouseStates(mouse, 17) : 0;
    if (n && (mouse[0].attributes & HidMouseAttribute_IsConnected)) {
        out->buttons = mouse[0].buttons;
        // Do not replay motion accumulated in menus or before stream start.
        for (size_t i = 0; mouse_seen && i < n && mouse[i].sampling_number > mouse_last; ++i) {
            if (!(mouse[i].attributes & HidMouseAttribute_IsConnected)) break;
            out->dx = sum_delta(out->dx, mouse[i].delta_x);
            out->dy = sum_delta(out->dy, mouse[i].delta_y);
            out->wheel_x = sum_delta(out->wheel_x, mouse[i].wheel_delta_x);
            out->wheel_y = sum_delta(out->wheel_y, mouse[i].wheel_delta_y);
        }
        mouse_last = mouse[0].sampling_number;
        mouse_seen = true;
    } else {
        mouse_seen = false;
    }
}
