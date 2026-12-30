// One exclusive sampler. The UI opens/closes it and handles feedback.
// During presentation a scoped worker can borrow the entire sampler.
#include <switch.h>
#include <string.h>
#include <stddef.h>

// Match the fork's default in ArtemisPlatformFeatures.hpp.
#ifndef ARTEMIS_CLEAR_RUMBLE_ON_STREAM_START
#define ARTEMIS_CLEAR_RUMBLE_ON_STREAM_START 1
#endif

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
enum { ID_COUNT = sizeof(ids) / sizeof(ids[0]), STOP_RETRY_NS = 250000000 };

typedef struct {
    u32 token;
    HidNpadStyleTag style;
    u32 joy_sides;
    bool clear_on_attach;
    HidSixAxisSensorHandle sensor;
    bool attempted, running, have_sample;
    u64 last;
    HidVibrationDeviceHandle handles[2];
    s32 motors;
    bool vibrating;
    Result stop_error;
} Device;

typedef struct {
    u64 last;
    HidNpadCommonState earlier[16];
    u32 count;
    bool seen;
} PadHistory;
static PadHistory history[ID_COUNT];
static Device devices[ID_COUNT];
// One failed retirement per physical ID. Replacement pads can report input,
// but cannot open another actuator or sensor until the old handles stop.
static Device retiring[ID_COUNT];
static u64 retry_at[ID_COUNT];
static bool first_sample;
static u32 generation;
static bool touch_enabled, mouse_enabled, keyboard_enabled;
static bool mouse_seen, keyboard_seen, touch_seen;
static u64 mouse_last, keyboard_last, touch_last;
// One exclusive owner. Keep libnx's 17 large touch records off the stack.
static HidTouchScreenState screens[17];
static size_t earlier_touches;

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
    mouse_seen = keyboard_seen = touch_seen = false;
    earlier_touches = 0;
    first_sample = true;
    memset(devices, 0, sizeof(devices));
    memset(history, 0, sizeof(history));
    return 0;
}

static u16 louder(u16 a, u16 b) {
    return a > b ? a : b;
}

static Result vibrate(Device *d, u16 low, u16 high, u16 left, u16 right) {
    unsigned i = d->token & 0xff;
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
    if (R_SUCCEEDED(rc)) d->vibrating = low || high || left || right;
    return rc;
}

Result artemis_pad_rumble(u32 device, u16 low, u16 high, u16 left, u16 right) {
    unsigned i = device & 0xff;
    bool active = low || high || left || right;
    // Cleanup of a retired token belongs to the shim. A queued stop for it
    // must never silence a later pulse on the replacement controller.
    if (!device || i >= ID_COUNT || devices[i].token != device || retiring[i].token)
        return active ? MAKERESULT(Module_Libnx, LibnxError_BadInput) : 0;
    Device *d = &devices[i];
    if (!active && !d->vibrating) return 0;
    // Rust retries rejected stops on each frame. Preserve the failure until
    // a retry is due. Suspend, hotplug and final shutdown bypass this delay.
    if (!active && R_FAILED(d->stop_error) && armGetSystemTick() < retry_at[i])
        return d->stop_error;
    Result rc = vibrate(d, low, high, left, right);
    if (R_SUCCEEDED(rc)) d->stop_error = 0;
    else if (!active) {
        d->stop_error = rc;
        retry_at[i] = armGetSystemTick() + armNsToTicks(STOP_RETRY_NS);
    }
    return rc;
}

static Result stop(Device *d) {
    Result rc = d->vibrating ? vibrate(d, 0, 0, 0, 0) : 0;
    if (d->running) {
        Result sensor_rc = hidStopSixAxisSensor(d->sensor);
        if (R_SUCCEEDED(sensor_rc)) d->running = false;
        if (R_SUCCEEDED(rc)) rc = sensor_rc;
    }
    d->attempted = d->running;
    return rc;
}

