// Desktop C11. Compile twice with this directory on the include path and
// ARTEMIS_CLEAR_RUMBLE_ON_STREAM_START set to 0 and 1. Keep asserts enabled.
#include "../../native/pad.c"
#ifdef NDEBUG
#error These tests require assertions
#endif
static PadSample out[5];
static const u32 pad_id = HidNpadIdType_No1;

static u32 one(void) {
    assert(artemis_pad_sample(out, 5) == 1);
    assert(out[0].device != 0);
    return out[0].device;
}

static void pulse(u32 token) {
    assert(!artemis_pad_rumble(token, 30000, 50000, 0, 0));
    assert(sends && log_events[sends - 1].active);
}

static void neutral(u32 index, u32 id, u32 style, s32 count) {
    assert(index < sends);
    Output event = log_events[index];
    assert(!event.active && event.count == count);
    assert(event.first.id == id && event.first.style == style);
}

static void start_and_handoff(void) {
    const u32 handheld = HidNpadIdType_Handheld;
    physical[handheld].style = HidNpadStyleTag_NpadHandheld;
    physical[pad_id].style = HidNpadStyleTag_NpadFullKey;
    assert(!artemis_pad_open() && supported == 6);
    assert(artemis_pad_sample(out, 5) == 2);
    u32 old = out[0].device, survivor = out[1].device;
    u32 initial = sends;
    if (ARTEMIS_CLEAR_RUMBLE_ON_STREAM_START) {
        assert(initial == 2);
        neutral(0, handheld, HidNpadStyleTag_NpadHandheld, 2);
        neutral(1, pad_id, HidNpadStyleTag_NpadFullKey, 2);
    } else {
        assert(initial == 0 && !initializations);
    }
    assert(artemis_pad_sample(out, 5) == 2 && sends == initial);
    pulse(old);
    physical[handheld].style = 0;
    assert(one() == survivor);
    neutral(initial + 1, handheld, HidNpadStyleTag_NpadHandheld, 2);
    assert(artemis_pad_rumble(old, 100, 0, 0, 0));
    assert(!artemis_pad_rumble(old, 0, 0, 0, 0));
    assert(sends == initial + 2);
    pulse(survivor);
    physical[pad_id].style = HidNpadStyleTag_NpadJoyRight;
    u32 right = one();
    assert(right != survivor && out[0].single_joycon);
    neutral(initial + 3, pad_id, HidNpadStyleTag_NpadFullKey, 2);
    neutral(initial + 4, pad_id, HidNpadStyleTag_NpadJoyRight, 1);
    assert(log_events[initial + 4].first.side == 1);
    assert(artemis_pad_rumble(survivor, 0, 0, 65535, 0));
    pulse(right);
    assert(!artemis_pad_suspend());
    neutral(initial + 6, pad_id, HidNpadStyleTag_NpadJoyRight, 1);
    artemis_pad_close();
    assert(supported == 2 && sends == initial + 7);
}

static void joycon_handoff_and_stop_backoff(void) {
    u32 both = HidNpadAttribute_IsLeftConnected | HidNpadAttribute_IsRightConnected;
    physical[pad_id] = (Physical){HidNpadStyleTag_NpadJoyDual, both, 1};
    assert(!artemis_pad_open());
    u32 pair = one();
    pulse(pair);
    physical[pad_id].attrs = HidNpadAttribute_IsLeftConnected;
    u32 sent = sends, left = one();
    assert(left != pair && !out[0].single_joycon && started.side == 0);
    neutral(sent, pad_id, HidNpadStyleTag_NpadJoyDual, 2);
    pulse(left);
    sent = sends;
    assert(!artemis_pad_rumble(pair, 0, 0, 0, 0) && sends == sent);
    fail_neutral = true;
    for (int i = 0; i < 50; ++i) assert(artemis_pad_rumble(left, 0, 0, 0, 0));
    assert(sends == sent + 1);
    tick += armNsToTicks(250000000);
    fail_neutral = false;
    assert(!artemis_pad_rumble(left, 0, 0, 0, 0));
    neutral(sent + 1, pad_id, HidNpadStyleTag_NpadJoyDual, 2);
    physical[pad_id].attrs = both;
    assert(one() != left && started.side == 0);
    artemis_pad_close();
}

