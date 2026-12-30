use crate::{
    controls::{Capture, Virtual},
    stream_input,
    usb::Usb,
    Backend, Keys, Pads, Sample,
};
use artemis_input::{
    Contact, Event, Gesture, MouseSettings, PointerMode, TouchContext, TouchPhase, TouchProfile,
};
use artemis_stream::{Controller, Input};
use std::collections::{BTreeMap, BTreeSet};

/// Physical screen coordinates in libnx's 1280 x 720 space.
#[repr(C)]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Finger {
    pub id: u32,
    pub x: u32,
    pub y: u32,
}

impl Finger {
    fn normalized(self) -> [f32; 2] {
        [
            self.x.min(1280) as f32 / 1280.,
            self.y.min(720) as f32 / 720.,
        ]
    }
}

/// An earlier touch sample. Empty contact lists carry release edges.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct TouchSnapshot {
    pub touches: [Finger; 16],
    pub count: u32,
}
const _: () = assert!(std::mem::size_of::<TouchSnapshot>() == 196);

impl TouchSnapshot {
    fn contacts(&self) -> &[Finger] {
        &self.touches[..(self.count as usize).min(self.touches.len())]
    }
}

/// Consecutive samples under the same physical button mask.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct MouseRun {
    pub movement: [i32; 2],
    pub wheel: [i32; 2],
    pub buttons: u32,
}

/// Current contacts and final mouse run, plus chronological HID history.
/// Buttons use the libnx bitmask (left 1, right 2, middle 4, forward 8, back 16).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct Peripherals {
    pub keys: [Keys; 17],
    pub touches: [Finger; 16],
    pub movement: [i32; 2],
    pub wheel: [i32; 2],
    pub buttons: u32,
    pub key_count: u32,
    pub touch_count: u32,
    pub previous_count: u32,
    pub previous: [MouseRun; 16],
}
const _: () = {
    assert!(std::mem::size_of::<MouseRun>() == 20);
    assert!(std::mem::offset_of!(Peripherals, previous) == 904);
    assert!(std::mem::size_of::<Peripherals>() == 1224);
};

impl Peripherals {
    fn contacts(&self) -> &[Finger] {
        &self.touches[..(self.touch_count as usize).min(self.touches.len())]
    }
}

pub struct FrameOptions<'a> {
    pub touch: TouchContext,
    /// Validated virtual layout, in normalized local coordinates.
    pub profile: Option<&'a TouchProfile>,
    pub portrait: bool,
    /// Reserve two non-control fingers for local zoom and pan.
    pub pinch: bool,
    pub map: &'a dyn Fn([f32; 2]) -> Option<[f32; 2]>,
    pub rotate: &'a dyn Fn([f32; 2]) -> [f32; 2],
}