static Result pause_device(unsigned i) {
    Result rc = stop(&devices[i]);
    if (R_FAILED(rc)) {
        // Only a device with active handles can reach this branch. Acquisition
        // is disabled while retiring[i] is occupied, including across streams.
        retiring[i] = devices[i];
        devices[i] = (Device){0};
        retry_at[i] = armGetSystemTick() + armNsToTicks(STOP_RETRY_NS);
    }
    return rc;
}

static void retry_stop(unsigned i, bool force) {
    Device *old = &retiring[i];
    if (!old->token || (!force && armGetSystemTick() < retry_at[i])) return;
    if (R_SUCCEEDED(stop(old))) *old = (Device){0};
    else retry_at[i] = armGetSystemTick() + armNsToTicks(STOP_RETRY_NS);
}

Result artemis_pad_suspend(void) {
    artemis_pad_console_stop();
    memset(history, 0, sizeof(history));
    mouse_seen = keyboard_seen = touch_seen = false;
    earlier_touches = 0;
    Result first = 0;
    for (unsigned i = 0; i < ID_COUNT; ++i) {
        Result rc = pause_device(i);
        if (R_SUCCEEDED(first)) first = rc;
    }
    return first;
}

void artemis_pad_close(void) {
    artemis_pad_suspend();
    for (unsigned i = 0; i < ID_COUNT; ++i) {
        retry_stop(i, true);
        devices[i] = (Device){0};
    }
    // Match browser_pad_open's ID list and priority. Its Joy-Con modes
    // remain active across playback and are restored by browser_pad_close.
    const HidNpadIdType browser_ids[] = {HidNpadIdType_No1, HidNpadIdType_Handheld};
    hidSetSupportedNpadIdType(browser_ids, 2);
}