static void failed_close_and_reopen(void) {
    physical[pad_id].style = HidNpadStyleTag_NpadJoyDual;
    physical[pad_id].attrs = HidNpadAttribute_IsRightConnected;
    assert(!artemis_pad_open());
    u32 old = one();
    assert(started.side == 1);
    pulse(old);
    fail_neutral = fail_sensor_stop = true;
    artemis_pad_close();
    assert(supported == 2);
    physical[pad_id] = (Physical){HidNpadStyleTag_NpadFullKey, 0, 123};
    assert(!artemis_pad_open());
    u32 before = starts;
    u32 fresh = one();
    // Failed cleanup cannot hide button input or let two generations
    // drive the same actuator. Repeated polls at one time must not retry.
    assert(fresh != old && out[0].buttons == 123);
    assert(starts == before);
    assert(artemis_pad_rumble(fresh, 10, 0, 0, 0));
    u32 sent = sends, attempts = stops;
    for (int i = 0; i < 300; ++i) assert(one() == fresh);
    assert(sends == sent && stops == attempts);
    tick += armNsToTicks(250000000);
    fail_neutral = false;
    assert(one() == fresh && starts == before);
    neutral(sent, pad_id, HidNpadStyleTag_NpadJoyDual, 2);
    assert(stopped.side == 1 && stopped.style == HidNpadStyleTag_NpadJoyDual);
    tick += armNsToTicks(250000000);
    fail_sensor_stop = false;
    assert(one() == fresh && starts == before + 1);
    assert(started.style == HidNpadStyleTag_NpadFullKey);
    assert(sends == sent + 1 + ARTEMIS_CLEAR_RUMBLE_ON_STREAM_START);
    assert(artemis_pad_rumble(old, 20, 0, 0, 0));
    pulse(fresh);
    artemis_pad_close();
    neutral(sends - 1, pad_id, HidNpadStyleTag_NpadFullKey, 2);
}

static void unsupported_pad(void) {
    physical[pad_id].style = HidNpadStyleTag_NpadFullKey;
    unsupported = true;
    assert(!artemis_pad_open());
    u32 before = initializations, sent = sends;
    u32 pad = one();
    for (int i = 0; i < 300; ++i) assert(one() == pad);
    assert(initializations == before + ARTEMIS_CLEAR_RUMBLE_ON_STREAM_START);
    assert(artemis_pad_rumble(pad, 0, 0, 1000, 3000));
    assert(sends == sent);
    artemis_pad_close();
}

static void mouse_history(void) {
    Peripherals frame;
    assert(!artemis_pad_open());
    assert(mouse_enabled && !keyboard_enabled && !touch_enabled);
    mouse_samples = 17;
    for (size_t i = 0; i < mouse_samples; ++i)
        mouse_ring[i] = (HidMouseState){.sampling_number = 40 - i,
            .attributes = HidMouseAttribute_IsConnected, .delta_x = 9};
    artemis_pad_peripherals(&frame);
    assert(!frame.previous_count && !frame.dx);
    // Two held samples between polls, followed by an up and a wheel tick.
    for (size_t i = 0; i < mouse_samples; ++i) mouse_ring[i].sampling_number += 3;
    mouse_ring[1].buttons = mouse_ring[2].buttons = 1;
    mouse_ring[2].wheel_delta_y = 1;
    mouse_ring[1].wheel_delta_y = 120; // Two horizontal ticks while held.
    mouse_ring[0].wheel_delta_x = -120; // One vertical tick after release.
    artemis_pad_peripherals(&frame);
    assert(frame.previous_count == 1 && frame.previous[0].buttons == 1);
    assert(frame.previous[0].dx == 18 && frame.previous[0].wheel_y == 0);
    assert(frame.previous[0].wheel_x == 2);
    assert(!frame.buttons && frame.dx == 9 && !frame.wheel_x && frame.wheel_y == -1);
    artemis_pad_peripherals(&frame);
    assert(!frame.previous_count && !frame.dx && !frame.wheel_x && !frame.wheel_y);
    // Multiple fresh reports still count separately, even in one poll.
    for (size_t i = 0; i < mouse_samples; ++i) {
        mouse_ring[i].sampling_number += 3;
        mouse_ring[i].buttons = 0;
        mouse_ring[i].wheel_delta_y = 0;
        mouse_ring[i].wheel_delta_x = i < 3 ? 120 : 0;
    }
    artemis_pad_peripherals(&frame);
    assert(!frame.previous_count && frame.wheel_y == 3);
    for (size_t i = 0; i < mouse_samples; ++i) {
        mouse_ring[i].sampling_number += 17;
        mouse_ring[i].buttons = (u32)(i % 2);
    }
    artemis_pad_peripherals(&frame);
    assert(frame.previous_count == 16 && !frame.buttons);
    for (u32 i = 0; i < 16; ++i)
        assert(frame.previous[i].buttons == i % 2 && frame.previous[i].dx == 9);
    assert(!artemis_pad_suspend());
    mouse_ring[0].sampling_number += 2;
    mouse_ring[1].sampling_number += 2;
    artemis_pad_peripherals(&frame);
    assert(!frame.previous_count && !frame.dx && !frame.wheel_y);
    artemis_pad_close();
}