impl Default for FrameOptions<'_> {
    fn default() -> Self {
        Self {
            touch: TouchContext::default(),
            profile: None,
            portrait: false,
            pinch: false,
            map: &Some,
            rotate: &std::convert::identity,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum LocalEvent {
    Gesture(Gesture),
    /// Incremental distance ratio, with normalized previous/current centers.
    Pinch {
        scale: f32,
        previous: [f32; 2],
        center: [f32; 2],
    },
}

/// Merge only already-quantized pan events. Mouse retains its subpixel
/// remainder. Retry rejected motion only for the same uninterrupted pan.
#[derive(Default)]
struct Pan {
    delta: [i16; 2],
    rejected: bool,
}

impl Pan {
    fn push(&mut self, dx: i16, dy: i16, send: &mut impl FnMut(Input) -> bool) -> bool {
        let [x, y] = self.delta;
        if let (Some(x), Some(y)) = (x.checked_add(dx), y.checked_add(dy)) {
            self.delta = [x, y];
        } else if self.flush(send) {
            self.delta = [dx, dy];
        } else {
            // Under sustained backpressure keep at most one packet. Never
            // leak unsent whole pixels back to Mouse's shared accumulator.
            self.delta = [x.saturating_add(dx), y.saturating_add(dy)];
            return false;
        }
        true
    }

    fn finish(&mut self, send: &mut impl FnMut(Input) -> bool) -> bool {
        // A release may use reserved capacity even when motion was refused.
        // Never move the cursor after a drop or block that release on retry.
        let delivered = self.flush(send);
        *self = Self::default();
        delivered
    }

    fn flush(&mut self, send: &mut impl FnMut(Input) -> bool) -> bool {
        let [x, y] = self.delta;
        if self.rejected || ((x != 0 || y != 0) && !send(Input::MouseMove(x, y))) {
            self.rejected = true;
            return false;
        }
        self.delta = [0; 2];
        true
    }
}

#[derive(Default)]
pub(crate) struct State {
    pan: Pan,
    usb: Usb,
    active: BTreeMap<u32, Finger>,
    pending: BTreeMap<u32, (Finger, TouchPhase)>,
    ignored: BTreeSet<u32>,
    captures: BTreeMap<u32, Capture>,
    pinching: bool,
    mouse_assist: bool,
    pair: Option<[Finger; 2]>,
    previous: Option<(PointerMode, bool, bool, bool, bool, bool)>,
    // Preserve both sides of the last accepted merge. The physical
    // controller suppresses unchanged reports even if the virtual pad moved.
    base: Option<(Controller, Controller)>,
    // Device and exclusive deadline. Pause/release clears the pulse.
    system_guide: Option<(u32, u64)>,
    synthetic: bool,
}

impl State {
    pub fn count(&self, physical: usize) -> usize {
        physical.max(usize::from(self.synthetic))
    }

    pub(super) fn observe_lifts(&mut self, raw: &Peripherals) {
        self.retain_held(raw.contacts());
    }

    fn retain_held(&mut self, points: &[Finger]) {
        self.ignored.retain(|id| points.iter().any(|p| p.id == *id));
    }

    pub fn released(&mut self, count: usize, raw: &Peripherals) {
        let neutral = Controller {
            active_mask: artemis_input::connected_mask(count),
            ..Default::default()
        };
        let mut ignored = std::mem::take(&mut self.ignored);
        ignored.extend(self.active.keys().chain(self.captures.keys()).copied());
        if self.pinching {
            // The pinch keeps all free touches local until the last lift.
            // The tracking pair is absent with one or three fingers down.
            ignored.extend(raw.contacts().iter().map(|p| p.id));
        }
        *self = Self {
            ignored,
            synthetic: self.synthetic,
            base: (count > 0).then_some((neutral, neutral)),
            ..Default::default()
        };
        self.observe_lifts(raw);
    }

    fn pinch(&mut self, points: &[Finger], local: &mut impl FnMut(LocalEvent)) {
        let [a, b] = points else {
            self.pair = None;
            return;
        };
        let Some([old_a, old_b]) = self.pair.replace([*a, *b]) else {
            return;
        };
        if (old_a.id, old_b.id) != (a.id, b.id) {
            return;
        }
        let span = |a: Finger, b: Finger| {
            let [x, y] = a.normalized();
            let [u, v] = b.normalized();
            ((x - u) * 1280.).hypot((y - v) * 720.)
        };
        let center = |a: Finger, b: Finger| {
            let [x, y] = a.normalized();
            let [u, v] = b.normalized();
            [(x + u) * 0.5, (y + v) * 0.5]
        };
        let old = span(old_a, old_b);
        let new = span(*a, *b);
        let previous = center(old_a, old_b);
        let center = center(*a, *b);
        if old >= 1. && new >= 1. && (old != new || previous != center) {
            local(LocalEvent::Pinch {
                scale: new / old,
                previous,
                center,
            });
        }
    }
}

impl<B: Backend> Pads<B> {
    /// Sample and forward the entire frame, including USB and touch.
    pub fn poll_frame(
        &mut self,
        now_ms: u64,
        options: &FrameOptions<'_>,
        send: impl FnMut(Input) -> bool,
        local: impl FnMut(LocalEvent),
    ) -> bool {
        self.sample();
        self.submit_frame(now_ms, options, send, local)
    }

    /// Route a short OS shortcut through the same deduplicated, retryable
    /// controller reports as virtual Guide. Never invent a new player.
    pub fn pulse_guide(&mut self, now_ms: u64) {
        self.state.system_guide = self
            .samples()
            .first()
            .map(|s| (s.device, now_ms.saturating_add(100)));
    }

    /// Use after sample() if the UI needs to inspect or filter the frame.
    pub fn submit_frame(
        &mut self,
        now_ms: u64,
        options: &FrameOptions<'_>,
        mut send: impl FnMut(Input) -> bool,
        mut local: impl FnMut(LocalEvent),
    ) -> bool {
        let ctx = options.touch;
        if ctx.size.iter().any(|&s| s <= 0) {
            return false;
        }
        let mode = (
            ctx.pointer.mode,
            ctx.native_touch,
            ctx.keyboard_open,
            options.profile.is_some(),
            options.portrait,
            options.pinch,
        );
        if (self.release_pending || self.state.previous.is_some_and(|p| p != mode))
            && !self.pause(&mut send)
        {
            return false;
        }
        let replay = std::mem::take(&mut self.touch_history_pending)
            && !self.paused
            && self.state.previous == Some(mode)
            && !ctx.keyboard_open;
        self.state.previous = Some(mode);
        let raw = &self.peripherals;
        let state = &mut self.state;
        state.pan.rejected = false;
        let mut ok = state.pan.flush(&mut send);
        let mut emit = |event| stream_input(event).is_some_and(&mut send);
        let keyboard = &mut self.input.keyboard;
        // Expire shortcut modifiers before processing new USB presses.
        ok &= keyboard.poll(now_ms, &mut emit);
        if raw.key_count == 0 {
            ok &= state.usb.update(Keys::default(), keyboard, &mut emit);
        } else {
            let mut previous = None;
            for &keys in raw.keys.iter().take(raw.key_count as usize) {
                if previous != Some(keys) {
                    ok &= state.usb.update(keys, keyboard, &mut emit);
                    previous = Some(keys);
                }
            }
        }

        // History belongs only to uninterrupted gameplay. A local gesture can
        // transfer ownership to a menu before the newest sample in the ring.
        if replay {
            for index in 0..16 {
                let Some(snapshot) = self.backend.previous_touch(index) else {
                    break;
                };
                let mut opened = false;
                ok &= self.submit_contacts(
                    now_ms,
                    options,
                    Some(snapshot.contacts()),
                    &mut send,
                    |event| {
                        opened |= matches!(event, LocalEvent::Gesture(_));
                        local(event);
                    },
                );
                if opened {
                    return self.state.pan.finish(&mut send) && ok;
                }
            }
        }
        self.submit_contacts(now_ms, options, None, send, local) && ok
    }

    fn submit_contacts(
        &mut self,
        now_ms: u64,
        options: &FrameOptions<'_>,
        earlier: Option<&[Finger]>,
        mut send: impl FnMut(Input) -> bool,
        mut local: impl FnMut(LocalEvent),
    ) -> bool {
        let mut ctx = options.touch;
        ctx.controller_connected |= self.count > 0;
        let raw = &self.peripherals;
        let state = &mut self.state;
        let mut ok = true;
        let points = earlier.unwrap_or_else(|| raw.contacts());
        // Keep gesture detection sample-accurate. Only the final relative
        // packets of one uninterrupted Natural pan may share a send.
        let batch = ctx.pointer.mode == PointerMode::TrackpadNatural
            && !ctx.keyboard_open
            && matches!(points, [p] if state.active.len() == 1 && state.active.contains_key(&p.id))
            && state.captures.is_empty()
            && state.pending.is_empty()
            && (earlier.is_some()
                || (state.pan.delta != [0; 2]
                    && raw.previous_count == 0
                    && raw.movement == [0; 2]));
        if !batch {
            ok &= state.pan.finish(&mut send);
        }
        state.retain_held(points);
        state
            .captures
            .retain(|id, _| points.iter().any(|p| p.id == *id));
        let previous_captures = state.captures.len();
        let mut virtual_pad = Virtual::default();
        if let Some((device, deadline)) = state.system_guide {
            if now_ms < deadline && self.count > 0 && self.samples[0].device == device {
                virtual_pad.guide();
            } else {
                state.system_guide = None;
            }
        }
        let mut free = Vec::new();
        for &p in points {
            if state.ignored.contains(&p.id) {
                continue;
            }
            if let Some(profile) = options.profile.filter(|_| !ctx.keyboard_open) {
                if !state.active.contains_key(&p.id) && !state.pinching {
                    if let Some(hit) = profile.hit(options.portrait, p.normalized()) {
                        state.captures.entry(p.id).or_insert_with(|| hit.into());
                    }
                }
            }
            if let Some(&control) = state.captures.get(&p.id) {
                virtual_pad.apply(control, p.normalized());
            } else {
                free.push(p);
            }
        }
        free.sort_unstable_by_key(|p| p.id);
        free.dedup_by_key(|p| p.id);
        if free.is_empty() {
            state.pinching = false;
            state.pair = None;
        }
        if options.pinch
            && !ctx.keyboard_open
            && ctx.pointer.mode != PointerMode::Disabled
            && free.len() == 2
        {
            state.pinching = true;
        }
        let assist =
            !state.pinching && ctx.pointer.mode.mouse_assist(free.len(), ctx.keyboard_open);
        let mut ordered = true;
        let mut emit = |event| {
            if batch {
                if let Event::MouseMove(x, y) = event {
                    ordered &= state.pan.push(x, y, &mut send);
                    return true;
                }
                // Buttons, scroll and local actions are ordering barriers.
                ordered &= state.pan.finish(&mut send);
            }
            match event {
                Event::Gesture(g) => {
                    local(LocalEvent::Gesture(g));
                    true
                }
                _ => stream_input(event).is_some_and(&mut send),
            }
        };
        if earlier.is_none() {
            let pad = self
                .samples
                .first()
                .filter(|_| self.count != 0 && assist)
                .map(|s| {
                    let mut pad = s.pad;
                    pad.buttons = pad.buttons.remap(&self.mapping.layout);
                    (pad, self.mapping.deadzones)
                });
            let mouse = &mut self.input.mouse;
            // During continuous mouse assist, ZL/ZR belong to the mouse.
            // Recover clicks without repeating USB deltas or stick scrolling.
            if assist && state.mouse_assist && self.pad_history_pending && self.count > 0 {
                let buttons = raw
                    .previous
                    .first()
                    .filter(|_| raw.previous_count > 0)
                    .map_or(raw.buttons, |run| run.buttons);
                let physical = [1, 4, 2].map(|bit| buttons & bit != 0);
                for mut old in
                    super::pad_history(&self.backend, self.samples[0].device, self.local_chords)
                {
                    old.buttons = old.buttons.remap(&self.mapping.layout);
                    old.left = [0.; 2];
                    old.right = [0.; 2];
                    ok &= mouse.stream(
                        physical,
                        Some((old, self.mapping.deadzones)),
                        ctx.mouse,
                        now_ms,
                        &mut emit,
                    );
                }
            }
            state.mouse_assist = assist;
            let mut run = |sample: MouseRun, pad| {
                let physical = [1, 4, 2].map(|bit| sample.buttons & bit != 0);
                ok &= mouse.stream(physical, pad, ctx.mouse, now_ms, &mut emit);
                // libnx: back is bit 4 (16), forward is bit 3 (8).
                let side = [16, 8].map(|bit| sample.buttons & bit != 0);
                ok &= mouse.side_buttons(side, &mut emit);
                if ctx.mouse.speed_percent == MouseSettings::DEFAULT_SPEED_PERCENT {
                    let [x, y] = (options.rotate)(sample.movement.map(|v| v as f32));
                    ok &= mouse.move_counts(x as i32, y as i32, &mut emit);
                } else {
                    let [x, y] =
                        (options.rotate)(sample.movement.map(|v| v as f32 * ctx.mouse.speed()));
                    ok &= mouse.movement(x, y, &mut emit);
                }
                if sample.wheel != [0, 0] {
                    let scale = f32::from(ctx.mouse.wheel_percent) / 100.;
                    let [x, y] = sample.wheel.map(|v| v as f32 * scale);
                    ok &= mouse.wheel(
                        x,
                        if ctx.mouse.invert_scroll { -y } else { y },
                        now_ms,
                        &mut emit,
                    );
                }
            };
            // Retain trigger ownership throughout, but sample stick scroll just
            // once per pad frame. Never replay menu clicks on resume.
            if !self.paused {
                let buttons_only = pad.map(|(mut p, dead)| {
                    p.left = [0.; 2];
                    p.right = [0.; 2];
                    (p, dead)
                });
                for &earlier in raw.previous.iter().take(raw.previous_count as usize) {
                    run(earlier, buttons_only);
                }
            }
            run(
                MouseRun {
                    movement: raw.movement,
                    wheel: raw.wheel,
                    buttons: raw.buttons,
                },
                pad,
            );
        }

        let mut contact = |p: Finger, phase| {
            let [x, y] = p.normalized();
            let c = Contact {
                id: p.id,
                phase,
                position: [x * ctx.size[0] as f32, y * ctx.size[1] as f32],
                mapped: (options.map)([x, y]),
            };
            self.input
                .contact(c, ctx, now_ms, options.rotate, &mut emit)
        };
        // End missing IDs before admitting new ones. Keep failed releases
        // until artemis-input has delivered the up or cancellation.
        let pinching = state.pinching;
        state.pending.retain(|_, (p, phase)| {
            let delivered = contact(*p, *phase);
            ok &= delivered;
            !delivered
        });
        state.active.retain(|id, p| {
            if !pinching && free.iter().any(|q| q.id == *id) {
                return true;
            }
            let phase = if pinching {
                TouchPhase::Cancel
            } else {
                TouchPhase::Up
            };
            if !contact(*p, phase) {
                state.pending.insert(*id, (*p, phase));
                ok = false;
            }
            false
        });
        if pinching {
            state.pinch(&free, &mut local);
        } else {
            for p in free {
                if state.pending.contains_key(&p.id) {
                    continue;
                }
                let phase = match state.active.get(&p.id) {
                    Some(old) if old == &p => continue,
                    Some(_) => TouchPhase::Move,
                    None => TouchPhase::Down,
                };
                if contact(p, phase) {
                    state.active.insert(p.id, p);
                } else {
                    ok = false;
                }
            }
            // A rejected Up is no longer a physical hold. Retry it before
            // interpreting the outstanding finger as a stationary grab.
            if earlier.is_none() && state.pending.is_empty() {
                ok &= self.input.poll_touch_hold(ctx, now_ms, &mut emit);
            }
        }
        ok &= ordered;
        if earlier.is_none() {
            ok &= state.pan.flush(&mut send);
        }
        // Pinches and virtual controls consume new contacts before Input::contact.
        if pinching || state.captures.len() > previous_captures {
            ok &= self
                .input
                .mouse
                .release_tap(|event| stream_input(event).is_some_and(&mut send));
        }
        // Earlier virtual presses merge against the last accepted controller,
        // without resampling physical controls, motion, USB, or battery state.
        if earlier.is_some() {
            return (options.profile.is_none() || self.refresh_virtual(virtual_pad, send)) && ok;
        }
        self.submit_merged(now_ms, assist, options.profile.is_some(), virtual_pad, send) && ok
    }

    fn submit_merged(
        &mut self,
        now_ms: u64,
        assist: bool,
        visible: bool,
        virtual_pad: Virtual,
        mut send: impl FnMut(Input) -> bool,
    ) -> bool {
        // A visible virtual pad supplies player one when no physical pad exists.
        let state = &mut self.state;
        let physical_count = self.count;
        state.synthetic = visible && self.count == 0;
        if state.synthetic {
            self.samples[0] = Sample::default();
            self.count = 1;
        }
        let mut base = state.base;
        let mut reported = false;
        let accepted = self.submit_controllers(now_ms, assist, |packet| {
            if let Input::Controller(c) = packet {
                if c.number == 0 {
                    reported = true;
                    let merged = if c.active_mask & 1 != 0 {
                        virtual_pad.merge(c)
                    } else {
                        c
                    };
                    if !send(Input::Controller(merged)) {
                        return false;
                    }
                    base = (c.active_mask & 1 != 0).then_some((c, merged));
                    return true;
                }
            }
            send(packet)
        });
        self.count = physical_count;
        self.state.base = base;
        (reported || self.refresh_virtual(virtual_pad, send)) && accepted
    }

    fn refresh_virtual(
        &mut self,
        virtual_pad: Virtual,
        mut send: impl FnMut(Input) -> bool,
    ) -> bool {
        if let Some((base, last)) = self.state.base {
            let merged = virtual_pad.merge(base);
            if merged != last && self.input.controllers.announced(0) {
                let ordered = self.state.pan.flush(&mut send);
                if !send(Input::Controller(merged)) {
                    return false;
                }
                self.state.base = Some((base, merged));
                return ordered;
            }
        }
        true
    }
}