static void motion(Device *d, HidNpadIdType id, PadSample *out) {
    if (!d->attempted) {
        d->attempted = true;
        HidSixAxisSensorHandle handles[2];
        s32 n = d->style == HidNpadStyleTag_NpadJoyDual ? 2 : 1;
        if (R_FAILED(hidGetSixAxisSensorHandles(handles, n, id, d->style))) return;
        d->sensor = handles[d->joy_sides == HidNpadAttribute_IsRightConnected ? 1 : 0];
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

// Each player owns one Npad ID. Read its standard style directly so that
// buttons, sticks and the sampling number all refer to the same record.
static size_t npad(HidNpadIdType id, u32 style, HidNpadCommonState *out, size_t n) {
    switch (style) {
    case HidNpadStyleTag_NpadFullKey: return hidGetNpadStatesFullKey(id, out, n);
    case HidNpadStyleTag_NpadHandheld: return hidGetNpadStatesHandheld(id, out, n);
    case HidNpadStyleTag_NpadJoyDual: return hidGetNpadStatesJoyDual(id, out, n);
    case HidNpadStyleTag_NpadJoyLeft: return hidGetNpadStatesJoyLeft(id, out, n);
    case HidNpadStyleTag_NpadJoyRight: return hidGetNpadStatesJoyRight(id, out, n);
    default: return 0;
    }
}

static u32 joy_sides(u32 style, u32 attrs) {
    return style == HidNpadStyleTag_NpadJoyDual ?
        attrs & (HidNpadAttribute_IsLeftConnected | HidNpadAttribute_IsRightConnected) : 0;
}

// The usual poll needs just one record. After a gap, recover changes only
// if the ring still contains our last read and no disconnect or side change.
static void read_history(unsigned i, const HidNpadCommonState *current) {
    PadHistory *h = &history[i];
    const Device *d = &devices[i];
    u64 gap = current->sampling_number - h->last;
    h->count = 0;
    if (h->seen && gap > 1 && gap < 17) {
        HidNpadCommonState ring[17];
        size_t n = npad(ids[i], d->style, ring, 17);
        // A newer sample may have arrived since the first read. Leave it
        // for next time, and never replay an incomplete sequence.
        size_t start = 0;
        while (start < n && ring[start].sampling_number != current->sampling_number) ++start;
        if (start + gap < n && ring[start + gap].sampling_number == h->last) {
            for (size_t k = start + (size_t)gap - 1; k > start; --k) {
                const HidNpadCommonState *s = &ring[k];
                if (!(s->attributes & HidNpadAttribute_IsConnected) ||
                    joy_sides(d->style, s->attributes) != d->joy_sides ||
                    s->sampling_number != ring[k + 1].sampling_number + 1) {
                    h->count = 0;
                    break;
                }
                const HidNpadCommonState *prev = &ring[k + 1];
                if (s->buttons != prev->buttons ||
                    s->analog_stick_l.x != prev->analog_stick_l.x ||
                    s->analog_stick_l.y != prev->analog_stick_l.y ||
                    s->analog_stick_r.x != prev->analog_stick_r.x ||
                    s->analog_stick_r.y != prev->analog_stick_r.y)
                    h->earlier[h->count++] = *s;
            }
        }
    }
    h->last = current->sampling_number;
    h->seen = true;
}

static PadSample controls(const Device *d, const HidNpadCommonState *state) {
    HidAnalogStickState l = state->analog_stick_l, r = state->analog_stick_r;
    return (PadSample){
        .buttons = state->buttons,
        .sticks = { l.x, l.y, r.x, r.y },
        .device = d->token,
        // A JoyDual missing its other half still uses the full layout.
        .single_joycon = d->style == HidNpadStyleTag_NpadJoyLeft ||
                         d->style == HidNpadStyleTag_NpadJoyRight,
    };
}

u32 artemis_pad_previous(u32 device, u32 index, PadSample *out) {
    unsigned i = device & 0xff;
    if (!device || i >= ID_COUNT || devices[i].token != device || index >= history[i].count)
        return 0;
    *out = controls(&devices[i], &history[i].earlier[index]);
    return 1;
}

u32 artemis_pad_sample(PadSample *out, u32 capacity) {
    u32 count = 0;
    for (unsigned i = 0; i < ID_COUNT; ++i) {
        Device *d = &devices[i];
        HidNpadCommonState state = {0};
        // Match libnx padUpdate: handheld has a dedicated ring. For player
        // IDs prefer FullKey, then JoyDual, JoyLeft and JoyRight in bit order.
        u32 style = ids[i] == HidNpadIdType_Handheld ? HidNpadStyleTag_NpadHandheld :
            hidGetNpadStyleSet(ids[i]) & (HidNpadStyleSet_NpadStandard & ~HidNpadStyleTag_NpadHandheld);
        style &= 0u - style;
        if (count >= capacity || !npad(ids[i], style, &state, 1) ||
            !(state.attributes & HidNpadAttribute_IsConnected)) style = 0;
        u32 attrs = state.attributes;
        u32 sides = joy_sides(style, attrs);
        retry_stop(i, first_sample);
        if (d->style != style || d->joy_sides != sides) {
            pause_device(i);
            history[i] = (PadHistory){0};
            *d = (Device){ .style = style, .joy_sides = sides };
            if (style) {
                if (++generation > 0xffffff) generation = 1;
                d->token = (generation << 8) | i;
                // StreamingView clears pre-existing rumble at launch. The
                // Switch backend also clears each subsequent style change.
                d->clear_on_attach = !first_sample || ARTEMIS_CLEAR_RUMBLE_ON_STREAM_START;
            }
        }
        if (!style) continue;
        read_history(i, &state);
        HidPowerInfo battery = power(ids[i], style, attrs);
        PadSample *sample = &out[count++];
        *sample = controls(d, &state);
        sample->level = battery.battery_level;
        sample->powered = battery.is_powered;
        sample->charging = battery.is_charging;
        if (!retiring[i].token) {
            if (d->clear_on_attach) {
                // Best effort once. A pad without rumble must still work.
                d->clear_on_attach = false;
                vibrate(d, 0, 0, 0, 0);
            }
            motion(d, ids[i], sample);
        }
    }
    first_sample = false;
    return count;
}

// Mirrors Peripherals in peripherals.rs. libnx returns newest records first.
typedef struct {
    s32 dx, dy, wheel_x, wheel_y;
    u32 buttons;
} MouseRun;
typedef struct { u32 id, x, y; } Finger;
typedef struct { Finger touches[16]; u32 count; } TouchSnapshot;
_Static_assert(sizeof(TouchSnapshot) == 196, "Rust TouchSnapshot ABI");
typedef struct {
    struct { u64 bits[4], modifiers; } keys[17];
    Finger touches[16];
    s32 dx, dy, wheel_x, wheel_y;
    u32 buttons, key_count, touch_count, previous_count;
    MouseRun previous[16];
} Peripherals;
_Static_assert(sizeof(MouseRun) == 20 && offsetof(Peripherals, previous) == 904 &&
               sizeof(Peripherals) == 1224, "Rust Peripherals ABI");

// A wheel report can already be in high-resolution units. Bound each
// sample before coalescing so the Rust adapter scales each tick only once.
static s32 wheel_tick(s32 delta) {
    return (delta > 0) - (delta < 0);
}

static s32 sum_delta(s32 a, s32 b) {
    s64 sum = (s64)a + b;
    return sum > INT32_MAX ? INT32_MAX : sum < INT32_MIN ? INT32_MIN : (s32)sum;
}

static u32 contacts(const HidTouchScreenState *screen, Finger *out) {
    u32 count = 0;
    for (s32 i = 0; i < screen->count && i < 16; ++i) {
        const HidTouchState *t = &screen->touches[i];
        if (t->attributes & HidTouchAttribute_End) continue;
        out[count++] = (Finger){t->finger_id, t->x, t->y};
    }
    return count;
}

// Chronological, excluding screens[0] which is already in Peripherals.
// A snapshot with zero contacts signals a lift, distinct from no history.
u32 artemis_pad_previous_touch(u32 index, TouchSnapshot *out) {
    if (index >= earlier_touches) return 0;
    out->count = contacts(&screens[earlier_touches - index], out->touches);
    return 1;
}

void artemis_pad_peripherals(Peripherals *out) {
    memset(out, 0, sizeof(*out));
    size_t total = touch_enabled ? hidGetTouchScreenStates(screens, 17) : 0;
    earlier_touches = 0;
    if (total) {
        out->touch_count = contacts(&screens[0], out->touches);
        while (touch_seen && earlier_touches + 1 < total &&
               screens[earlier_touches + 1].sampling_number > touch_last)
            ++earlier_touches;
        touch_last = screens[0].sampling_number;
    }
    touch_seen = total != 0;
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
        size_t fresh = 0;
        while (mouse_seen && fresh < n && mouse[fresh].sampling_number > mouse_last &&
               (mouse[fresh].attributes & HidMouseAttribute_IsConnected))
            ++fresh;
        // Coalesce motion only while the buttons are unchanged. The 17-slot
        // ring has at most 16 earlier runs and one final (current) run.
        if (fresh) out->buttons = mouse[fresh - 1].buttons;
        while (fresh) {
            const HidMouseState *m = &mouse[--fresh];
            if (out->buttons != m->buttons) {
                out->previous[out->previous_count++] = (MouseRun){
                    out->dx, out->dy, out->wheel_x, out->wheel_y, out->buttons};
                out->buttons = m->buttons;
                out->dx = out->dy = out->wheel_x = out->wheel_y = 0;
            }
            out->dx = sum_delta(out->dx, m->delta_x);
            out->dy = sum_delta(out->dy, m->delta_y);
            // Match Borealis SwitchInputManager: HID X is vertical, Y is horizontal.
            out->wheel_x += wheel_tick(m->wheel_delta_y);
            out->wheel_y += wheel_tick(m->wheel_delta_x);
        }
        mouse_last = mouse[0].sampling_number;
        mouse_seen = true;
    } else {
        mouse_seen = false;
    }
}