static void touch_history(void) {
    Peripherals frame;
    TouchSnapshot old;
    enable_touch = true;
    assert(!artemis_pad_open());
    assert(touch_enabled && !keyboard_enabled);
    touch_samples = 17;
    for (size_t i = 0; i < touch_samples; ++i)
        touch_ring[i] = (HidTouchScreenState){.sampling_number = 60 - i,
            .count = 1, .touches = {{.finger_id = 9, .x = (u32)i, .y = 80}}};
    artemis_pad_peripherals(&frame);
    assert(frame.touch_count == 1 && !artemis_pad_previous_touch(0, &old));
    for (size_t i = 0; i < touch_samples; ++i) touch_ring[i].sampling_number += 4;
    touch_ring[3].touches[0].attributes = HidTouchAttribute_End;
    touch_ring[0].count = 0;
    artemis_pad_peripherals(&frame);
    assert(frame.touch_count == 0);
    assert(artemis_pad_previous_touch(0, &old) && old.count == 0);
    assert(artemis_pad_previous_touch(1, &old) && old.count == 1);
    assert(old.touches[0].id == 9 && old.touches[0].x == 2 && old.touches[0].y == 80);
    assert(artemis_pad_previous_touch(2, &old) && old.touches[0].x == 1);
    assert(!artemis_pad_previous_touch(3, &old));
    artemis_pad_peripherals(&frame);
    assert(!artemis_pad_previous_touch(0, &old));
    for (size_t i = 0; i < touch_samples; ++i) touch_ring[i].sampling_number += 17;
    artemis_pad_peripherals(&frame);
    assert(artemis_pad_previous_touch(0, &old) && old.touches[0].x == 16);
    assert(artemis_pad_previous_touch(15, &old) && old.touches[0].x == 1);
    assert(!artemis_pad_previous_touch(16, &old));
    assert(!artemis_pad_suspend());
    assert(!artemis_pad_previous_touch(0, &old));
    for (size_t i = 0; i < touch_samples; ++i) touch_ring[i].sampling_number += 17;
    artemis_pad_peripherals(&frame);
    assert(!artemis_pad_previous_touch(0, &old));
    artemis_pad_close();
    enable_touch = false;
}

static void button_history(void) {
    const u64 y = 1u << 3;
    physical[pad_id].style = HidNpadStyleTag_NpadFullKey;
    assert(!artemis_pad_open());
    pad_samples = 5;
    for (size_t i = 0; i < pad_samples; ++i)
        pad_ring[i] = (HidNpadCommonState){ .sampling_number = 10 - i,
            .buttons = y, .attributes = HidNpadAttribute_IsConnected };
    u32 token = one();
    PadSample old;
    assert(!artemis_pad_previous(token, 0, &old));
    // Y held at both polls, with two releases and a press in between.
    for (size_t i = 0; i < pad_samples; ++i) pad_ring[i].sampling_number += 4;
    pad_ring[1].buttons = pad_ring[3].buttons = 0;
    assert(one() == token && out[0].buttons == y);
    assert(artemis_pad_previous(token, 0, &old) && !old.buttons);
    assert(artemis_pad_previous(token, 1, &old) && old.buttons == y);
    assert(artemis_pad_previous(token, 2, &old) && !old.buttons);
    assert(!artemis_pad_previous(token, 3, &old));
    assert(one() == token && !artemis_pad_previous(token, 0, &old));
    // A flick on each stick returns to center before the next poll.
    for (size_t i = 0; i < pad_samples; ++i) {
        pad_ring[i].sampling_number += 4;
        pad_ring[i].buttons = y;
    }
    pad_ring[2].analog_stick_l = (HidAnalogStickState){32767, -12000};
    pad_ring[2].analog_stick_r = (HidAnalogStickState){-32768, 18000};
    assert(one() == token && !out[0].sticks[0] && !out[0].sticks[3]);
    assert(artemis_pad_previous(token, 0, &old) && old.device == token);
    assert(old.sticks[0] == 32767 && old.sticks[1] == -12000);
    assert(old.sticks[2] == -32768 && old.sticks[3] == 18000);
    assert(artemis_pad_previous(token, 1, &old) && !old.sticks[0] && !old.sticks[3]);
    assert(!artemis_pad_previous(token, 2, &old));
    // A ring overrun must not replay an old flick.
    for (size_t i = 0; i < pad_samples; ++i) pad_ring[i].sampling_number += 18;
    assert(one() == token && !artemis_pad_previous(token, 0, &old));
    // Ignore history if a disconnect or a pause interrupted the sequence.
    for (size_t i = 0; i < pad_samples; ++i) pad_ring[i].sampling_number += 4;
    pad_ring[2].attributes = 0;
    assert(one() == token && !artemis_pad_previous(token, 0, &old));
    pad_ring[2].attributes = HidNpadAttribute_IsConnected;
    assert(!artemis_pad_suspend());
    for (size_t i = 0; i < pad_samples; ++i) pad_ring[i].sampling_number += 4;
    assert(one() == token && !artemis_pad_previous(token, 0, &old));
    artemis_pad_close();
    pad_samples = 0;
    physical[pad_id] = (Physical){0};
}

int main(void) {
    touch_history();
    mouse_history();
    start_and_handoff();
    joycon_handoff_and_stop_backoff();
    failed_close_and_reopen();
    button_history();
    unsupported_pad();
    return 0;
}
