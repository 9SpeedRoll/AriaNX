use super::*;
mod autosave;
#[cfg(not(target_os = "horizon"))]
mod benchmark_fixture;
mod display_sweep;
mod held;
#[cfg(not(target_os = "horizon"))]
mod previews;
#[cfg(not(target_os = "horizon"))]
mod results;
#[cfg(not(target_os = "horizon"))]
mod scroll;
use crate::control::Endpoint;
use artemis_input::{self as input, Button::*};
use artemis_pad::{Pads, Peripherals, Sample};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    sync::{Arc, Mutex},
    thread,
    time::Duration,
};

#[derive(Clone, Default)]
struct MockHost(Arc<Mutex<Vec<(String, thread::ThreadId)>>>);
impl Transport for MockHost {
    fn send(&self, _: &str, r: &artemis_host::Request) -> Result<Vec<u8>> {
        if r.path.starts_with("/serverinfo") {
            return Ok(br#"<root status_code="200"><appversion>7.1.0</appversion><GsVersion>Apollo</GsVersion>
            <PairStatus>1</PairStatus><currentgame>1</currentgame><state>BUSY</state>
            <ServerCodecModeSupport>1</ServerCodecModeSupport><Permission>0x130000</Permission>
            <ServerCommand>Custom</ServerCommand><ServerCommand>Restart server</ServerCommand></root>"#.to_vec());
        }
        assert!(r.https);
        self.0
            .lock()
            .unwrap()
            .push((r.path.clone(), thread::current().id()));
        assert!(r.path.starts_with("/actions/clipboard"));
        if let Some(text) = &r.body {
            assert_eq!(text, "edited");
            return Ok(vec![]);
        }
        Ok(b"fetched".to_vec())
    }
}

#[derive(Default, Clone)]
struct Device(
    Rc<Cell<Pad>>,
    Rc<Cell<Peripherals>>,
    Rc<Cell<input::Motors>>,
    Rc<Cell<usize>>,
);
impl Backend for Device {
    fn sample(&mut self, out: &mut [Sample; input::MAX_CONTROLLERS]) -> usize {
        self.3.set(self.3.get() + 1);
        out[0] = Sample {
            device: 256,
            pad: self.0.get(),
            ..Default::default()
        };
        1
    }
    fn peripherals(&mut self) -> Peripherals {
        self.1.get()
    }
    fn rumble(&mut self, _: u32, motors: input::Motors) -> bool {
        self.2.set(motors);
        true
    }
    fn suspend(&mut self) -> bool {
        true
    }
}

#[derive(Default)]
struct Sink {
    features: u32,
    packets: RefCell<Vec<Input>>,
    commands: RefCell<Vec<u8>>,
    block: Cell<bool>,
    events: RefCell<Vec<Event>>,
}
impl Queue for Sink {
    fn input(&self, p: Input) -> bool {
        if self.block.get() {
            return false;
        }
        self.packets.borrow_mut().push(p);
        true
    }
    fn server(&self, i: u8) -> bool {
        self.commands.borrow_mut().push(i);
        true
    }
    fn text(&self, _: String) -> bool {
        true
    }
    fn features(&self) -> u32 {
        self.features
    }
    fn events(&self) -> impl Iterator<Item = Event> + '_ {
        std::mem::take(&mut *self.events.borrow_mut()).into_iter()
    }
}

struct Rig {
    host: MockHost,
    menu: StreamMenu<MockHost>,
    pad: Device,
    input: PlayingInput<Device>,
    sink: Sink,
    now: u64,
}
impl Rig {
    fn new(s: Settings) -> Self {
        let profile = s.stream.clone();
        Self::with_profile(s, profile)
    }
    fn with_profile(mut s: Settings, profile: Profile) -> Self {
        if s.global.app_locale == "auto" {
            s.global.app_locale = "en-US".into();
        }
        let host = MockHost::default();
        let client = Endpoint::direct("test.invalid".parse().unwrap())
            .connect(host.clone())
            .unwrap();
        let menu = StreamMenu::new(&s, &profile, &client);
        let pad = Device::default();
        Self {
            host,
            menu,
            input: PlayingInput::new(Pads::new(pad.clone()), &s, &profile),
            pad,
            sink: Sink::default(),
            now: 0,
        }
    }
    fn frame(&mut self, keys: impl Into<Buttons>) -> Outcome {
        self.now += 10;
        self.pad.0.set(Pad {
            buttons: keys.into(),
            ..Default::default()
        });
        let capture = self.input.sample(self.now);
        self.menu.frame(
            &mut self.input,
            capture,
            &self.sink,
            self.now,
            Size::default(),
            Size::new(1280, 720),
        )
    }
    fn press(&mut self, key: Button) {
        self.frame([key]);
        self.frame([]);
    }
    fn activate(&mut self, a: Action) {
        let effects = self.menu.model.activate(a);
        self.menu
            .apply(effects, &mut self.input, &self.sink, self.now);
    }
    fn benchmark(&mut self) {
        self.menu.model.select_tab(Page::Performance);
        self.activate(Action::Open(Page::Benchmark));
    }
    fn wait_job(&mut self) {
        for _ in 0..500 {
            self.frame([]);
            if self.menu.worker.is_none() && self.menu.saves.idle() {
                return;
            }
            thread::sleep(Duration::from_millis(2));
        }
        panic!("worker did not finish");
    }
    fn focus_keyboard(&mut self) {
        for _ in 0..8 {
            if self.menu.model.focused() == Some(Action::Open(Page::Keyboard)) {
                break;
            }
            self.press(Down);
        }
        assert_eq!(
            self.menu.model.focused(),
            Some(Action::Open(Page::Keyboard))
        );
    }
    fn open(&mut self) {
        self.reopen(Page::Quick);
    }
    fn reopen(&mut self, expected: Page) {
        self.frame([Back, Start]);
        self.frame([Back, Start]);
        self.frame([]);
        assert_eq!(self.menu.model.page(), expected);
        assert!(!self.menu.gameplay_focus());
        assert!(self.menu.page().is_some());
    }
}

#[test]
fn stream_controls_follow_the_saved_theme_across_tabs() {
    use artemis_settings::Theme::*;
    for theme in [AriaDark, AriaLight, Pink, BorealisGrey, SwitchDark] {
        let mut settings = Settings::default();
        settings.global.theme = theme;
        let mut rig = Rig::new(settings);
        rig.open();
        assert_eq!(rig.menu.page().unwrap().theme, theme);
        rig.menu.model.select_tab(Page::Options);
        assert_eq!(rig.menu.page().unwrap().theme, theme);
    }
}

#[test]
fn volume_shortcuts_share_the_amplification_cap_and_persist_the_capped_value() {
    use crate::{hosts::Library, live_settings::LiveSettings};
    let home = std::env::temp_dir().join(format!("artemis-volume-{}", std::process::id()));
    std::fs::create_dir(&home).unwrap();
    let mut library = Library::open(&home).unwrap();
    library.settings.stream.volume = 95;
    library.settings.stream.volume_amplification = false;
    library
        .remember(artemis_library::Host {
            address: "test.invalid".into(),
            ..Default::default()
        })
        .unwrap();
    let mut pending = LiveSettings::new(&library, 0).unwrap();
    let mut r = Rig::new(library.settings.clone());
    r.menu.adjust_volume(5);
    r.menu.adjust_volume(5);
    assert!(!r.menu.visible());
    assert_eq!(r.menu.live().profile.volume, 100);
    r.open();
    r.press(Rb);
    r.activate(Action::Amplification);
    r.menu.adjust_volume(5);
    assert_eq!(r.menu.live().profile.volume, 105);
    r.activate(Action::Amplification);
    assert_eq!(r.menu.live().profile.volume, 100);
    assert!(!r.menu.live().profile.volume_amplification);
    let changes: Vec<_> = r.menu.changes().collect();
    assert_eq!(changes, [Action::Volume, Action::Amplification]);
    pending.record(changes.into_iter(), r.menu.live());
    pending.save(&mut library).unwrap();
    let saved = Library::open(&home).unwrap().settings.stream;
    assert_eq!(saved.volume, 100);
    assert!(!saved.volume_amplification);
    std::fs::remove_dir_all(home).unwrap();
}

#[test]
fn rotation_precedes_first_picture_and_recovery_requires_neutral_menu_input() {
    let mut s = Settings::default();
    s.display_rotation = 270;
    s.global.show_performance_tab = true;
    let mut r = Rig::new(s);
    assert_eq!(r.input.transform.rotation, Rotation::Deg270);
    assert!(r.menu.overlay().tabs().contains(&Page::Performance));
    r.menu.set_input_only();
    assert!(!r.menu.overlay().tabs().contains(&Page::Performance));
    assert!(!r.menu.overlay().caps.can_quit);
    r.open();
    r.menu.suspend_input(&mut r.input);
    r.frame([B]);
    assert!(r.menu.visible());
    r.frame([]);
    r.press(B);
    assert!(!r.menu.visible());
}

#[test]
fn sample_and_feedback_are_consumed_once() {
    let mut s = Settings::default();
    s.stream.rumble_force = 0.5;
    let mut r = Rig::new(s);
    r.frame([]);
    r.sink.events.borrow_mut().push(Event::Rumble {
        controller: 0,
        low: 240,
        high: 100,
    });
    r.frame([]);
    assert_eq!(r.pad.3.get(), 2);
    assert_eq!(r.pad.2.get().main, [120, 50]);
    assert!(r.sink.events.borrow().is_empty());
    r.open();
    assert_eq!(r.pad.2.get(), input::Motors::default());
}

#[test]
fn held_usb_escape_is_not_replayed_after_dismissal() {
    let mut r = Rig::new(Settings::default());
    let mut usb = Peripherals {
        key_count: 1,
        ..Default::default()
    };
    usb.keys[0].bits[0] = 1 << 41;
    r.pad.1.set(usb);
    r.frame([]);
    r.now += 2000;
    r.frame([]);
    assert_eq!(r.menu.model.page(), Page::Quick);
    r.press(B);
    r.now += 2500;
    r.frame([]);
    assert!(!r.menu.visible());
    let keys = r
        .sink
        .packets
        .borrow()
        .iter()
        .filter_map(|event| match event {
            Input::Key {
                code: 27, pressed, ..
            } => Some(*pressed),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(keys, [true, false]);
}

#[test]
fn emergency_chord_wins_over_menu_and_obeys_input_only_quit_policy() {
    for allowed in [false, true] {
        let mut s = Settings::default();
        s.stream.terminate_app_on_disconnect = true;
        let mut r = Rig::new(s);
        r.menu.set_quit_allowed(allowed);
        assert_eq!(
            r.frame([Lb, Rb, Back, Start]),
            Outcome::Disconnect { quit: allowed }
        );
        assert!(!r.menu.visible());
        r.menu.shutdown(|| {}).unwrap();
        assert!(r.host.0.lock().unwrap().is_empty());
    }
}

#[test]
fn quick_pinch_toggle_follows_touchscreen_and_keeps_its_value() {
    let mut r = Rig::new(Settings::default());
    r.open();
    let visible = |r: &Rig| {
        r.menu
            .page()
            .unwrap()
            .rows
            .iter()
            .any(|row| row.label == "Pinch to zoom")
    };
    assert!(!visible(&r));
    r.activate(Action::Pointer);
    assert!(visible(&r));
    assert!(!r.menu.live().pinch_to_zoom);
    r.activate(Action::PinchToZoom);
    assert!(r.menu.live().pinch_to_zoom);
    assert!(r.menu.changes().any(|a| a == Action::PinchToZoom));
    r.activate(Action::Pointer);
    assert!(!visible(&r));
    assert!(r.menu.live().pinch_to_zoom);
    r.activate(Action::PinchToZoom);
    assert!(r.menu.live().pinch_to_zoom);
}

#[test]
fn live_touch_gesture_and_pinch_use_playing_input_view() {
    let mut s = Settings::default();
    s.stream.keyboard_fingers = 2;
    let mut r = Rig::new(s);
    let mut sample = Peripherals {
        touch_count: 2,
        ..Default::default()
    };
    sample.touches[0] = artemis_pad::Finger {
        id: 1,
        x: 400,
        y: 360,
    };
    sample.touches[1] = artemis_pad::Finger {
        id: 2,
        x: 880,
        y: 360,
    };
    r.pad.1.set(sample);
    r.frame([]);
    assert_eq!(r.menu.model.page(), Page::Keyboard);
    r.pad.1.set(Peripherals::default());
    r.frame([]);
    // The non-focusable keyboard leaves B with the game.
    r.press(B);
    assert_eq!(r.menu.model.page(), Page::Keyboard);
    // A custom two-finger opener is not a three/four-finger dismissal.
    r.pad.1.set(sample);
    r.frame([]);
    assert!(r.menu.visible());
    r.pad.1.set(Peripherals::default());
    r.frame([]);
    let mut dismiss = key_touch(0, 0);
    dismiss.touches[0].x = 1200;
    dismiss.touches[0].y =
        artemis_overlay::keyboard::Grid::new(0, 0).rows[0][0].rect[1] as u32 - 24;
    r.pad.1.set(dismiss);
    r.frame([]);
    r.pad.1.set(Peripherals::default());
    r.frame([]);
    assert!(!r.menu.visible());
    r.input.pinch = true;
    r.pad.1.set(sample);
    r.frame([]);
    sample.touches[0].x = 160;
    sample.touches[1].x = 1120;
    r.pad.1.set(sample);
    r.frame([]);
    assert_eq!(r.input.transform.zoom, 2.);
    assert_eq!(r.menu.live().zoom.zoom, 2.);
    r.pad.1.set(Peripherals::default());
    r.frame([]);
    r.open();
    assert_eq!(r.menu.live().zoom.zoom, 2.);
    r.press(Rb);
    r.press(Rb);
    r.press(Down);
    r.press(A);
    assert_eq!(r.input.transform.zoom, 2.);
    assert_eq!(r.input.transform.rotation as u16, 90);
}

#[test]
fn restore_rotation_before_first_frame_and_preserve_zoom() {
    let mut s = Settings::default();
    s.stream.remember_zoom_pan = true;
    s.zoom_pan.zoom = 2.;
    let mut r = Rig::new(s);
    r.menu.set_initial_rotation(Rotation::Deg270);
    assert_eq!(r.menu.live().rotation, Rotation::Deg270);
    r.frame([]);
    assert_eq!(r.input.transform.rotation, Rotation::Deg270);
    assert_eq!(r.input.transform.zoom, 2.);
    assert_eq!(r.menu.changes().count(), 0);
    r.open();
    r.press(Rb);
    r.press(Rb);
    r.press(Down);
    r.press(A);
    assert_eq!(r.input.transform.rotation, Rotation::Deg0);
    assert_eq!(r.menu.changes().collect::<Vec<_>>(), [Action::Rotate]);
}

fn key_packets(r: &Rig) -> Vec<(u16, bool)> {
    r.sink
        .packets
        .borrow()
        .iter()
        .filter_map(|p| match p {
            Input::Key { code, pressed, .. } => Some((*code, *pressed)),
            _ => None,
        })
        .collect()
}

#[test]
fn every_screen_key_reaches_the_host_queue_and_releases() {
    let mut rig = Rig::new(Settings::default());
    for key in artemis_locale::Key::ALL {
        let code = u16::from(key.code());
        rig.sink.packets.borrow_mut().clear();
        for held in [&[code][..], &[]] {
            assert!(rig.input.screen_keys(held, |packet| rig.sink.input(packet)));
        }
        assert_eq!(key_packets(&rig), [(code, true), (code, false)], "{key:?}");
    }
}

fn touch_keyboard() -> Rig {
    gesture_keyboard(3)
}
fn gesture_keyboard(count: i32) -> Rig {
    let mut s = Settings::default();
    s.stream.keyboard_fingers = count;
    let mut r = Rig::new(s);
    let mut sample = Peripherals {
        touch_count: count as _,
        ..Default::default()
    };
    for (i, finger) in sample.touches.iter_mut().take(count as usize).enumerate() {
        *finger = artemis_pad::Finger {
            id: i as u32,
            x: 200 + i as u32 * 100,
            y: 470,
        };
    }
    r.pad.1.set(sample);
    r.frame([]);
    r.frame([]);
    assert!(r.menu.view.gameplay_keyboard());
    assert!(key_packets(&r).is_empty());
    r.pad.1.set(Peripherals::default());
    r.frame([]);
    r.sink.packets.borrow_mut().clear();
    r
}

fn key_touch(row: usize, col: usize) -> Peripherals {
    let grid = artemis_overlay::keyboard::Grid::new(0, 0);
    let [x, y, _, _] = grid.rows[row][col].rect;
    let mut sample = Peripherals {
        touch_count: 1,
        ..Default::default()
    };
    sample.touches[0] = artemis_pad::Finger {
        id: 4,
        x: x as u32 + 12,
        y: y as u32 + 12,
    };
    sample
}

#[test]
fn gesture_keyboard_shares_usb_keys_and_forwards_gamepad_mouse() {
    let mut r = touch_keyboard();
    assert!(r.menu.visible());
    assert!(r.menu.gameplay_focus());
    let mut sample = key_touch(0, 0);
    sample.key_count = 1;
    sample.keys[0].bits[0] = 1 << 20; // physical Q and a finger on Q
    sample.buttons = 1;
    sample.movement = [20, 0];
    r.pad.1.set(sample);
    r.frame([X]);
    sample.movement = [0; 2];
    sample.key_count = 0;
    sample.buttons = 0;
    r.pad.1.set(sample);
    r.frame([]);
    assert_eq!(key_packets(&r), [(0x51, true)]);
    r.pad.1.set(Peripherals::default());
    r.frame([]);
    assert_eq!(key_packets(&r), [(0x51, true), (0x51, false)]);
    let packets = r.sink.packets.borrow();
    assert!(packets
        .iter()
        .any(|p| matches!(p, Input::Controller(c) if c.buttons != 0)));
    assert_eq!(
        packets
            .iter()
            .filter(|p| matches!(p, Input::MouseMove(_, _)))
            .count(),
        1
    );
    for pressed in [true, false] {
        assert!(packets.contains(&Input::MouseButton { button: 1, pressed }));
    }
    assert!(!packets
        .iter()
        .any(|p| matches!(p, Input::Touch { .. } | Input::MousePosition { .. })));
}

#[test]
fn gesture_language_picker_suspends_gameplay_until_confirm_is_released() {
    let mut r = touch_keyboard();
    r.pad.1.set(key_touch(3, 2));
    r.frame([]);
    r.pad.1.set(Peripherals::default());
    r.frame([]);
    r.frame([]);
    assert_eq!(r.menu.page().unwrap().title, "Keyboard language");
    r.sink.packets.borrow_mut().clear();
    r.press(Down);
    r.frame([A]);
    r.frame([A]);
    assert_eq!(r.menu.live().profile.keyboard_locale, 1);
    assert!(r.menu.view.gameplay_keyboard());
    assert!(!r
        .sink
        .packets
        .borrow()
        .iter()
        .any(|p| matches!(p, Input::Controller(c) if c.buttons != 0)));
    r.frame([]);
    r.press(A);
    assert!(r
        .sink
        .packets
        .borrow()
        .iter()
        .any(|p| matches!(p, Input::Controller(c) if c.buttons != 0)));
    assert!(key_packets(&r).is_empty());
}

#[test]
fn gesture_keyboard_releases_inputs_on_external_interrupt_and_mouse_chord() {
    for mouse in [true, false] {
        let mut r = touch_keyboard();
        r.input.set_chords(&[], &[2, 10], 0);
        r.frame([]);
        r.pad.1.set(key_touch(0, 0));
        r.frame([]);
        if mouse {
            r.frame([Lsb, Rsb]);
            r.frame([Lsb, Rsb]);
            assert_eq!(r.menu.model.page(), Page::Mouse);
        } else {
            r.menu.open();
            r.frame([]);
            assert_eq!(r.menu.model.page(), Page::Quick);
        }
        assert_eq!(key_packets(&r), [(0x51, true), (0x51, false)]);
    }
}

#[test]
fn gesture_keyboard_retries_rejected_release_during_escape_hold() {
    let mut r = touch_keyboard();
    let mut sample = key_touch(0, 0);
    sample.key_count = 1;
    sample.keys[0].bits[0] = 1 << 41;
    r.pad.1.set(sample);
    r.frame([]);
    r.sink.block.set(true);
    r.now += 2000;
    r.frame([]);
    assert_eq!(r.menu.model.page(), Page::Quick);
    assert_eq!(key_packets(&r), [(27, true), (0x51, true)]);
    r.sink.block.set(false);
    r.frame([]);
    r.frame([]);
    assert_eq!(
        key_packets(&r),
        [(27, true), (0x51, true), (0x51, false), (27, false)]
    );
}

#[test]
fn idle_keyboard_drops_only_the_caption_strip_after_four_seconds() {
    for (layout, mode) in [(0, display::Mode::Handheld), (1, display::Mode::Docked)] {
        let mut settings = Settings::default();
        settings.stream.keyboard_type = layout;
        let mut r = Rig::new(settings);
        let mut layer = crate::layer::Layer::default();
        r.open();
        r.focus_keyboard();
        r.frame([A]);
        let opened = r.now;
        r.frame([]);
        assert!(layer.update(mode, r.menu.page()));
        let before = r.menu.keyboard_frame(mode).unwrap().rgba().to_vec();
        r.now = opened + 3_989;
        r.frame([]);
        assert_eq!(r.now, opened + 3_999);
        assert!(!layer.update(mode, r.menu.page()));
        r.now = opened + 3_990;
        r.frame([]);
        assert_eq!(r.now, opened + 4_000);
        assert!(layer.update(mode, r.menu.page()));
        let page = layer.page().unwrap();
        assert!(page.title.is_empty() && page.footer.is_empty());
        let grid = artemis_overlay::keyboard::Grid::new(layout, 0);
        let (w, h) = mode.dimensions();
        let offset = (grid.rows[0][0].rect[1] - 4) * h / 720 * w * 4;
        let after = r.menu.keyboard_frame(mode).unwrap().rgba();
        assert!(before[..offset].iter().any(|b| *b != 0));
        assert!(after[..offset]
            .chunks_exact(w * 4)
            .all(|row| row[..1160 * w / 1280 * 4].iter().all(|b| *b == 0)));
        assert!(after[offset..] == before[offset..]);
        r.frame([]);
        assert!(!layer.update(mode, r.menu.page()));
        r.press(Start);
        let picker = r.menu.page().unwrap();
        assert_eq!(picker.title, "Keyboard language");
        assert!(!picker.footer.is_empty());
        r.press(B);
        assert!(r.menu.page().unwrap().footer.is_empty());
        r.menu.suspend_input(&mut r.input);
        r.frame([]);
        assert!(r.menu.page().unwrap().footer.is_empty());
        r.press(B);
        r.open();
        r.focus_keyboard();
        r.press(A);
        assert!(!r.menu.page().unwrap().footer.is_empty());
    }
}

#[test]
fn gesture_keyboard_keeps_held_keys_across_caption_timeout() {
    let mut r = touch_keyboard();
    assert!(r.menu.page().unwrap().footer.contains("Tap above"));
    r.pad.1.set(key_touch(0, 0));
    r.frame([]);
    let down = key_packets(&r);
    assert_eq!(down.len(), 1);
    r.now += 4_000;
    r.frame([]);
    assert!(r.menu.page().unwrap().footer.is_empty());
    assert_eq!(key_packets(&r), down);
    r.pad.1.set(Peripherals::default());
    r.frame([]);
    let key = down[0].0;
    assert_eq!(key_packets(&r), [(key, true), (key, false)]);
    assert!(r.menu.view.gameplay_keyboard());
}

#[test]
fn localized_overlay_and_keyboard_preserve_keycaps_and_selected_layout() {
    let mut settings = Settings::default();
    settings.global.app_locale = "fr".into();
    settings.stream.keyboard_type = 1;
    let mut r = Rig::new(settings);
    r.open();
    let page = r.menu.page().unwrap();
    assert_eq!(page.title, "Rapide");
    assert!(page.footer.contains("Sélectionner"));
    r.focus_keyboard();
    r.press(A);
    let keyboard = r.menu.page().unwrap();
    assert!(keyboard.footer.contains("Touche"));
    assert!(keyboard.rows.iter().any(|r| r.label.contains('a')));
    assert!(r.menu.keyboard_frame(display::Mode::Handheld).is_some());
    r.press(Start);
    let picker = r.menu.page().unwrap();
    assert_ne!(picker.title, "Keyboard language");
    for (i, row) in picker.rows.iter().enumerate() {
        assert_eq!(row.label, artemis_overlay::keyboard::locale_name(i));
    }
    assert!(r.menu.changes().next().is_none());
}

#[test]
fn keyboard_language_selector_and_physical_key_holds() {
    let mut s = Settings::default();
    s.stream.keyboard_type = 1;
    let mut r = Rig::new(s);
    r.open();
    r.focus_keyboard();
    r.press(A);
    r.press(Start);
    assert_eq!(r.menu.page().unwrap().rows.len(), 10);
    assert!(r.menu.keyboard_frame(display::Mode::Handheld).is_none());
    r.press(Down);
    r.press(Down);
    r.press(A);
    assert_eq!(r.menu.live().profile.keyboard_locale, 2);
    assert_eq!(
        r.menu.changes().collect::<Vec<_>>(),
        [Action::KeyboardLocale]
    );
    r.press(Down);
    r.press(Down);
    r.press(Right);
    assert!(r.menu.page().unwrap().rows[2].label.contains("[a]"));
    r.frame([A]);
    r.now += 200;
    r.frame([A]);
    assert_eq!(key_packets(&r), [(0x51, true)]);
    r.frame([]);
    assert_eq!(key_packets(&r), [(0x51, true), (0x51, false)]);
    assert!(r.menu.keyboard_frame(display::Mode::Docked).is_some());
}

#[test]
fn sticky_modifier_and_touch_handoff_retry_before_gameplay() {
    let mut r = Rig::new(Settings::default());
    r.open();
    r.focus_keyboard();
    r.press(A);
    r.press(Down);
    r.press(Down);
    r.press(A);
    assert_eq!(key_packets(&r), [(0xa1, true)]);
    let grid = artemis_overlay::keyboard::Grid::new(0, 0);
    let [x, y, _, _] = grid.rows[0][0].rect;
    let mut sample = Peripherals {
        touch_count: 1,
        ..Default::default()
    };
    sample.touches[0] = artemis_pad::Finger {
        id: 2,
        x: x as u32 + 12,
        y: y as u32 + 12,
    };
    r.pad.1.set(sample);
    r.frame([]);
    r.frame([]);
    assert_eq!(key_packets(&r), [(0xa1, true), (0x51, true)]);
    r.sink.block.set(true);
    r.frame([B]);
    r.pad.1.set(Peripherals::default());
    r.frame([]);
    r.sink.block.set(false);
    r.frame([]);
    assert_eq!(
        key_packets(&r),
        [(0xa1, true), (0x51, true), (0x51, false), (0xa1, false)]
    );
    assert!(!r.menu.visible());
    assert!(r.menu.keyboard_frame(display::Mode::Handheld).is_none());
}

#[test]
fn simultaneous_touch_release_latches_both_modifiers() {
    let mut r = Rig::new(Settings::default());
    r.open();
    r.focus_keyboard();
    r.press(A);
    let grid = artemis_overlay::keyboard::Grid::new(0, 0);
    let mut sample = Peripherals {
        touch_count: 2,
        ..Default::default()
    };
    for (i, cap) in [grid.rows[2][0], grid.rows[3][4]].iter().enumerate() {
        let [x, y, _, _] = cap.rect;
        sample.touches[i] = artemis_pad::Finger {
            id: i as u32,
            x: x as u32 + 12,
            y: y as u32 + 12,
        };
    }
    r.pad.1.set(sample);
    r.frame([]);
    r.pad.1.set(Peripherals::default());
    r.frame([]);
    let mut keys = key_packets(&r);
    keys.sort();
    assert_eq!(keys, [(0xa1, true), (0xa3, true)]);
}

#[test]
fn text_applet_waits_for_pending_modifier_release() {
    let mut r = Rig::new(Settings::default());
    r.open();
    r.focus_keyboard();
    r.press(A);
    r.press(Down);
    r.press(Down);
    r.press(A);
    r.sink.block.set(true);
    r.press(Lt);
    assert!(!r.menu.take_applet_returned());
    r.sink.block.set(false);
    r.frame([]);
    assert!(r.menu.take_applet_returned());
    assert_eq!(key_packets(&r), [(0xa1, true), (0xa1, false)]);
    assert_eq!(r.menu.model.page(), Page::Keyboard);
    r.frame([]);
    assert!(!r.menu.take_applet_returned());
}

#[test]
fn holding_usb_escape_interrupts_keyboard_once_and_releases_keys() {
    let mut r = Rig::new(Settings::default());
    r.open();
    r.focus_keyboard();
    r.press(A);
    r.frame([A]);
    let mut sample = Peripherals {
        key_count: 1,
        ..Default::default()
    };
    sample.keys[0].bits[0] = 1 << 41;
    r.pad.1.set(sample);
    r.frame([A]);
    r.now += 2000;
    r.frame([A]);
    assert_eq!(r.menu.model.page(), Page::Quick);
    assert_eq!(key_packets(&r), [(0x51, true), (0x51, false)]);
    r.frame([]);
    r.press(B);
    r.now += 2050;
    r.frame([]);
    assert!(!r.menu.visible());
    assert_eq!(key_packets(&r), [(0x51, true), (0x51, false)]);
}

#[test]
fn controller_queue_releases_and_resumes_without_dismissing_button() {
    let mut r = Rig::new(Settings::default());
    r.frame([A]);
    r.open();
    r.sink.packets.borrow_mut().clear();
    for _ in 0..5 {
        r.press(Down);
    }
    r.press(A);
    assert_eq!(r.menu.model.page(), Page::Shortcuts);
    for _ in 0..4 {
        r.press(Down);
    }
    assert_eq!(
        r.menu.model.focused(),
        Some(Action::Shortcut(artemis_input::MOVE_LEFT))
    );
    r.press(A);
    r.now += 100;
    r.frame([]);
    let events = std::mem::take(&mut *r.sink.packets.borrow_mut());
    assert_eq!(events.len(), 6);
    assert!(matches!(
        events[2],
        Input::Key {
            code: 0x25,
            pressed: true,
            ..
        }
    ));
    assert!(matches!(
        events[5],
        Input::Key {
            code: 0x5b,
            pressed: false,
            ..
        }
    ));
    r.frame([B]);
    assert!(!r.menu.visible());
    r.frame([B]);
    assert!(!r
        .sink
        .packets
        .borrow()
        .iter()
        .any(|e| matches!(e,Input::Controller(c) if c.buttons!=0)));
    r.frame([]);
    r.frame([A]);
    assert!(r
        .sink
        .packets
        .borrow()
        .iter()
        .any(|e| matches!(e,Input::Controller(c) if c.buttons!=0)));
}

#[test]
fn chord_is_local_and_failed_releases_block_menu_actions_until_retried() {
    let mut r = Rig::new(Settings::default());
    r.frame([A]);
    r.sink.packets.borrow_mut().clear();
    r.sink.block.set(true);
    r.frame([Start, Back]);
    r.frame([Start, Back]);
    r.press(A);
    assert!(r.sink.packets.borrow().is_empty());
    assert_eq!(r.menu.model.page(), Page::Quick);
    r.sink.block.set(false);
    r.frame([]);
    assert!(r
        .sink
        .packets
        .borrow()
        .iter()
        .any(|e| matches!(e,Input::Controller(c) if c.buttons==0)));
    r.focus_keyboard();
    r.press(A);
    assert_eq!(r.menu.model.page(), Page::Keyboard);
}

#[test]
fn binding_capture_uses_borealis_indices_and_waits_for_confirmation() {
    let mut r = Rig::new(Settings::default());
    r.open();
    r.press(Rb);
    r.activate(Action::Open(Page::MouseOptions));
    r.activate(Action::MouseButtons);
    r.frame([]);
    r.frame([Lb, Rb]);
    r.now += 4000;
    r.frame([]);
    assert!(r.menu.live().mouse_buttons.is_empty());
    r.press(A);
    assert_eq!(r.menu.live().mouse_buttons, [1, 15]);
    r.press(B); // Back to Options.
    r.press(B);
    r.frame([Lb, Rb]);
    r.frame([Lb, Rb]);
    r.frame([]);
    assert_eq!(r.menu.model.page(), Page::Mouse);
}

#[test]
fn custom_bindings_raw_pad_mouse_and_keyboard_swaps() {
    let mut s = Settings::default();
    s.global.overlay_buttons = Some(vec![]);
    s.global.mouse_input_buttons = vec![15, 1];
    s.stream.swap_ui_xy = true;
    let mut r = Rig::new(s);
    r.frame([Back, Start]);
    r.frame([Back, Start]);
    assert!(!r.menu.visible());
    r.frame([Lb, Rb]);
    r.frame([Lb, Rb]);
    r.frame([]);
    assert_eq!(r.menu.model.page(), Page::Mouse);
    r.frame([Rb]);
    assert!(r.sink.packets.borrow().contains(&Input::MouseButton {
        button: 1,
        pressed: true
    }));
    r.press(Y);
    assert_eq!(r.menu.model.page(), Page::Keyboard);
    assert!(r.sink.packets.borrow().contains(&Input::MouseButton {
        button: 1,
        pressed: false
    }));
    r.press(A);
    assert!(r.sink.packets.borrow().contains(&Input::Key {
        code: 81,
        pressed: true,
        modifiers: 0
    }));
    r.press(B);
    assert_eq!(r.menu.model.page(), Page::Mouse);
}

impl Rig {
    fn contact(&mut self, points: &[(u32, u32, u32)]) {
        let mut sample = Peripherals::default();
        for &(id, x, y) in points {
            sample.touches[sample.touch_count as usize] = artemis_pad::Finger { id, x, y };
            sample.touch_count += 1;
        }
        self.pad.1.set(sample);
        self.frame([]);
    }
}

#[test]
fn held_rumble_slider_accelerates_and_reverses_with_a_fresh_delay() {
    let mut r = Rig::new(Settings::default());
    r.open();
    r.menu.model.select_tab(Page::Options);
    r.activate(Action::Open(Page::Controllers));
    r.press(Down);
    r.press(Down);
    assert_eq!(r.menu.model.focused(), Some(Action::Rumble));
    r.frame([Left]);
    let first = r.menu.model.live().profile.rumble_force;
    assert!(first < 1.);
    for _ in 0..34 {
        r.frame([Left]);
    }
    assert_eq!(r.menu.model.live().profile.rumble_force, first);
    for _ in 0..66 {
        r.frame([Left]);
    }
    assert!(r.menu.model.live().profile.rumble_force < 0.65);
    r.frame([Right]);
    let reversed = r.menu.model.live().profile.rumble_force;
    for _ in 0..20 {
        r.frame([Right]);
    }
    assert_eq!(r.menu.model.live().profile.rumble_force, reversed);
}

#[test]
fn overlay_slider_drag_is_live_and_cannot_toggle_another_row() {
    let mut s = Settings::default();
    s.stream.volume = 40;
    s.stream.volume_amplification = true;
    let mut r = Rig::new(s);
    r.open();
    // A tap on the label focuses the row without setting a loud volume.
    r.contact(&[(1, 488, 339)]);
    r.contact(&[]);
    assert_eq!(r.menu.live().profile.volume, 40);
    assert_eq!(r.menu.model.focused(), Some(Action::Volume));
    assert_eq!(r.menu.changes().count(), 0);

    r.contact(&[(2, 291, 385)]);
    r.contact(&[(2, 510, 385)]);
    assert_eq!(r.menu.live().profile.volume, 500);
    r.contact(&[(2, 0, 385)]);
    assert_eq!(r.menu.live().profile.volume, 0);
    r.contact(&[(2, 291, 527)]);
    assert_eq!(r.menu.live().profile.volume, 250);
    r.contact(&[]);
    assert_eq!(r.menu.model.page(), Page::Quick);
    assert_eq!(r.menu.changes().collect::<Vec<_>>(), [Action::Volume]);

    // A vertical swipe starting on the same track never edits the value.
    r.contact(&[(3, 72, 385)]);
    r.contact(&[(3, 74, 238)]);
    r.contact(&[]);
    assert_eq!(r.menu.live().profile.volume, 250);

    r.press(Rb);
    r.contact(&[(4, 72, 172)]);
    r.contact(&[(4, 291, 172)]);
    assert_eq!(r.menu.live().profile.mouse_speed_multiplier, 50);
    r.contact(&[(4, 510, 243)]);
    r.contact(&[]);
    assert_eq!(r.menu.live().profile.mouse_speed_multiplier, 100);
    assert_eq!(r.menu.model.page(), Page::Options);
}

#[test]
fn overlay_coasts_on_empty_samples_and_stops_without_editing() {
    let mut r = Rig::new(Settings::default());
    r.open();
    r.activate(Action::Open(Page::Shortcuts));
    let before = r.menu.page().unwrap();
    assert!(before.rows.len() > 8);
    r.contact(&[(1, 200, 490)]);
    r.contact(&[(1, 200, 444)]);
    r.contact(&[]);
    let moving = r.menu.page().unwrap();
    assert!(moving.scroll_position().is_some());
    r.frame([]);
    assert_ne!(
        r.menu.page().unwrap().scroll_position(),
        moving.scroll_position()
    );
    r.now += 1000;
    r.frame([]);
    let landed = r.menu.page().unwrap();
    assert!(landed.scroll_position().is_none());
    assert!(landed.visible_rows().start >= 2);
    assert_eq!(landed.title, before.title);
    assert_eq!(r.menu.changes().count(), 0);
}

#[test]
fn scrolled_overlay_drag_keeps_the_original_track_in_view() {
    let mut r = Rig::new(Settings::default());
    r.menu.model.caps.switch_system_buttons = true;
    r.open();
    r.press(Rb);
    r.activate(Action::Open(Page::Controllers));
    r.press(Up); // Wrap to the last row, scrolling the sliders upwards.
    let before = r.menu.page().unwrap().visible_rows();
    assert!(before.start > 0);
    r.contact(&[(1, 72, 243)]);
    r.contact(&[(1, 291, 243)]);
    assert_eq!(r.menu.live().profile.rumble_force, 0.5);
    assert_eq!(r.menu.page().unwrap().visible_rows(), before);
    r.contact(&[(1, 510, 385)]); // Leaving the track keeps the same slider.
    assert_eq!(r.menu.live().profile.rumble_force, 1.);
    r.contact(&[]);
    assert_eq!(r.menu.model.focused(), Some(Action::Rumble));
    assert_eq!(r.menu.changes().collect::<Vec<_>>(), [Action::Rumble]);
}

#[test]
fn interrupted_overlay_drag_ignores_other_fingers_until_release() {
    let mut r = Rig::new(Settings::default());
    r.open();
    for interruption in [vec![(1, 291, 385), (2, 291, 527)], vec![(2, 291, 527)]] {
        r.contact(&[(1, 72, 385)]);
        r.contact(&[(1, 291, 385)]);
        assert_eq!(r.menu.live().profile.volume, 50);
        r.contact(&interruption);
        r.contact(&[(2, 291, 527)]);
        r.contact(&[]);
        assert_eq!(r.menu.model.page(), Page::Quick);
        assert_eq!(r.menu.live().profile.volume, 50);
    }
    // All seven rows fit, so the last one needs only a tap.
    assert_eq!(r.menu.page().unwrap().visible_rows(), 0..7);
    r.contact(&[(4, 291, 598)]);
    r.contact(&[]);
    assert_eq!(r.menu.model.page(), Page::ConfirmQuit);
}

#[test]
fn touch_slider_and_live_transform_do_not_edit_settings() {
    let s = Settings::default();
    let mut r = Rig::new(s.clone());
    r.open();
    let mut sample = Peripherals {
        touch_count: 1,
        ..Default::default()
    };
    sample.touches[0] = artemis_pad::Finger {
        id: 1,
        x: 291,
        y: 385,
    };
    r.pad.1.set(sample);
    r.frame([]);
    r.pad.1.set(Peripherals::default());
    r.frame([]);
    assert_eq!(r.menu.live().profile.volume, 50);
    assert_eq!(r.menu.changes().collect::<Vec<_>>(), [Action::Volume]);
    r.press(Rb);
    r.press(Rb);
    r.press(Down);
    r.press(A);
    assert_eq!(r.input.transform.rotation as u16, 90);
    r.activate(Action::Open(Page::ZoomOptions));
    r.contact(&[(2, 72, 172)]);
    r.contact(&[(2, 291, 172)]);
    assert_eq!(r.menu.live().zoom.zoom, 2.5);
    r.contact(&[(2, 510, 456)]); // Releasing over Reset must not reset zoom.
    r.contact(&[]);
    assert_eq!(r.menu.live().zoom.zoom, 4.);
    assert_ne!(r.menu.live().profile.volume, s.stream.volume);
}

#[test]
fn negotiated_commands_replace_the_browser_order_and_revoke_old_grants() {
    let mut r = Rig::new(Settings::default());
    r.open();
    r.activate(Action::Open(Page::Shortcuts));
    r.activate(Action::Open(Page::Commands));
    let restart = |r: &Rig| {
        r.menu
            .model
            .rows()
            .into_iter()
            .find(|row| row.title.contains("estart"))
            .map(|row| row.action)
    };
    let stale = restart(&r).unwrap();
    let mut fresh = r.menu.host.info().clone();
    fresh.hostname = "Renamed".into();
    fresh.server_commands = vec!["Restart host".into(), "Reset display".into()];
    fresh.permission = Some(0x100000);
    // The menu was constructed before the worker's final serverinfo read.
    r.menu.install_negotiated_info(&fresh);
    r.activate(stale);
    assert!(
        r.sink.commands.borrow().is_empty(),
        "sent an old index that now resets the display"
    );
    assert_eq!(r.menu.host.info(), &fresh);
    assert!(!r.menu.host.info().can_write_clipboard());
    r.activate(Action::Open(Page::Commands));
    let current = restart(&r).unwrap();
    r.activate(current);
    assert_eq!(*r.sink.commands.borrow(), [0]);
    r.activate(Action::Open(Page::Commands));
    let names: Vec<_> = r
        .menu
        .model
        .rows()
        .into_iter()
        .take(2)
        .map(|row| row.title)
        .collect();
    assert_eq!(names, fresh.server_commands);

    fresh.permission = Some(0);
    r.menu.install_negotiated_info(&fresh);
    assert_eq!(r.menu.model.page(), Page::Shortcuts);
    assert!(restart(&r).is_none());
    r.activate(current);
    assert_eq!(*r.sink.commands.borrow(), [0]);
    r.frame([]);
    r.press(B);
    r.press(Rb);
    r.activate(Action::Open(Page::Clipboard));
    assert_ne!(r.menu.model.page(), Page::Clipboard);
}

#[test]
fn default_stream_touchpad_moves_and_clicks_without_opening_any_menu() {
    let mut r = Rig::new(Settings::default());
    let info = r.menu.host.info().clone();
    r.menu.install_negotiated_info(&info);
    r.frame([]);
    assert!(r.menu.pointer_summary().contains("touch_seen=false"));
    let mut sample = Peripherals::default();
    for x in [
        Some(300),
        Some(301),
        Some(305),
        Some(326),
        Some(350),
        None,
        Some(350),
        None,
    ] {
        sample.touch_count = u32::from(x.is_some());
        sample.touches[0] = artemis_pad::Finger {
            id: 0,
            x: x.unwrap_or_default(),
            y: 340,
        };
        r.pad.1.set(sample);
        assert_eq!(r.frame([]), Outcome::Continue);
        assert!(!r.menu.visible());
    }
    r.now += 250;
    r.frame([]);
    assert_eq!(r.menu.pointer_summary(), "Gameplay pointer mode=NaturalTrackpad touch_seen=true mouse_motion_queued=true mouse_button_queued=true");
    let packets = r.sink.packets.borrow();
    assert!(packets
        .iter()
        .any(|p| matches!(p, Input::MouseMove(x, 0) if *x > 0)));
    for pressed in [true, false] {
        assert!(packets.contains(&Input::MouseButton { button: 1, pressed }));
    }
    assert!(!packets
        .iter()
        .any(|p| matches!(p, Input::Touch { .. } | Input::MousePosition { .. })));
}

#[test]
fn mouse_hints_follow_physical_swaps_and_configured_chord() {
    let mut s = Settings::default();
    s.stream.swap_ui_xy = true;
    s.stream.swap_mouse_keys = true;
    s.stream.swap_mouse_sticks = true;
    s.global.mouse_input_buttons = vec![1, 15];
    let mut r = Rig::new(s);
    let mut info = r.menu.host.info().clone();
    info.permission = Some(0x800);
    r.menu.install_negotiated_info(&info);
    r.open();
    let page = r.menu.page().unwrap();
    let mouse = page
        .rows
        .iter()
        .position(|row| row.label == "Mouse mode")
        .unwrap();
    assert_eq!(page.rows[mouse].detail, "\u{e0e4} + \u{e0e5}");
    for _ in 0..mouse {
        r.press(Down);
    }
    r.press(A);
    let page = r.menu.page().unwrap();
    for (row, glyphs) in page.rows.iter().zip([
        "\u{e0e3}",
        "\u{e104}",
        "\u{e105}",
        "\u{e0e7} / \u{e0e5}",
        "\u{e0e0} / \u{e0e1}",
        "\u{e0e4} / \u{e0e6}",
        "\u{e0f0}",
    ]) {
        assert!(row.label.starts_with(glyphs), "{}", row.label);
    }
}

#[test]
fn automatic_recovery_keeps_tab_and_disabled_pointer_memory_only() {
    use artemis_settings::PointerMode::{AbsoluteSwapped, Disabled};
    let mut s = Settings::default();
    s.stream.pointer_mode = AbsoluteSwapped;
    let mut r = Rig::new(s.clone());
    r.open();
    r.activate(Action::Pointer);
    assert_eq!(r.menu.live().profile.pointer_mode, Disabled);
    r.frame([]);
    r.press(Rb);
    assert_eq!(r.menu.model.page(), Page::Options);
    r.activate(Action::Open(Page::Clipboard));
    assert_eq!(r.menu.model.page(), Page::Clipboard);

    let preferences = r.menu.overlay().restart_preferences();
    let profile = preferences.profile.clone();
    r.menu = StreamMenu::from_preferences(&s, preferences, &r.menu.host);
    r.input = PlayingInput::new(Pads::new(r.pad.clone()), &s, &profile);
    let mut fresh = r.menu.host.info().clone();
    fresh.permission = Some(0);
    r.menu.install_negotiated_info(&fresh);
    assert!(r.menu.gameplay_focus());
    assert_eq!(r.menu.live().profile.pointer_mode, Disabled);
    r.reopen(Page::Options);
    r.activate(Action::Open(Page::Clipboard));
    assert_eq!(r.menu.model.page(), Page::Options);
    r.press(Lb);
    for _ in 0..3 {
        r.activate(Action::Pointer);
    }
    assert_eq!(r.menu.live().profile.pointer_mode, AbsoluteSwapped);
    assert!(r.host.0.lock().unwrap().is_empty());
}

#[test]
fn in_place_is_session_only_and_independent_of_pacing() {
    for performance in [true, false] {
        let mut s = Settings::default();
        s.global.show_performance_tab = performance;
        s.stream.fps = 30;
        let mut r = Rig::new(s);
        assert_eq!(r.menu.model.in_place, None);
        r.menu.offer_in_place();
        r.menu.in_place_writes(42);
        r.open();
        r.menu.model.select_tab(if performance {
            Page::Performance
        } else {
            Page::Options
        });
        assert!(r
            .menu
            .model
            .rows()
            .iter()
            .any(|row| row.action == Action::InPlace && row.detail.contains("42 writes")));
        r.activate(Action::InPlace);
        assert_eq!(r.menu.model.in_place, Some(false));
        r.activate(Action::LowLatency);
        r.activate(Action::InPlace);
        assert_eq!(r.menu.model.in_place, Some(true));
    }
}

#[test]
fn motion_spacing_requires_explicit_test_opt_in_even_without_vsync() {
    for performance in [true, false] {
        for fps in [30, 60] {
            let mut s = Settings::default();
            s.global.show_performance_tab = performance;
            s.stream.fps = fps;
            s.stream
                .set_pacing_preset(artemis_settings::PacingPreset::LowLatency);
            let mut r = Rig::new(s);
            assert!(!r.menu.motion_spacing());
            r.menu.offer_display_clock(true);
            assert_eq!(r.menu.live().display_clock, Some(true));
            assert!(!r.menu.motion_spacing());
            r.open();
            r.menu.model.select_tab(if performance {
                Page::Performance
            } else {
                Page::Options
            });
            let rows = r.menu.model.rows();
            assert!(rows.iter().any(|row| {
                row.action == Action::DisplayClock
                    && row.title == "VSync-aligned pacing (this stream only)"
            }));
            assert!(!rows.iter().any(|row| matches!(
                row.title.as_str(),
                "Even frame spacing" | "Frame interval smoothing"
            )));
            r.activate(Action::DisplayClock);
            assert_eq!(r.menu.live().display_clock, Some(false));
            assert!(!r.menu.motion_spacing());
            r.menu.enable_spacing_fallback();
            assert_eq!(r.menu.motion_spacing(), fps == 60);
            r.activate(Action::LowLatency);
            assert!(!r.menu.motion_spacing());
        }
    }
}

#[test]
fn renderer_restart_is_only_offered_in_test_video_sessions() {
    for performance in [true, false] {
        let mut settings = Settings::default();
        settings.global.show_performance_tab = performance;
        let mut r = Rig::new(settings);
        r.open();
        r.menu.model.select_tab(if performance {
            Page::Performance
        } else {
            Page::Options
        });
        let offered = |r: &Rig| {
            r.menu
                .model
                .rows()
                .iter()
                .any(|row| row.title == "Restart renderer")
        };
        let skip_offered = |r: &Rig| {
            r.menu
                .model
                .rows()
                .iter()
                .any(|row| row.title == "Skip one frame")
        };
        assert!(!offered(&r));
        assert!(!skip_offered(&r));
        #[cfg(not(feature = "switch-renderer-restart"))]
        {
            r.menu.offer_frame_recovery();
            assert!(!offered(&r));
            assert!(!skip_offered(&r));
        }
        #[cfg(feature = "switch-renderer-restart")]
        {
            r.menu.offer_frame_recovery();
            assert!(offered(&r));
            assert!(skip_offered(&r));
            r.menu.model.comparison_status = artemis_overlay::ComparisonStatus::DrainSaving;
            assert!(!offered(&r));
            assert!(!skip_offered(&r));
            r.activate(Action::RestartRenderer);
            assert!(r.menu.take_renderer_request(true).is_none());
        }
    }
}

#[test]
fn frame_recovery_preserves_manual_benchmark_and_marks_same_size_reopen() {
    let mut settings = Settings::default();
    settings.global.show_performance_tab = true;
    let mut r = Rig::new(settings);
    let size = Size::new(1280, 720);
    r.menu.offer_frame_recovery();
    r.menu.renderer_opened(true, false, size, size);
    r.open();
    r.benchmark();
    r.activate(Action::StartBenchmark);
    assert_eq!(r.menu.trace_pump(), Some(true));
    r.menu.model.back();
    #[cfg(feature = "switch-renderer-restart")]
    {
        r.activate(Action::RestartRenderer);
        assert!(!r.menu.visible());
        assert!(r.menu.passive_recording());
        assert_eq!(r.menu.take_renderer_request(false), None);
        assert_eq!(
            r.menu.take_renderer_request(true),
            Some(Action::RestartRenderer)
        );
        assert!(r.menu.take_renderer_request(true).is_none());
        r.menu.model.show(Page::Quick);
        r.menu.model.select_tab(Page::Performance);
        for frame in [12, 13] {
            let action = Action::SkipNextFrame;
            let label = "skip";
            r.activate(action);
            assert!(r.menu.visible() && r.menu.passive_recording());
            assert_eq!(r.menu.model.focused(), Some(action));
            assert_eq!(r.menu.take_renderer_request(false), Some(action));
            assert_eq!(r.menu.take_renderer_request(true), None);
            r.menu
                .capture_intervention(label, frame, frame as u64 * 1000);
        }
        r.activate(Action::SkipNextFrame);
        r.menu.model.renderer_request.as_mut().unwrap().1 -= Duration::from_secs(1);
        assert_eq!(r.menu.take_renderer_request(true), None);
    }
    #[cfg(not(feature = "switch-renderer-restart"))]
    {
        for frame in [12, 13] {
            r.menu
                .capture_intervention("skip", frame, frame as u64 * 1000);
        }
    }
    for frame in 1..=2 {
        r.menu.capture_present(
            [frame, 0, 0, 0, frame * 50000, 0, 0, 0, 0],
            None,
            false,
            None,
            None,
            &Default::default(),
        );
        if frame == 1 {
            r.menu.renderer_opened(true, false, size, size);
            assert_eq!(r.menu.trace_pump(), Some(false));
        }
    }
    r.menu.model.show(Page::Quick);
    r.menu.model.select_tab(Page::Performance);
    r.activate(Action::StopBenchmark);
    let (trace, report) = r.menu.capture.frozen.as_ref().unwrap();
    let mut json = br#"{"test":true"#.to_vec();
    trace.write_run(&mut json, report).unwrap();
    json.push(b'}');
    let data: serde_json::Value = serde_json::from_slice(&json).unwrap();
    assert_eq!(
        data["manual_interventions"],
        serde_json::json!([["skip", 12, 12000], ["skip", 13, 13000]])
    );
    assert_eq!(data["auto_omissions"], serde_json::json!([]));
    let modes = &data["presentation_modes"];
    assert_eq!(modes[0]["display"]["renderer_id"], 1);
    assert_eq!(modes[1]["display"]["renderer_id"], 2);
    assert_eq!(modes[1]["first_presented"], 1);
    assert_eq!(data["presented"].as_array().unwrap().len(), 2);
}

#[test]
fn benchmark_marks_spacing_changes_even_when_switched_back() {
    let mut s = Settings::default();
    s.global.show_performance_tab = true;
    s.stream.fps = 60;
    s.stream
        .set_pacing_preset(artemis_settings::PacingPreset::LowLatency);
    let mut r = Rig::new(s);
    r.menu.capture_queue(3, Default::default(), true, true);
    r.menu.enable_spacing_fallback();
    r.open();
    r.menu.model.select_tab(Page::Performance);
    assert!(r.menu.motion_spacing());
    r.benchmark();
    r.activate(Action::StartBenchmark);
    for (enabled, changed) in [(true, false), (false, true), (true, true)] {
        r.menu.spacing_fallback = enabled;
        r.menu.trace_pump().unwrap();
        let mut header = b"{\"test\":true".to_vec();
        r.menu
            .capture
            .active
            .as_ref()
            .unwrap()
            .write_header(&mut header, None)
            .unwrap();
        header.push(b'}');
        let data: serde_json::Value = serde_json::from_slice(&header).unwrap();
        assert_eq!(data["queue_settings"]["motion_spacing_at_start"], true);
        assert_eq!(data["queue_settings"]["motion_spacing_changed"], changed);
    }
}

#[test]
fn performance_shows_negotiated_codec_independently_of_settings() {
    let mut s = Settings::default();
    s.global.show_performance_tab = true;
    s.stream.video_codec = artemis_settings::VideoCodec::Av1;
    let mut r = Rig::new(s);
    r.open();
    r.menu.model.select_tab(Page::Performance);
    r.menu
        .observe(250, &StreamSnapshot::default(), &RuntimeMetadata::default());
    // Readings join the menu only when asked for, below its actions.
    assert_eq!(r.menu.page().unwrap().rows.len(), 4);
    r.activate(Action::StatsDetail);
    assert!(r.menu.page().unwrap().rows.len() > 7);
    for codec in [None, Some("H.264"), Some("AV1"), Some("HEVC (H.265)")] {
        r.menu.set_video_codec(codec);
        let page = r.menu.page().unwrap();
        let row = page.rows.iter().find(|row| row.label == "Video codec");
        assert_eq!(row.unwrap().detail, codec.unwrap_or("Waiting for video"));
    }
}

#[test]
fn menu_chord_restores_the_last_tab_in_this_stream_only() {
    let mut r = Rig::new(Settings::default());
    r.open();
    r.press(Rb);
    assert_eq!(r.menu.model.page(), Page::Options);
    r.press(B);
    assert!(r.menu.gameplay_focus());
    r.reopen(Page::Options);
    Rig::new(Settings::default()).open();
}

#[test]
fn apollo_mouse_warning_follows_the_paired_clients_grants() {
    let mut r = Rig::new(Settings::default());
    r.open();
    let mut info = r.menu.host.info().clone();
    for (permission, denied) in [(Some(0x200), true), (Some(0x800), false), (None, false)] {
        info.permission = permission;
        r.menu.install_negotiated_info(&info);
        let page = r.menu.page().unwrap();
        assert_eq!(page.rows[1].detail.contains("denies mouse"), denied);
        assert!(!page.rows[1].disabled);
    }
}

#[test]
fn pointer_warnings_follow_actual_packet_type_and_keep_the_controls_usable() {
    use artemis_settings::PointerMode::*;
    use artemis_stream::PEN_TOUCH_EVENTS;
    for (mode, state) in [
        (Absolute, "Direct mouse"),
        (AbsoluteSwapped, "Direct mouse"),
        (NaturalTrackpad, "Touchpad"),
        (GamingTrackpad, "Touchpad"),
        (Multitouch, "Touchscreen"),
        (Disabled, "Off"),
    ] {
        for features in [0, PEN_TOUCH_EVENTS] {
            let mut settings = Settings::default();
            settings.stream.pointer_mode = mode;
            let mut r = Rig::new(settings);
            r.sink.features = features;
            r.open();
            let mut info = r.menu.host.info().clone();
            for permission in [Some(0x200), Some(0x800), Some(0), None] {
                info.permission = permission;
                r.menu.install_negotiated_info(&info);
                let native = mode == Multitouch && features == PEN_TOUCH_EVENTS;
                let suffix = if mode == Disabled || permission.is_none() {
                    ""
                } else if native && permission != Some(0x200) {
                    " · Host denies touch input"
                } else if !native && permission != Some(0x800) {
                    " · Host denies mouse input"
                } else {
                    ""
                };
                let quick = r.menu.page().unwrap();
                let touch = &quick.rows[1];
                assert_eq!(
                    touch.detail,
                    format!("{state}{suffix}"),
                    "{mode:?} / {features}"
                );
                assert!(!touch.disabled);
            }
        }
    }
}

#[test]
fn denied_pointer_preserves_translated_mode_and_touch_state() {
    let mut settings = Settings::default();
    settings.global.app_locale = "fr".into();
    settings.stream.pointer_mode = artemis_settings::PointerMode::Multitouch;
    let mut r = Rig::new(settings);
    r.sink.features = artemis_stream::PEN_TOUCH_EVENTS;
    r.open();
    let c = r.menu.catalog.clone().unwrap();
    let quick = r.menu.page().unwrap();
    assert_eq!(
        quick.rows[1].detail,
        format!("{} · Tactile bloqué par l’hôte", c.frontend("Touchscreen"))
    );
    r.activate(Action::Pointer);
    assert_eq!(
        r.menu.page().unwrap().rows[1].detail,
        format!("{} · Souris bloquée par l’hôte", c.frontend("Direct mouse"))
    );
}

#[test]
fn default_mouse_action_opens_directly_without_a_binding() {
    let mut r = Rig::new(Settings::default());
    let mut info = r.menu.host.info().clone();
    info.permission = None;
    r.menu.install_negotiated_info(&info);
    r.open();
    let page = r.menu.page().unwrap();
    assert_eq!(page.rows[1].label, "Touch screen");
    assert_eq!(page.rows[4].label, "Mouse mode");
    let mouse = page
        .rows
        .iter()
        .position(|row| row.label == "Mouse mode")
        .unwrap();
    assert!(page.rows[mouse].detail.is_empty());
    for _ in 0..mouse {
        r.press(Down);
    }
    r.press(A);
    assert_eq!(r.menu.model.page(), Page::Mouse);
    r.frame([]);
    assert_eq!(r.menu.cursor, Some([640, 360]));
    let mut layer = crate::layer::Layer::default();
    let mode = display::Mode::Handheld;
    assert!(layer.update(mode, r.menu.page()));
    let pixels = layer.draw().unwrap().rgba();
    assert!(pixels[..1280 * 660 * 4].iter().all(|&v| v == 0));
    assert!(pixels[1280 * 660 * 4..].iter().any(|&v| v != 0));
    r.press(Back);
    assert!(r.menu.page().is_none());
    r.pad.0.set(Pad {
        right: [1.0, 0.0],
        ..Default::default()
    });
    r.now += 10;
    let capture = r.input.sample(r.now);
    r.menu.frame(
        &mut r.input,
        capture,
        &r.sink,
        r.now,
        Size::new(1280, 720),
        Size::new(1280, 720),
    );
    let [x, y] = r.menu.cursor.unwrap();
    assert!(x > 640);
    assert_eq!(y, 360);
    assert!(r.sink.packets.borrow().contains(&Input::MousePosition {
        x: (x as f32 / 1280. * 32766.).round() as i16,
        y: 16383,
        width: 32767,
        height: 32767
    }));
    r.press(Start);
    assert_eq!(r.menu.cursor, None);
}

#[test]
fn negotiated_server_change_blocks_held_quit_input() {
    let mut r = Rig::new(Settings::default());
    r.open();
    r.activate(Action::Open(Page::ConfirmQuit));
    r.press(Down);
    r.press(Down);
    let mut info = r.menu.host.info().clone();
    info.hostname = "Fresh host".into();
    r.menu.install_negotiated_info(&info);
    assert_eq!(r.menu.model.page(), Page::ConfirmQuit);
    assert_eq!(r.frame([A]), Outcome::Continue);
    assert!(r.host.0.lock().unwrap().is_empty());
}

#[test]
fn disconnect_cancels_clipboard_before_join() {
    let mut r = Rig::new(Settings::default());
    r.menu.clipboard(Action::Fetch, 1);
    let Some((Job::Clipboard(_, token), _)) = &r.menu.worker else {
        panic!("no clipboard job")
    };
    let token = token.clone();
    assert!(!token.cancelled());
    r.menu.shutdown(|| {}).unwrap();
    assert!(token.cancelled());
}

#[test]
fn commands_and_clipboard_use_separate_transports_and_stale_paste_is_ignored() {
    let mut r = Rig::new(Settings::default());
    r.open();
    r.activate(Action::Open(Page::Shortcuts));
    r.activate(Action::Open(Page::Commands));
    let a = r
        .menu
        .model
        .rows()
        .into_iter()
        .find(|row| row.title.contains("estart"))
        .unwrap()
        .action;
    r.activate(a);
    assert_eq!(*r.sink.commands.borrow(), [1]);
    r.press(B);
    r.press(Rb);
    r.activate(Action::Open(Page::Clipboard));
    r.activate(Action::Fetch);
    r.wait_job();
    assert_eq!(r.menu.model.clipboard(), "fetched");
    let [Effect::Clipboard { request, .. }] = r.menu.model.activate(Action::Edit)[..] else {
        panic!()
    };
    r.menu.model.finish_clipboard(request, Ok("edited".into()));
    r.sink.packets.borrow_mut().clear();
    r.activate(Action::Paste);
    r.menu.model.back();
    r.wait_job();
    assert!(r.sink.packets.borrow().is_empty());
    r.activate(Action::Open(Page::Clipboard));
    r.activate(Action::Paste);
    r.wait_job();
    assert!(r.sink.packets.borrow().contains(&Input::Key {
        code: 0x56,
        pressed: true,
        modifiers: 0
    }));
    let calls = r.host.0.lock().unwrap();
    assert_eq!(calls.len(), 3);
    assert!(calls.iter().all(|(_, id)| *id != thread::current().id()));
}

#[test]
fn opening_chord_with_accept_held_cannot_disconnect_until_neutral() {
    for (swap, accept) in [(false, A), (true, B)] {
        let mut s = Settings::default();
        s.stream.swap_ui_ab = swap;
        let mut r = Rig::new(s);
        for _ in 0..2 {
            assert_eq!(r.frame([Back, Start, accept]), Outcome::Continue);
        }
        assert_eq!(r.frame([accept]), Outcome::Continue);
        assert_eq!(r.menu.model.page(), Page::Quick);
        assert_eq!(r.menu.page().unwrap().selected, 0);
        assert_eq!(r.frame([]), Outcome::Continue);
        for _ in 0..6 {
            r.press(Down);
        }
        r.press(accept);
        assert_eq!(r.menu.model.page(), Page::ConfirmQuit);
        assert_eq!(r.frame([accept]), Outcome::Disconnect { quit: false });
    }
}

#[test]
fn disconnect_needs_a_fresh_touch_after_opening() {
    let mut r = Rig::new(Settings::default());
    r.contact(&[(1, 291, 560)]);
    r.frame([Back, Start]);
    r.frame([Back, Start]);
    r.frame([]);
    r.contact(&[]);
    assert_eq!(r.menu.model.page(), Page::Quick);
    r.contact(&[(2, 291, 560)]);
    r.contact(&[]);
    assert_eq!(r.menu.model.page(), Page::ConfirmQuit);
    r.contact(&[(3, 291, 172)]);
    r.contact(&[]);
    assert_eq!(r.frame([]), Outcome::Disconnect { quit: false });
}

#[test]
fn confirmed_quit_is_only_an_intent_even_during_shutdown() {
    for quit in [false, true] {
        let mut r = Rig::new(Settings::default());
        r.open();
        for _ in 0..6 {
            r.press(Down);
        }
        r.press(A);
        assert_eq!(r.menu.model.page(), Page::ConfirmQuit);
        if quit {
            r.press(Down); // Cancel
            r.press(Down); // Disconnect and end session
        }
        assert_eq!(r.frame([A]), Outcome::Disconnect { quit });
        assert!(r.host.0.lock().unwrap().is_empty());
        r.menu.shutdown(|| {}).unwrap();
        assert!(r.host.0.lock().unwrap().is_empty());
    }
}

#[test]
fn benchmark_samples_while_hidden_and_exports_both_files() {
    let mut s = Settings::default();
    s.global.show_performance_tab = true;
    s.stream
        .set_pacing_preset(artemis_settings::PacingPreset::Extreme);
    let mut r = Rig::new(s);
    let dir = std::env::temp_dir().join(format!("artemis-menu-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    r.menu.configure("App", &dir, (1280, 720));
    let size = Size::new(1280, 720);
    r.menu.renderer_opened(true, false, size, size);
    r.menu.capture_queue(3, Default::default(), true, true);
    let mut early = crate::image_rotation::Startup::default();
    early
        .after_present(Some(0), || Ok::<_, ()>(Some((2, 9_000))))
        .unwrap();
    r.menu.capture_startup_images(early);
    assert_eq!(r.menu.trace_pump(), None);
    r.open();
    r.benchmark();
    r.activate(Action::StartBenchmark);
    assert_eq!(r.menu.trace_pump(), Some(true));
    assert!(r.menu.passive_recording());
    assert!(!r.menu.drain_active());
    r.menu.capture_route(Some("Direct USB"));
    r.menu.capture.active.as_mut().unwrap().network.rows.push([
        42, 9000, 500, 101, 199, 209, 6, 1, 4, 40, 115, 5, 0, 25, 1392, 0,
    ]);
    r.menu.capture.active.as_mut().unwrap().network.dropped = 2;
    r.press(B);
    let mut snapshot = StreamSnapshot::default();
    snapshot.pipeline.first_present = Some(Duration::ZERO);
    snapshot.queue.pacing = Some(r.menu.effective_pacing());
    for now in [0, 250] {
        r.menu.observe(
            now,
            &snapshot,
            &RuntimeMetadata::switch(bench::OperationMode::Handheld),
        );
    }
    // Decode two pictures after the last metrics tick. Only one is selected.
    let mut decoded = [0; bench::DECODE_COLUMNS.len()];
    decoded[..7].copy_from_slice(&[42, 101, 209, 10000, 13000, 0, 11000]);
    r.menu.capture_decoded().unwrap().push(decoded);
    r.menu
        .capture_decoded()
        .unwrap()
        .push([43; bench::DECODE_COLUMNS.len()]);
    r.menu.capture_present(
        [42, 10000, 13000, 14000, 15000, 1500, 30, 100, 0],
        Some(true),
        true,
        None,
        Some(20),
        &artemis_video::stats::PassTimes {
            gpu_us: Some(4000),
            ..Default::default()
        },
    );
    let mut detector = crate::presentation_delay::PresentationDelay::new(60, 6000);
    detector.submitted(41, 1000, 1200, 500);
    detector.blocked(true);
    r.menu.capture_delay_evidence(&detector);
    r.menu.capture_auto_omission(43, 31_000);
    let mut gpu = [0; 20];
    gpu[..3].copy_from_slice(&[1, 42, 1]);
    gpu[14..16].copy_from_slice(&[900, 1400]);
    gpu[19] = 2;
    assert!(r.menu.capture_gpu(gpu).is_none());
    gpu[..3].copy_from_slice(&[2, 42, 2]);
    r.menu.capture_gpu(gpu); // Retained redraw, never a fresh presentation.
    r.menu
        .capture_phase(true, Some(crate::phase::Message::Release));
    r.now += 300;
    r.reopen(Page::Performance);
    r.activate(Action::StopBenchmark);
    assert_eq!(r.menu.trace_pump(), None);
    assert!(r.menu.capture_decoded().is_none());
    // Post-stop edits and measurements must not relabel the saved run.
    r.menu
        .renderer_opened(false, true, size, Size::new(1920, 1080));
    r.menu.observe(
        500,
        &snapshot,
        &RuntimeMetadata::switch(bench::OperationMode::Docked),
    );
    r.menu.capture_gpu([99; 20]);
    r.benchmark();
    r.activate(Action::ViewBenchmark);
    r.wait_job();
    let result = r.menu.model.results.as_ref().unwrap();
    assert!(result.kind == artemis_overlay::ResultKind::Current);
    assert!(result.notes[0].contains("Short run"));
    assert_eq!(result.columns[1][0], "Queue wait");
    r.activate(Action::Results);
    r.activate(Action::SaveBenchmark);
    r.wait_job();
    let path = dir.join("benchmarks");
    let files = std::fs::read_dir(&path)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect::<Vec<_>>();
    assert_eq!(files.len(), 2);
    let json = files
        .iter()
        .find(|f| f.extension().unwrap() == "json")
        .unwrap();
    let data: serde_json::Value = serde_json::from_slice(&std::fs::read(json).unwrap()).unwrap();
    assert_eq!(data["network_columns"], serde_json::json!(network::COLUMNS));
    assert_eq!(
        data["network_frames"],
        serde_json::json!([[42, 9000, 500, 101, 199, 209, 6, 1, 4, 40, 115, 5, 0, 25, 1392, 0]])
    );
    assert_eq!(data["network_dropped_rows"], 2);
    assert!(data.get("runs").is_none() && data.get("drain").is_none());
    assert_eq!(data["runtime"]["operation_mode"], "handheld");
    assert_eq!(data["preset"], "Extreme");
    assert_eq!(data["route_sample"], "Direct USB");
    assert_eq!(data["triple_buffer"], true);
    assert_eq!(data["buffer_count"], 3);
    assert_eq!(data["swap_interval"], 0);
    assert_eq!(data["queue_settings"]["frames_queue_size"], 3);
    assert_eq!(data["presentation_modes"][0]["display"]["renderer_id"], 1);
    assert_eq!(
        data["decoded_columns"],
        serde_json::json!(bench::DECODE_COLUMNS)
    );
    assert_eq!(
        data["gpu_columns"],
        serde_json::json!(artemis_render::GPU_TRACE_COLUMNS)
    );
    assert_eq!(data["decoded"].as_array().unwrap().len(), 2);
    assert_eq!(data["decoded"][0], serde_json::json!(decoded));
    assert_eq!(
        data["presented"],
        serde_json::json!([[42, 10000, 13000, 14000, 15000, 1500, 30, 100, 0]])
    );
    assert_eq!(data["graphics"].as_array().unwrap().len(), 1);
    assert_eq!(data["graphics"][0][3], 4000);
    assert_eq!(data["queue_settings"]["auto_display_queue_recovery"], true);
    assert_eq!(data["queue_settings"]["early_image_acquisition"], true);
    assert_eq!(
        data["queue_settings"]["early_image_acquisition_effective"],
        true
    );
    assert_eq!(
        data["queue_settings"]["startup_images"]["attempts"][0],
        serde_json::json!([0, 2, 9000])
    );
    assert_eq!(data["queue_settings"]["startup_images"]["requested"], true);
    assert_eq!(data["queue_settings"]["startup_images"]["effective"], true);
    assert_eq!(data["queue_settings"]["startup_images"]["attempted"], 1);
    assert_eq!(data["queue_settings"]["startup_images"]["reason"], "active");
    assert_eq!(data["graphics"][0][14], 1);
    let recovery = &data["gpu_recovery"];
    assert_eq!(recovery["stats"]["reason"], "observing");
    assert_eq!(recovery["renderer_history"]["opened_at_frame"], 41);
    assert_eq!(recovery["renderer_history"]["cooldown_blocks"], 1);
    assert_eq!(data["auto_omissions"], serde_json::json!([[43, 31_000]]));
    assert_eq!(data["auto_omissions_dropped_rows"], 0);
    assert_eq!(data["gpu"].as_array().unwrap().len(), 2);
    assert_eq!(data["gpu"][0][1], 42);
    assert_eq!(data["gpu"][0][14], 900);
    assert_eq!(data["gpu"][1][2], 2);
    assert_eq!(data["gpu_fifo_dropped_rows"], 2);
    assert_eq!(data["fresh"]["gpu_retired"], 1);
    assert_eq!(data["fresh"]["gpu_timed"], 1);
    assert_eq!(data["phase_lock"]["releases_queued"], 1);
    assert_eq!(data["fresh"]["pipeline_ms_median"], 5.0);
    assert_eq!(data["presented_dropped_rows"], 0);
    r.activate(Action::ResetBenchmark);
    assert!(r.menu.capture.frozen.is_none());
    r.activate(Action::BenchmarkHistory);
    r.wait_job();
    let saved = r.menu.model.results.as_ref().unwrap();
    assert!(saved.kind == artemis_overlay::ResultKind::Benchmark);
    assert!(saved.heading.contains("2 samples"));
    r.activate(Action::Results);
    for file in files {
        assert!(std::fs::metadata(&file).unwrap().len() > 0);
        std::fs::remove_file(file).unwrap();
    }
    std::fs::remove_dir(path).unwrap();
    std::fs::remove_dir(dir).unwrap();
}

#[test]
fn extreme_reservation_is_scoped_to_the_automatic_recording() {
    let mut settings = Settings::default();
    settings.global.show_performance_tab = true;
    sweep::Launch::ExtremeRecovery.apply(&mut settings.stream);
    for arm in [None, Some(true), Some(false)] {
        let mut r = Rig::new(settings.clone());
        let size = Size::new(1280, 720);
        r.menu.renderer_opened(true, false, size, size);
        r.menu.configure("App", &std::env::temp_dir(), (1280, 720));
        assert!(r.menu.extreme_trial().is_none());
        for round in 0..2 {
            let assigned = arm.is_some() && round == 0;
            if assigned {
                r.menu.arm_extreme(1, arm.unwrap());
                let mut snapshot = StreamSnapshot::default();
                snapshot.pipeline.first_present = Some(Duration::ZERO);
                r.menu.observe_dashboard(0, &snapshot, &Default::default());
            } else {
                if !r.menu.visible() {
                    r.open();
                    r.benchmark();
                }
                r.activate(Action::StartBenchmark);
            }
            assert_eq!(r.menu.trace_pump(), Some(true));
            assert_eq!(r.menu.extreme_trial().is_some(), assigned);
            if assigned {
                let trial = r.menu.extreme_trial().unwrap();
                let meta = serde_json::to_value(trial.report()).unwrap();
                assert_eq!(meta["status"], "recording");
                assert_eq!(
                    meta["mode"],
                    if arm.unwrap() {
                        "normal_acquire"
                    } else {
                        "always_reserve"
                    }
                );
                if arm == Some(true) {
                    let mut row = [0; 20];
                    row[19] = 1;
                    r.menu.capture_gpu(row);
                } else {
                    r.menu
                        .renderer_opened(true, true, size, Size::new(1920, 1080));
                }
                r.menu
                    .extreme_trial()
                    .unwrap()
                    .after_present::<()>(true, || panic!())
                    .unwrap();
            }
            let delay = crate::presentation_delay::PresentationDelay::new(60, 6000);
            r.menu.capture_delay_evidence(&delay);
            if assigned {
                r.menu
                    .observe_dashboard(240_000, &Default::default(), &Default::default());
                // No presented frames. Preserve diagnostics but don't auto-resume.
                assert_eq!(
                    r.menu.model.comparison_status,
                    ComparisonStatus::ExtremeFailed { run: 1 }
                );
            } else {
                r.activate(Action::StopBenchmark);
            }
            let (trace, report) = r.menu.capture.frozen.as_ref().unwrap();
            let mut json = br#"{"test":true"#.to_vec();
            trace.write_run(&mut json, report).unwrap();
            json.push(b'}');
            let data: serde_json::Value = serde_json::from_slice(&json).unwrap();
            let trial = &data["gpu_recovery"]["renderer_history"]["reservation_trial"];
            if assigned {
                assert_eq!(
                    trial["status"],
                    if arm == Some(true) {
                        "trace_loss"
                    } else {
                        "capture_changed"
                    }
                );
                assert_eq!(trial["window_us"], 240_000_000);
            } else {
                assert!(trial.is_null());
            }
            if !assigned {
                r.activate(Action::ResetBenchmark);
            }
        }
    }
}

#[test]
fn manual_benchmark_tracks_subsample_mode_changes_and_keeps_a_bounded_prefix() {
    use artemis_settings::PacingPreset;
    let mut settings = Settings::default();
    settings.global.show_performance_tab = true;
    settings.stream.set_pacing_preset(PacingPreset::Extreme);
    let mut r = Rig::new(settings);
    let size = Size::new(1280, 720);
    r.menu.renderer_opened(true, false, size, size);
    r.open();
    r.benchmark();
    r.activate(Action::StartBenchmark);
    let start = r.now;
    let mut snapshot = StreamSnapshot::default();
    snapshot.pipeline.first_present = Some(Duration::ZERO);
    snapshot.delivery = Some(Default::default());
    snapshot.queue.pacing = Some(r.menu.effective_pacing());
    r.menu.observe(start, &snapshot, &Default::default());
    assert_eq!(r.menu.trace_pump(), Some(true));
    r.menu.capture_present(
        [1, 0, 0, 0, 1000, 0, 0, 0, 0],
        None,
        true,
        None,
        None,
        &Default::default(),
    );
    r.menu.model.back();
    r.activate(Action::LowLatency);
    assert_eq!(r.menu.effective_preset(), PacingPreset::LowLatency);
    assert_eq!(r.menu.trace_pump(), Some(false));
    r.menu.capture_present(
        [2, 0, 0, 0, 31000, 0, 0, 0, 1],
        None,
        true,
        None,
        None,
        &Default::default(),
    );
    r.menu
        .renderer_opened(true, true, size, Size::new(1920, 1080));
    for _ in 0..3 {
        r.activate(Action::LowLatency);
    }
    assert_eq!(r.menu.effective_preset(), PacingPreset::Extreme);
    assert_eq!(r.menu.trace_pump(), Some(false));
    r.menu.model.select_tab(Page::Performance);
    // Summary samples span an hour. The trace retains a 16,384-frame
    // prefix, including an unknown ID and a deliberate stall above 25 ms.
    for step in 1..=14_401 {
        r.menu
            .observe(start + step * 250, &snapshot, &Default::default());
    }
    for i in 0..16_386 {
        let mut row = [0; bench::DECODE_COLUMNS.len()];
        row[0] = if i == 0 { -1 } else { i + 2 };
        r.menu.capture_decoded().unwrap().push(row);
        let us = 32000 + i * 16667;
        r.menu.capture_present(
            [row[0], us - 1000, us - 500, us - 250, us, 0, 0, 0, 0],
            None,
            false,
            None,
            None,
            &Default::default(),
        );
        let mut gpu = [0; 20];
        gpu[..3].copy_from_slice(&[i + 1, row[0], 1]);
        r.menu.capture_gpu(gpu);
    }
    r.now = start + 14_402 * 250;
    r.activate(Action::StopBenchmark);
    r.benchmark();
    let (trace, mut report) = r.menu.capture.frozen.clone().unwrap();
    let samples = r.menu.model.benchmark.frozen().unwrap();
    r.activate(Action::StartBenchmark);
    assert_eq!(r.menu.trace_pump(), Some(true));
    assert!(r.menu.capture_decoded().unwrap().rows().is_empty());
    assert!(r.menu.capture.frozen.is_none());
    report.summary = trace.summarize(&samples);
    assert_eq!(report.summary.sample_count, 14_400);
    assert_eq!(report.summary.cadence.unwrap().pacing, None);
    let mut json = br#"{"test":true"#.to_vec();
    trace.write_run(&mut json, &report).unwrap();
    json.push(b'}');
    let data: serde_json::Value = serde_json::from_slice(&json).unwrap();
    assert_eq!(data["preset"], "Mixed or unknown");
    let modes = &data["presentation_modes"];
    assert_eq!(modes[1]["preset"], "Low Latency");
    assert_eq!(modes[1]["first_presented"], 1);
    assert_eq!(modes[2]["first_presented"], 2);
    assert_eq!(modes[2]["display"]["operation_mode"], "docked");
    assert_eq!(modes[2]["display"]["renderer_id"], 2);
    assert_eq!(modes[3]["preset"], "Extreme");
    assert_eq!(data["summary_dropped_samples"], 2);
    assert_eq!(data["presented_dropped_rows"], 4);
    assert_eq!(data["decoded_dropped_rows"], 2);
    assert_eq!(data["gpu_dropped_rows"], 2);
    for table in ["presented", "decoded", "graphics", "gpu"] {
        assert_eq!(data[table].as_array().unwrap().len(), 16_384);
    }
    assert_eq!(data["presented"][2][0], -1);
    assert_eq!(data["fresh"]["hitches"], 1);
    assert_eq!(data["fresh"]["menu_frames"], 1);
    assert_eq!(data["fresh"]["gap_ms_max"], 30.);
    // The summary reads the same frames, so the stall is not averaged out.
    let gap = report.summary.present_interval_ms;
    assert_eq!(gap.max, 30.);
    assert_eq!(data["present_interval_source"], "fresh frames");
    for (key, value) in [
        ("mean", gap.mean),
        ("median", gap.median),
        ("p95", gap.p95),
        ("p99", gap.p99),
    ] {
        assert_eq!(data["fresh"][format!("gap_ms_{key}")], value);
    }
    // A freeze of a quarter second or more used to be left out.
    let mut frozen = trace::Trace::start(&r.menu.capture, PacingPreset::Extreme, 0, 4, 0, None);
    let sampled = samples.summarize().present_interval_ms;
    assert_eq!(frozen.summarize(&samples).present_interval_ms, sampled);
    for us in [0, 16_667, 3_258_667] {
        frozen.presented.push([1, 0, 0, 0, us, 0, 0, 0, 0]);
    }
    let gap = frozen.summarize(&samples).present_interval_ms;
    assert_eq!((gap.min, gap.max), (16.667, 3242.));
}

#[test]
fn dashboard_keeps_benchmark_actions_first_and_only_supplemental_readings() {
    let mut settings = Settings::default();
    settings.global.show_performance_tab = true;
    let mut r = Rig::new(settings);
    r.menu.model.caps.benchmark_export = true;
    r.open();
    r.menu.model.select_tab(Page::Performance);
    let mut stream = StreamSnapshot::default();
    stream.pipeline.first_present = Some(Duration::ZERO);
    stream.queue.jitter_ms = 1.2;
    stream.delivery = Some(Default::default());
    let runtime = RuntimeMetadata::switch(bench::OperationMode::Handheld);
    r.menu.observe_dashboard(0, &stream, &runtime);
    assert!(r.menu.model.platform.is_empty());
    assert!(r.menu.model.metrics.is_none());
    let rows = r.menu.model.rows();
    assert_eq!(rows[0].action, Action::LowLatency);
    assert!(rows.iter().all(|row| row.title != "Host FPS"));
    r.activate(Action::StatsDetail);
    let rows = r.menu.model.rows();
    let compare = rows
        .iter()
        .position(|row| row.action == Action::Open(Page::Benchmark))
        .unwrap();
    let readings: Vec<_> = rows
        .iter()
        .enumerate()
        .filter(|(_, row)| row.action == Action::Info && row.title != "Delay recovery")
        .map(|(i, row)| {
            assert!(i > compare);
            row.title.as_str()
        })
        .collect();
    assert_eq!(
        readings,
        [
            "Host FPS",
            "Source FPS (RTP)",
            "Queue jitter",
            "Post-processing",
            "Scale / range"
        ]
    );
    r.benchmark();
    r.activate(Action::StartBenchmark);
    r.menu.model.back();
    r.menu.observe_dashboard(250, &stream, &runtime);
    assert_eq!(r.menu.model.rows()[0].action, Action::StopBenchmark);
    assert_eq!(r.menu.model.benchmark.sample_count(), 1);
    r.activate(Action::StopBenchmark);
    r.menu
        .observe_with_link(500, &stream, &runtime, bench::Link::Ethernet);
    assert!(r.menu.model.dashboard_details.is_none());
    assert!(r.menu.model.metrics.is_some());
    assert!(r.menu.model.rows().iter().any(|row| row.title == "Network"));
}

#[test]
fn performance_indicators_track_link_power_and_mode_changes() {
    let mut r = Rig::new(Settings::default());
    let stream = StreamSnapshot::default();
    let mut runtime = RuntimeMetadata::switch(bench::OperationMode::Handheld);
    runtime.cpu_clock_hz = 1_020_000_000;
    runtime.battery_percent = Some(0);
    runtime.battery_charging_enabled = Some(true);
    runtime.battery_power = bench::BatteryPower::Charging;
    r.menu
        .observe_with_link(0, &stream, &runtime, bench::Link::Wifi(0));
    let rows = &r.menu.model.platform;
    assert!(rows.contains(&("Wi-Fi signal".into(), "0 / 3".into())));
    assert!(rows.contains(&("Operation mode".into(), "handheld".into())));
    assert!(rows.contains(&("CPU".into(), "1020 MHz".into())));
    assert!(rows.contains(&("GPU".into(), "-".into())));
    assert!(rows.contains(&("Battery".into(), "0% · Charging".into())));

    runtime.battery_percent = Some(65);
    runtime.battery_power = bench::BatteryPower::OnBattery;
    runtime.operation_mode = bench::OperationMode::Docked;
    r.menu.observe_with_link(
        bench::SAMPLE_INTERVAL_MS,
        &stream,
        &runtime,
        bench::Link::Ethernet,
    );
    let rows = &r.menu.model.platform;
    assert!(rows.contains(&("Network".into(), "LAN".into())));
    assert!(rows.contains(&("Operation mode".into(), "docked".into())));
    assert!(rows.contains(&("Battery".into(), "65% · On battery".into())));

    r.menu.observe(
        2 * bench::SAMPLE_INTERVAL_MS,
        &stream,
        &RuntimeMetadata::default(),
    );
    let rows = &r.menu.model.platform;
    assert!(rows.contains(&("Battery".into(), "-".into())));
    assert!(rows.contains(&("Network".into(), "-".into())));
    assert!(rows.contains(&("Operation mode".into(), "-".into())));
}

#[test]
fn worker_gesture_transfers_to_menu_and_blocks_another_loan() {
    for (gesture, page) in [
        (Gesture::OpenOverlay, Page::Quick),
        (Gesture::ShowKeyboard, Page::Keyboard),
    ] {
        let mut rig = Rig::new(Settings::default());
        assert!(rig.menu.can_lend_input());
        rig.menu
            .accept_gameplay(&crate::lifecycle::gameplay::Report {
                submitted: true,
                gesture: Some(gesture),
                ..Default::default()
            });
        rig.frame(Buttons::default());
        assert_eq!(rig.menu.model.page(), page);
        assert_eq!(rig.menu.gameplay_focus(), page == Page::Keyboard);
        assert!(!rig.menu.can_lend_input());
        assert!(rig.menu.gameplay_submitted.is_none());
    }
}

#[test]
fn recovery_test_preserves_the_profile_and_attempts_only_during_hold() {
    let mut settings = Settings::default();
    settings.global.show_performance_tab = true;
    settings.global.show_developer_options = true;
    settings.stream.fps = 60;
    settings.stream.rcas = true;
    let mut rig = Rig::new(settings);
    let dir = std::env::temp_dir().join(format!(
        "aria-recovery-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    rig.menu.configure("App", &dir, (1280, 720));
    rig.menu.model.caps.drain_test = true;
    let original = rig.menu.effective_pacing();
    rig.open();
    rig.benchmark();
    rig.activate(Action::RecoveryTest);
    assert!(rig.menu.drain_active());
    let mut s = StreamSnapshot::default();
    s.pipeline.first_present = Some(Duration::ZERO);
    for step in 0..=640 {
        if step > 0 {
            for j in 0..15 {
                let id = (step - 1) * 15 + j + 1;
                let t = 1_000_000 + id * 1_000_000 / 60;
                assert!(rig.menu.effective_rcas());
                if let Some((budget, min)) = rig.menu.recovery_budget() {
                    assert!((161..=320).contains(&step));
                    assert_eq!((budget, min), (12_000, 0));
                    rig.menu.recovery_result([id, t, 300, budget.into(), id, 3]);
                    assert_eq!(rig.menu.recovery_budget(), None);
                }
                rig.menu.capture_present(
                    [id, t - 12_000, t - 8500, t, t + 300, 100, 200, 200, 0],
                    None,
                    false,
                    None,
                    Some(2),
                    &Default::default(),
                );
                if id % 6 == 0 {
                    let mut g = [0; 20];
                    g[1] = id;
                    g[2] = 1;
                    g[8] = t * 19;
                    g[13] = g[8] + 350_000;
                    g[14] = g[8] * 32 + 7_372_800;
                    g[15] = g[14] + 2_000_000;
                    g[16] = g[8] - 30;
                    g[17] = g[8] * 32;
                    g[18] = g[8] + 30;
                    rig.menu.capture_gpu(g);
                }
                assert!(rig.menu.drain_repeat().is_none());
            }
        }
        s.queue.pacing = Some(rig.menu.effective_pacing());
        rig.menu
            .observe(step as u64 * 250, &s, &RuntimeMetadata::default());
        if step < 640 && step % 160 == 0 {
            let arm = ["Stock", "Hold", "Post", "Phase"][step as usize / 160];
            assert_eq!(rig.menu.model.comparison_status.recovery_arm(), Some(arm));
        }
    }
    assert!(!rig.menu.drain_active());
    assert_eq!(rig.menu.effective_pacing(), original);
    rig.wait_job();
    let file = std::fs::read_dir(dir.join("benchmarks"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    assert!(file
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .starts_with("recovery_"));
    let data: serde_json::Value = serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap();
    let runs = data["runs"].as_array().unwrap();
    assert_eq!(runs.len(), 4);
    for (i, run) in runs.iter().enumerate() {
        assert_eq!(run["preset"], "Low Latency");
        let trial = &run["drain"];
        assert_eq!(trial["arm"], ["stock", "hold", "post", "phase"][i]);
        assert_eq!(trial["version"], 5);
        assert!(trial["event"].is_null());
        assert!(trial["restore"].is_null());
        assert!(trial["refill"].is_null());
        assert_eq!(trial["recovery"]["attempt"].is_array(), i == 1);
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn probe_search_failure_keeps_stage_and_omits_host_text() {
    let s = Search::first();
    let dir = std::env::temp_dir().join(format!("aria-failure-{}-{}", std::process::id(), s.id));
    std::fs::create_dir_all(dir.join("benchmarks")).unwrap();
    let err = artemis_host::Error::Host {
        code: 503,
        message: "untrusted host text".into(),
    };
    let mut settings = Settings::default();
    settings.stream.fps = 60;
    let mut rig = Rig::new(settings);
    rig.menu.configure("App", &dir, (1280, 720));
    rig.menu.model.caps.drain_test = true;
    rig.menu.start_search(s.clone());
    rig.menu.search_failure(&err);
    let record =
        std::fs::read_to_string(dir.join(format!("benchmarks/search_error_{}_1.json", s.id)))
            .unwrap();
    assert!(
        record.contains("display reset or presentation")
            && record.contains("503")
            && !record.contains("untrusted")
    );
    assert!(!rig.menu.abort_reset());
    let mut retry = s.clone();
    retry.attempt = 2;
    rig.menu.comparison = None;
    rig.menu.start_search(retry);
    assert!(rig.menu.abort_reset());
    assert!(!rig.menu.drain_active());
    assert!(rig.menu.outcome == Outcome::Continue);
    assert!(rig.menu.saved_search().is_none());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn probe_search_cancels_and_does_not_resume_on_failed_write() {
    let mut settings = Settings::default();
    settings.global.show_performance_tab = true;
    settings.global.show_developer_options = true;
    settings.stream.fps = 60;
    let mut rig = Rig::new(settings);
    rig.menu
        .configure("App", &std::env::temp_dir(), (1280, 720));
    rig.menu.model.caps.drain_test = true;
    rig.menu.start_search(Search::first());
    rig.open();
    rig.menu
        .observe(0, &StreamSnapshot::default(), &RuntimeMetadata::default());
    assert_eq!(
        rig.menu.model.comparison_status,
        ComparisonStatus::Cancelled
    );
    rig.menu.pending_search = Some(Search::first());
    rig.menu.model.comparison_status = ComparisonStatus::DrainSaved;
    assert!(rig.menu.saved_search().is_none());
    assert!(rig.menu.pending_search.is_none());
    rig.menu.model.back();
    rig.menu.model.comparison_status = ComparisonStatus::Failed;
    rig.menu.pending_search = Some(Search::first());
    assert!(rig.menu.saved_search().is_none());
    assert!(rig.menu.pending_search.is_none());
}

#[test]
fn probe_search_reuses_stream_and_resets_display_only_after_save() {
    let mut settings = Settings::default();
    settings.global.show_performance_tab = true;
    settings.global.show_developer_options = true;
    settings.stream.fps = 60;
    let dir = std::env::temp_dir().join(format!(
        "aria-search-{}-{}",
        std::process::id(),
        Search::first().id
    ));
    let mut rig = Rig::new(settings);
    rig.menu.configure("App", &dir, (1280, 720));
    rig.menu.model.caps.drain_test = true;
    rig.open();
    rig.menu.model.select_tab(Page::Performance);
    rig.menu.model.back();
    rig.menu.start_search(Search::first());
    let mut bins = Vec::new();
    for attempt in 1..=14 {
        rig.menu
            .renderer_opened(true, false, Size::new(1280, 720), Size::new(1280, 720));
        assert!(rig.menu.probe_active());
        let mut s = StreamSnapshot::default();
        s.pipeline.first_present = Some(Duration::ZERO);
        s.queue.pacing = Some(rig.menu.effective_pacing());
        let mut omissions = 0;
        for step in 0..=match attempt {
            1 => 64,
            2 => 84,
            _ => 44,
        } {
            if step == 21 {
                rig.menu.capture_startup(123, &[[attempt; 20]]);
            }
            if step > 20 {
                for j in 0..15 {
                    let i = (attempt - 1) * 1000 + (step - 21) * 15 + j + 1;
                    let t = i * 1_000_000 / 60;
                    let cpu = i * 320_000;
                    let mut r = [0; 20];
                    r[1] = i - 3;
                    r[2] = 1;
                    r[4] = i % 3;
                    r[8] = cpu;
                    let wait = match (attempt, omissions) {
                        (2, 0) => 32_000,
                        (2, 1) => 22_000,
                        (2, _) | (3, _) => 6_000,
                        _ => 340,
                    };
                    r[14] = cpu * 32 + wait * 6144 / 10;
                    r[15] = r[14] + 614400;
                    r[16] = cpu;
                    r[17] = cpu * 32;
                    r[18] = cpu + 2;
                    rig.menu.capture_gpu(r);
                    let c = drain::Candidate {
                        frame: i,
                        submitted_us: t - 8000,
                        decoded_us: t - 5000,
                        selected_us: t,
                        prepared: true,
                    };
                    if rig.menu.drain_selection(c, || (0, 0)) {
                        omissions += 1;
                        continue;
                    }
                    rig.menu.capture_present(
                        [i, t - 8000, t - 5000, t, t + 300, 0, 0, 0, 0],
                        None,
                        true,
                        None,
                        Some(3),
                        &Default::default(),
                    );
                    assert!(rig.menu.drain_repeat().is_none());
                }
            }
            rig.menu.observe(
                ((attempt - 1) * 22000 + step * 250) as u64,
                &s,
                &RuntimeMetadata::default(),
            );
        }
        assert_eq!(omissions, if attempt == 2 { 2 } else { 0 });
        assert!(!rig.menu.probe_active());
        rig.wait_job();
        let f = attempt as i32 * 1000 - 300;
        let t = attempt as u64 * 17_000_000;
        assert_eq!(rig.menu.search_boundary(f, t), attempt < 14);
        for j in 1..=5 {
            assert!(!rig
                .menu
                .search_boundary(f + j + 1, t + 33_334 + (j as u64 - 1) * 16_667));
        }
        assert!(rig.menu.saved_search().is_none());
        assert_eq!(
            std::fs::read_dir(dir.join("benchmarks")).unwrap().count(),
            attempt as usize
        );
    }
    for entry in std::fs::read_dir(dir.join("benchmarks")).unwrap() {
        let d: serde_json::Value =
            serde_json::from_slice(&std::fs::read(entry.unwrap().path()).unwrap()).unwrap();
        let r = &d["runs"][0];
        let s = &r["drain"]["probe"]["search"];
        assert_eq!(s["startup_gpu"][0][0], s["attempt"]);
        assert_eq!(s["vsync_tick"], 123);
        if s["attempt"].as_u64().unwrap() > 2 {
            bins.push(s["offset_us"].as_u64().unwrap());
        } else {
            assert!(s["offset_us"].is_null());
        }
        assert_eq!(
            r["presentation_modes"][0]["display"]["renderer_id"],
            s["attempt"]
        );
        if s["attempt"] != 1 {
            let rows = s["transition"].as_array().unwrap();
            assert_eq!(rows.len(), 6);
            assert_eq!(
                rows[1][1].as_u64().unwrap() - rows[0][1].as_u64().unwrap(),
                33_334
            );
        }
    }
    bins.sort();
    assert_eq!(
        bins,
        [0, 1389, 2778, 4167, 5556, 6944, 8333, 9722, 11111, 12500, 13889, 15278]
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn probe_rotation_keeps_one_renderer_and_runs_without_a_menu() {
    let mut settings = Settings::default();
    settings.global.show_performance_tab = true;
    settings.global.show_developer_options = true;
    settings.stream.fps = 60;
    let mut rig = Rig::new(settings);
    let dir = std::env::temp_dir().join(format!(
        "aria-rotation-{}-{}",
        std::process::id(),
        Search::first().id
    ));
    rig.menu.configure("App", &dir, (1280, 720));
    rig.menu.model.caps.drain_test = true;
    rig.menu
        .renderer_opened(true, false, Size::new(1280, 720), Size::new(1280, 720));
    rig.menu.start_silent_rotation(false);
    assert!(rig.menu.rotation_active());
    let mut snapshot = StreamSnapshot::default();
    snapshot.pipeline.first_present = Some(Duration::ZERO);
    snapshot.queue.pacing = Some(rig.menu.effective_pacing());
    let mut skipped = Vec::new();
    let mut redraws = Vec::new();
    for step in 0..=280 {
        let ms = step * 250;
        rig.now = ms + 100;
        rig.menu.observe(rig.now, &snapshot, &Default::default());
        rig.frame([]);
        assert!(!rig.menu.visible());
        if step < 280 {
            assert!(rig.menu.suppress_overlay());
        }
        if step == 20 {
            rig.menu.capture_startup(0, &vec![[0; 20]; 2500]);
        }
        if !(20..280).contains(&step) {
            continue;
        }
        for j in 0..15 {
            let i = (step as i64 - 20) * 15 + j + 1;
            let t = i * 1_000_000 / 60;
            let c = drain::Candidate {
                frame: i,
                submitted_us: t - 8000,
                decoded_us: t - 5000,
                selected_us: t,
                prepared: true,
            };
            let mut retired = [0; 20];
            retired[1] = i - 3;
            retired[2] = 1;
            retired[4] = i % 2;
            if i == 484 {
                let mut redraw = retired;
                redraw[1] = 480;
                redraw[2] = 8;
                rig.menu.capture_gpu(redraw);
            }
            rig.menu.capture_gpu(retired);
            if rig.menu.drain_selection(c, || (2, 3)) {
                skipped.push(i);
                continue;
            }
            if rig.menu.take_rotation_redraw(i) {
                redraws.push(i);
            }
            assert!(!rig.menu.take_rotation_redraw(i));
            rig.menu.probe_delay(|_| unreachable!());
            rig.menu.capture_present(
                [i, t - 8000, t - 5000, t, t + 300, 0, 0, 0, 0],
                None,
                true,
                None,
                Some(3),
                &Default::default(),
            );
            assert!(rig.menu.drain_repeat().is_none());
        }
    }
    assert_eq!(skipped, [1321, 2161]);
    assert_eq!(redraws, [481, 2162]);
    assert!(rig.menu.suppress_overlay());
    assert!(rig.menu.outcome == Outcome::Continue);
    assert!(!rig.menu.drain_active());
    rig.wait_job();
    assert!(rig.menu.saved_search().is_none());
    assert!(!rig.menu.suppress_overlay());
    assert_eq!(
        rig.menu.overlay().comparison_status,
        ComparisonStatus::DrainSaved
    );
    let mut hud = crate::hud::Hud::default();
    assert!(hud.update(artemis_display::Mode::Handheld, rig.menu.overlay(), 0));
    assert!(hud.draw(None).is_some());
    let file = std::fs::read_dir(dir.join("benchmarks"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    assert!(file
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .starts_with("rotation_"));
    let d: serde_json::Value = serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap();
    let r = &d["runs"][0];
    assert_eq!(r["presented"].as_array().unwrap().len(), 3898);
    assert_eq!(r["drain"]["probe"]["search"]["silent"], true);
    assert_eq!(r["drain"]["probe"]["stimuli"].as_array().unwrap().len(), 3);
    assert_eq!(
        r["drain"]["probe"]["search"]["startup_gpu"]
            .as_array()
            .unwrap()
            .len(),
        2500
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn probe_wifi_compares_five_silent_passes_without_skipping_frames() {
    let mut settings = Settings::default();
    settings.global.show_performance_tab = true;
    settings.global.show_developer_options = true;
    settings.stream.fps = 60;
    let mut arms = Vec::new();
    for parity in 0..2 {
        let mut rig = Rig::new(settings.clone());
        let mut search = Search::first();
        search.id = search.id / 2 * 2 + parity;
        search.rotation = true;
        search.silent = true;
        search.wifi_redraw = Some(true);
        let dir =
            std::env::temp_dir().join(format!("aria-wifi-{}-{}", std::process::id(), search.id));
        rig.menu.configure("App", &dir, (1280, 720));
        rig.menu.model.caps.drain_test = true;
        rig.menu.start_silent_rotation(true);
        assert!(rig.menu.wifi_comparison());
        // Same path, fixed launch parity.
        rig.menu.comparison = None;
        rig.menu.start_search(search);
        let mut order = Vec::new();
        for pass in 0..5i64 {
            rig.menu
                .renderer_opened(true, false, Size::new(1280, 720), Size::new(1280, 720));
            assert!(rig.menu.wifi_comparison());
            let mut s = StreamSnapshot::default();
            s.pipeline.first_present = Some(Duration::ZERO);
            s.queue.pacing = Some(rig.menu.effective_pacing());
            let mut redraws = 0;
            for step in 0..=120i64 {
                assert!(rig.menu.suppress_overlay() && !rig.menu.visible());
                rig.now = (pass * 40_000 + step * 250) as u64;
                rig.menu.observe(rig.now, &s, &Default::default());
                if !(20..120).contains(&step) {
                    continue;
                }
                for j in 0..15 {
                    let i = pass * 10_000 + (step - 20) * 15 + j + 1;
                    let t = i * 1_000_000 / 60;
                    let mut row = [0; 20];
                    row[1] = i - 3;
                    row[2] = 1;
                    row[4] = i % 2;
                    rig.menu.capture_gpu(row);
                    let c = drain::Candidate {
                        frame: i,
                        submitted_us: t - 8000,
                        decoded_us: t - 5000,
                        selected_us: t,
                        prepared: true,
                    };
                    assert!(!rig.menu.drain_selection(c, || unreachable!()));
                    redraws += usize::from(rig.menu.take_rotation_redraw(i));
                    rig.menu.capture_present(
                        [i, t - 8000, t - 5000, t, t + 300, 0, 0, 0, 0],
                        None,
                        true,
                        None,
                        Some(3),
                        &Default::default(),
                    );
                    assert!(rig.menu.drain_repeat().is_none());
                }
            }
            order.push(redraws);
            rig.wait_job();
            assert_eq!(
                rig.menu
                    .search_boundary(pass as i32 * 10_000 + 1600, rig.now * 1000),
                pass < 4
            );
        }
        assert!(!rig.menu.drain_active() && !rig.menu.suppress_overlay());
        assert_eq!(
            rig.menu.overlay().comparison_status,
            ComparisonStatus::DrainSaved
        );
        let mut saved = Vec::new();
        for entry in std::fs::read_dir(dir.join("benchmarks")).unwrap() {
            let path = entry.unwrap().path();
            assert!(path
                .file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .starts_with("wifi_rotation_"));
            let d: serde_json::Value =
                serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
            let p = &d["runs"][0]["drain"]["probe"];
            assert_eq!(d["runs"][0]["presented"].as_array().unwrap().len(), 1500);
            assert_eq!(p["stimuli"].as_array().unwrap().len(), 1);
            saved.push((
                p["search"]["attempt"].as_u64().unwrap(),
                usize::from(p["search"]["wifi_redraw"].as_bool().unwrap()),
            ));
        }
        saved.sort_unstable();
        assert_eq!(saved.iter().map(|v| v.1).collect::<Vec<_>>(), order);
        arms.push(order);
        std::fs::remove_dir_all(dir).unwrap();
    }
    assert_eq!(arms, [[1, 1, 0, 0, 1], [1, 0, 1, 1, 0]]);
}

#[test]
fn probe_exports_one_run_and_restores_profile() {
    let mut settings = Settings::default();
    settings.global.show_performance_tab = true;
    settings.global.show_developer_options = true;
    settings.stream.fps = 60;
    let mut rig = Rig::new(settings);
    let dir = std::env::temp_dir().join(format!(
        "aria-probe-{}-{:?}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    rig.menu.configure("App", &dir, (1280, 720));
    rig.menu.model.caps.drain_test = true;
    let original = rig.menu.effective_pacing();
    rig.open();
    rig.benchmark();
    rig.activate(Action::BacklogProbe);
    assert!(rig.menu.probe_active());
    let mut s = StreamSnapshot::default();
    s.pipeline.first_present = Some(Duration::ZERO);
    let runtime = RuntimeMetadata::default();
    for step in 0..=280 {
        s.queue.pacing = Some(rig.menu.effective_pacing());
        rig.menu.observe(step * 250, &s, &runtime);
        if step == 21 {
            rig.menu.probe_delay(|_| unreachable!());
            rig.menu
                .capture_present([1; 9], None, true, None, Some(3), &Default::default());
            rig.menu.stop_probe("Menu opened");
        }
    }
    assert!(!rig.menu.probe_active());
    assert_eq!(rig.menu.effective_pacing(), original);
    rig.wait_job();
    let file = std::fs::read_dir(dir.join("benchmarks"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    assert!(file
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .starts_with("backlog_"));
    let d: serde_json::Value = serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap();
    assert_eq!(d["runs"].as_array().unwrap().len(), 1);
    assert_eq!(d["runs"][0]["drain"]["probe"]["phase"], "Menu opened");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn drain_test_exports_paired_trials_and_restores_after_cancel_or_completion() {
    let mut settings = Settings::default();
    settings.global.show_performance_tab = true;
    settings.global.show_developer_options = true;
    settings.stream.fps = 60;
    settings.stream.rcas = true;
    let mut rig = Rig::new(settings);
    let dir = std::env::temp_dir().join(format!(
        "aria-drain-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    rig.menu.configure("App", &dir, (1280, 720));
    rig.menu.model.caps.drain_test = true;
    let original = rig.menu.effective_pacing();
    rig.open();
    rig.benchmark();
    rig.activate(Action::DrainTest);
    assert!(rig.menu.drain_active());
    assert!(!rig.menu.drain_recording());
    rig.frame([]); // Release the activation buttons before reopening.
    rig.reopen(Page::Performance);
    rig.activate(Action::ComparePacing);
    assert!(!rig.menu.drain_active());
    assert_eq!(rig.menu.effective_pacing(), original);
    assert!(!dir.exists());
    rig.benchmark();
    rig.activate(Action::DrainTest);
    assert!(rig.menu.drain_active());
    let mut s = StreamSnapshot::default();
    s.pipeline.first_present = Some(Duration::ZERO);
    let runtime = RuntimeMetadata::default();
    let mut skips = 0;
    for step in 0..=640 {
        if step != 0 {
            for j in 0..15 {
                let id = (step - 1) * 15 + j;
                let t = 1_000_000 + id * 1_000_000 / 60;
                let p = drain::Candidate {
                    frame: id,
                    submitted_us: t - 10000,
                    decoded_us: t - 6500,
                    selected_us: t,
                    prepared: true,
                };
                if rig.menu.drain_selection(p, || {
                    skips += 1;
                    (150, 9000)
                }) {
                    continue;
                }
                rig.menu.capture_present(
                    [id, t - 10000, t - 6500, t, t + 300, 150, 9000, 240, 0],
                    None,
                    false,
                    None,
                    Some(2),
                    &Default::default(),
                );
                if let Some(repeat) = rig.menu.drain_repeat() {
                    assert_eq!(repeat, drain::Repeat::Refill);
                    rig.menu.drain_repeated(repeat);
                }
                rig.menu.capture_gpu([id; 20]);
            }
        }
        s.queue.pacing = Some(rig.menu.effective_pacing());
        rig.menu.observe(step as u64 * 250, &s, &runtime);
    }
    assert_eq!(skips, 2);
    assert!(!rig.menu.drain_active());
    assert_eq!(rig.menu.effective_pacing(), original);
    assert_eq!(rig.menu.changes().count(), 0);
    rig.wait_job();
    assert_eq!(
        rig.menu.model.comparison_status,
        ComparisonStatus::DrainSaved
    );
    let file = std::fs::read_dir(dir.join("benchmarks"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    assert!(file
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .starts_with("drain_"));
    let data: serde_json::Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    let runs = data["runs"].as_array().unwrap();
    assert_eq!(data["capture_ms"], 35000);
    assert_eq!(runs.len(), 4);
    for (i, run) in runs.iter().enumerate() {
        assert_eq!(
            run["preset"],
            ["Extreme", "Extreme", "Low Latency", "Low Latency"][i]
        );
        assert_ne!(run["drain"]["arm"], runs[3 - i]["drain"]["arm"]);
        let skipped = run["drain"]["arm"] == "skip";
        let marker = &run["drain"]["event"];
        assert_eq!(marker["prepared"], true);
        assert_eq!(marker["acquire_us"].as_u64(), skipped.then_some(150));
        assert_eq!(marker["fence_us"].as_u64(), skipped.then_some(9000));
        let rows = run["presented"].as_array().unwrap();
        assert_eq!(skipped, i % 2 == 1);
        assert_eq!(rows.len(), 2100 - usize::from(skipped));
        let trial = &run["drain"];
        assert_eq!(trial["version"], 3);
        assert_eq!(trial["gpu_columns"], data["gpu_columns"]);
        assert!(run.get("gpu").is_none());
        assert_eq!(trial["gpu"].as_array().unwrap().len(), rows.len());
        assert!(trial["restore"].is_null());
        assert_eq!(trial["refill"]["submitted"], skipped);
        assert_eq!(trial["refill"]["attempted"], skipped);
        let age = trial["refill"]["presented_us"].as_i64().unwrap()
            - marker["selected_us"].as_i64().unwrap();
        assert!((10_000_000..10_020_000).contains(&age));
        assert_eq!(run["graphics"].as_array().unwrap().len(), rows.len());
        let graphics = run["graphics"].as_array().unwrap();
        assert_eq!(graphics.first().unwrap()[12], 1);
        assert_eq!(graphics.iter().filter(|g| g[12] == 0).count(), 180);
        assert_eq!(graphics.last().unwrap()[12], 1);
        assert_eq!(rows.iter().any(|p| p[0] == marker["frame"]), !skipped);
        assert_eq!(run["fresh"]["hitches"], u64::from(skipped));
        assert_eq!(
            run["report"]["stats"]["present_interval_ms"]["max"],
            run["fresh"]["gap_ms_max"]
        );
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn pacing_comparison_exports_four_isolated_runs_and_restores_profile() {
    let mut s = Settings::default();
    s.global.show_performance_tab = true;
    let mut r = Rig::new(s);
    let dir = std::env::temp_dir().join(format!(
        "aria-compare-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    r.menu.configure("App", &dir, (1280, 720));
    r.menu
        .renderer_opened(false, true, Size::new(960, 540), Size::new(1920, 1080));
    let original = r.menu.effective_pacing();
    r.open();
    r.benchmark();
    r.activate(Action::ComparePacing);
    assert!(!r.menu.visible());
    let mut s = StreamSnapshot::default();
    s.pipeline.first_present = Some(Duration::ZERO);
    let runtime = RuntimeMetadata::default();
    for step in 0usize..=560 {
        s.decoded_video = Some(artemis_benchmark::DecodedVideo {
            width: 960 + step.saturating_sub(1) as u32 / 140 * 16,
            height: 540,
            codec: "H.264",
        });
        let mode = r.menu.effective_pacing();
        assert_eq!(
            mode,
            artemis_overlay::pacing_mode(
                artemis_settings::PacingPreset::ALL[step.saturating_sub(1usize) / 140]
            )
        );
        s.queue.pacing = Some(mode);
        let tracing = r.menu.trace_pump();
        assert_eq!(tracing.is_some(), r.menu.passive_recording());
        if let Some(trace) = r.menu.capture_decoded() {
            assert_eq!(tracing, Some(step % 140 == 21));
            trace.push([step as i64; bench::DECODE_COLUMNS.len()]);
            let mut gpu = [0; 20];
            gpu[..3].copy_from_slice(&[step as i64, step as i64, 1]);
            r.menu.capture_gpu(gpu);
            if mode == artemis_video::pacing::Pacing::Extreme {
                r.menu.capture_phase(
                    true,
                    Some(crate::phase::Message::Report {
                        samples: 30,
                        lead_ns: -500_000,
                        spread_ns: 750_000,
                    }),
                );
            }
            let sampled = step % 2 == 0;
            r.menu.capture_present(
                [step as i64; 9],
                Some(false),
                !sampled,
                match step % 3 {
                    0 => None,
                    1 => Some(0),
                    _ => Some(360 * 62),
                },
                Some(0),
                &artemis_video::stats::PassTimes {
                    gpu_us: sampled.then_some(3330),
                    post_process_us: sampled.then_some(2330),
                    sharpen_us: sampled.then_some(2330),
                    ..Default::default()
                },
            );
        }
        r.menu.observe(step as u64 * 250, &s, &runtime);
        if step < 560 {
            let ComparisonStatus::Running {
                index,
                warmup,
                seconds,
                remaining,
                ..
            } = r.menu.model.comparison_status
            else {
                panic!()
            };
            assert_eq!(index, step / 140 + 1);
            assert_eq!(warmup, step % 140 < 20);
            assert_eq!(remaining, 140 - (step / 4) as u64);
            assert_eq!(
                seconds,
                if warmup { 5 } else { 35 } - (step % 140 / 4) as u64
            );
        }
    }
    assert_eq!(r.menu.effective_pacing(), original);
    assert_eq!(r.menu.changes().count(), 0);
    assert!(!r.menu.model.comparison_status.running());
    r.wait_job();
    assert_eq!(r.menu.model.comparison_status, ComparisonStatus::Saved);
    let path = dir.join("benchmarks");
    let file = std::fs::read_dir(&path)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let data: serde_json::Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    let runs = data["runs"].as_array().unwrap();
    assert_eq!(runs.len(), 4);
    assert_eq!(data["triple_buffer"], false);
    assert_eq!(data["buffer_count"], 2);
    assert_eq!(data["swap_interval"], 1);
    assert_eq!(data["swap_interval_source"], "default");
    assert_eq!(
        data["decoded_columns"],
        serde_json::json!(bench::DECODE_COLUMNS)
    );
    assert_eq!(data["network_columns"], serde_json::json!(network::COLUMNS));
    assert_eq!(
        data["early_post_fence"],
        cfg!(all(
            feature = "switch-early-post-fence",
            feature = "switch-gpu-overlap"
        ))
    );
    let graphics = data["graphics_columns"].as_array().unwrap();
    let column = |name: &str| graphics.iter().position(|c| c == name).unwrap();
    for run in runs {
        assert_eq!(run["network_frames"], serde_json::json!([]));
        assert_eq!(run["network_dropped_rows"], 0);
    }
    for (i, (run, mode)) in runs
        .iter()
        .zip(artemis_settings::PacingPreset::ALL)
        .enumerate()
    {
        let video = &run["report"]["decoded_video"];
        assert_eq!(video["width"], 960 + i * 16);
        assert_eq!(video["height"], 540);
        assert_eq!(video["codec"], "H.264");
        assert_eq!(run["preset"], mode.label());
        assert_eq!(
            run["report"]["summary"]["duration_seconds"].as_f64(),
            Some(30.)
        );
        assert_eq!(run["decoded"].as_array().unwrap().len(), 120);
        assert_eq!(
            run["decoded"][0].as_array().unwrap().len(),
            bench::DECODE_COLUMNS.len()
        );
        assert_eq!(run["presented"].as_array().unwrap().len(), 120);
        assert_eq!(run["presentation_modes"][0]["preset"], mode.label());
        assert_eq!(run["gpu"].as_array().unwrap().len(), 120);
        assert_eq!(run["gpu"][0][1], run["presented"][0][0]);
        assert!(run.get("drain").is_none());
        if mode.label() == "Extreme" {
            assert_eq!(run["phase_lock"]["reports_queued"], 120);
            assert_eq!(run["phase_lock"]["last_lead_ns"], -500_000);
            assert_eq!(run["phase_lock"]["negotiated"], true);
        } else {
            assert!(run.get("phase_lock").is_none());
        }
        let rows = run["graphics"].as_array().unwrap();
        assert_eq!(rows.len(), 120);
        for (frame, row) in run["presented"].as_array().unwrap().iter().zip(rows) {
            let step = frame[0].as_u64().unwrap();
            assert_eq!(row.as_array().unwrap().len(), graphics.len());
            assert_eq!(row[column("direct")], step % 2);
            assert_eq!(row[column("consumer_running_behind")], 0);
            assert_eq!(row[column("cpu_submit_us")], 0);
            assert_eq!(row[column("retired_dither_us")], -1);
            assert_eq!(
                row[column("retired_sharpen_us")],
                if step % 2 == 0 { 2330 } else { -1 }
            );
            assert_eq!(
                row[column("overlay_upload_pixels")],
                [-1, 0, 22320][(step % 3) as usize]
            );
        }
    }
    // An older export has no route or normalized hitch count.
    let mut legacy = data.clone();
    legacy.as_object_mut().unwrap().remove("route_sample");
    legacy.as_object_mut().unwrap().remove("graphics_columns");
    legacy.as_object_mut().unwrap().remove("early_post_fence");
    for row in legacy["runs"].as_array_mut().unwrap() {
        row["fresh"].as_object_mut().unwrap().remove("hitches");
        row.as_object_mut().unwrap().remove("graphics");
    }
    let older = path.join("pacing_9.json");
    let broken = path.join("pacing_10.json");
    std::fs::write(&older, serde_json::to_vec(&legacy).unwrap()).unwrap();
    std::fs::write(&broken, b"{").unwrap();
    r.reopen(Page::Performance);
    r.benchmark();
    r.activate(Action::Results);
    r.wait_job();
    let latest = r.menu.model.results.as_ref().unwrap();
    assert_eq!(latest.columns[2][0], "Balanced");
    let stamp = latest.stamp;
    for (i, mode) in artemis_settings::PacingPreset::ALL.iter().enumerate() {
        r.activate(Action::ModeDetails(i));
        let detail = r.menu.model.active_result().unwrap();
        assert!(detail.heading.starts_with(mode.label()));
        assert_eq!(detail.columns[3][0], "Pipeline");
        assert!(r.menu.worker.is_none());
        assert_eq!(r.menu.effective_pacing(), original);
    }
    r.press(B);
    assert_eq!(r.menu.model.active_result().unwrap().details.len(), 4);
    r.activate(Action::OlderRun);
    r.wait_job();
    assert_eq!(r.menu.model.results.as_ref().unwrap().stamp, 9);
    r.activate(Action::NewerRun);
    r.wait_job();
    assert_eq!(r.menu.model.results.as_ref().unwrap().stamp, stamp);
    r.activate(Action::Results);
    assert!(r.menu.model.results.is_none());
    assert_eq!(r.menu.effective_pacing(), original);
    assert_eq!(r.menu.changes().count(), 0);
    for f in [older, broken, file] {
        std::fs::remove_file(f).unwrap();
    }
    std::fs::remove_dir(path).unwrap();
    std::fs::remove_dir(dir).unwrap();
}

#[test]
fn pacing_comparison_cancel_restores_immediately() {
    let mut s = Settings::default();
    s.global.show_performance_tab = true;
    let mut r = Rig::new(s);
    r.menu.configure("App", &std::env::temp_dir(), (1280, 720));
    let original = r.menu.effective_pacing();
    r.open();
    r.benchmark();
    r.activate(Action::ComparePacing);
    assert!(r.menu.model.comparison_status.running());
    r.frame([]); // Release the activation buttons before reopening.
    r.reopen(Page::Performance);
    r.activate(Action::ComparePacing);
    assert!(!r.menu.model.comparison_status.running());
    assert_eq!(r.menu.effective_pacing(), original);
    assert!(r.menu.worker.is_none());
    assert_eq!(r.menu.changes().count(), 0);
}

#[test]
fn tapping_a_row_leaves_the_scrolled_list_where_it_is() {
    let mut s = Settings::default();
    s.global.show_performance_tab = true;
    s.global.show_developer_options = true;
    let mut r = Rig::new(s);
    r.open();
    r.menu.model.select_tab(Page::Performance);
    r.menu
        .observe_dashboard(0, &Default::default(), &Default::default());
    r.activate(Action::StatsDetail);
    r.frame([]);
    r.contact(&[(1, 291, 560)]);
    for y in [500, 420, 340, 260, 200] {
        r.now += 30;
        r.contact(&[(1, 291, y)]);
    }
    r.now += 200;
    r.contact(&[(1, 291, 200)]);
    r.contact(&[]);
    for _ in 0..60 {
        r.frame([]);
    }
    let before = r.menu.page().unwrap().visible_rows();
    assert!(before.start > 0);
    let at = |r: &Rig| {
        let rows = r.menu.model.rows();
        rows.iter().position(|x| x.action == Action::Logs).unwrap()
    };
    let index = at(&r);
    r.contact(&[(2, 291, 146 + 71 * (index - before.start) as u32)]);
    r.contact(&[]);
    r.frame([]);
    assert_eq!(r.menu.model.focused(), Some(Action::Logs));
    assert_eq!(r.menu.page().unwrap().visible_rows(), before);
}

#[test]
fn a_held_stick_steps_a_choice_once_and_ignores_the_weaker_axis() {
    let mut s = Settings::default();
    s.global.show_performance_tab = true;
    s.global.show_developer_options = true;
    let mut r = Rig::new(s);
    r.open();
    r.menu.model.select_tab(Page::Performance);
    r.activate(Action::ShowFps);
    r.press(Down);
    assert_eq!(r.menu.model.focused(), Some(Action::FpsPosition));
    let before = r.menu.model.live().fps_position;
    let stick = |r: &mut Rig, left: [f32; 2], frames: usize| {
        for _ in 0..frames {
            r.now += 10;
            r.pad.0.set(Pad {
                left,
                ..Default::default()
            });
            let capture = r.input.sample(r.now);
            r.menu.frame(
                &mut r.input,
                capture,
                &r.sink,
                r.now,
                Size::default(),
                Size::new(1280, 720),
            );
        }
    };
    stick(&mut r, [1.0, 0.0], 100);
    let stepped = r.menu.model.live().fps_position;
    assert_ne!(stepped, before);
    // Easing off without returning to rest is still the same push.
    stick(&mut r, [0.5, 0.0], 10);
    stick(&mut r, [0.9, 0.0], 100);
    assert_eq!(r.menu.model.live().fps_position, stepped);
    // A push that is mostly downward only moves the cursor.
    stick(&mut r, [0.0, 0.0], 5);
    stick(&mut r, [0.7, 0.9], 1);
    assert_ne!(r.menu.model.focused(), Some(Action::FpsPosition));
    assert_eq!(r.menu.model.live().fps_position, stepped);
}

#[test]
fn a_held_direction_stops_at_the_last_row_and_a_fresh_press_wraps() {
    let mut r = Rig::new(Settings::default());
    r.open();
    let first = r.menu.model.focused();
    for _ in 0..500 {
        r.frame([Down]);
    }
    let last = r.menu.model.focused();
    assert_ne!(last, first);
    let rows = r.menu.model.rows();
    assert_eq!(
        last,
        rows.iter().rfind(|row| row.enabled).map(|row| row.action)
    );
    r.frame([]);
    r.press(Down);
    assert_eq!(r.menu.model.focused(), first);
}

fn tap_key(r: &mut Rig, row: usize, col: usize) {
    r.pad.1.set(key_touch(row, col));
    r.frame([]);
    r.pad.1.set(Peripherals::default());
    r.frame([]);
    r.frame([]);
}
#[test]
fn address_shortcut_releases_ctrl_before_typing() {
    let mut r = touch_keyboard();
    tap_key(&mut r, 3, 4);
    tap_key(&mut r, 1, 8);
    tap_key(&mut r, 0, 0);
    assert_eq!(
        key_packets(&r),
        [
            (163, true),
            (76, true),
            (76, false),
            (163, false),
            (81, true),
            (81, false)
        ]
    );
}
#[test]
fn double_tap_locks_shift_until_tapped_again() {
    let mut r = touch_keyboard();
    tap_key(&mut r, 2, 0);
    tap_key(&mut r, 2, 0);
    tap_key(&mut r, 0, 0);
    tap_key(&mut r, 0, 0);
    tap_key(&mut r, 2, 0);
    assert_eq!(
        key_packets(&r),
        [
            (161, true),
            (81, true),
            (81, false),
            (81, true),
            (81, false),
            (161, false)
        ]
    );
}
#[test]
fn tap_desktop_then_dismiss_above_keys() {
    let mut r = touch_keyboard();
    let mut sample = key_touch(0, 0);
    sample.touches[0].y = 30;
    r.pad.1.set(sample);
    r.frame([]);
    r.pad.1.set(Peripherals::default());
    r.frame([]);
    assert!(r.menu.visible());
    for pressed in [true, false] {
        assert!(r
            .sink
            .packets
            .borrow()
            .contains(&Input::MouseButton { button: 1, pressed }));
    }
    r.sink.packets.borrow_mut().clear();
    let mut sample = key_touch(0, 0);
    for i in 0..3 {
        sample.touch_count = i + 1;
        sample.touches[i as usize] = key_touch(0, i as usize).touches[0];
        sample.touches[i as usize].id = i;
        sample.touches[i as usize].y = 30;
        r.pad.1.set(sample);
        r.frame([]);
    }
    r.frame([]);
    assert!(!r.menu.visible());
    assert!(key_packets(&r).is_empty());
    assert!(!r
        .sink
        .packets
        .borrow()
        .iter()
        .any(|p| matches!(p, Input::MouseButton { .. })));
}

#[test]
fn drag_from_desktop_stays_a_drag_over_the_keyboard() {
    let mut r = touch_keyboard();
    let mut sample = key_touch(0, 0);
    sample.touches[0].y = 30;
    r.pad.1.set(sample);
    r.frame([]);
    r.pad.1.set(key_touch(0, 0));
    r.frame([]);
    r.pad.1.set(Peripherals::default());
    r.frame([]);
    let packets = r.sink.packets.borrow();
    assert_eq!(
        packets
            .iter()
            .filter(|p| matches!(p, Input::MousePosition { .. }))
            .count(),
        2
    );
    for pressed in [true, false] {
        assert!(packets.contains(&Input::MouseButton { button: 1, pressed }));
    }
    assert!(key_packets(&r).is_empty());
    assert!(r.menu.visible());
}

#[test]
fn hold_shift_for_two_keys_then_lift() {
    let mut r = touch_keyboard();
    let mut sample = key_touch(2, 0);
    r.pad.1.set(sample);
    r.frame([]);
    r.now += 80;
    r.frame([]);
    for col in 0..2 {
        sample.touch_count = 2;
        sample.touches[1] = key_touch(0, col).touches[0];
        sample.touches[1].id = 5;
        r.pad.1.set(sample);
        r.frame([]);
        sample.touch_count = 1;
        r.pad.1.set(sample);
        r.frame([]);
        r.frame([]);
    }
    r.pad.1.set(Peripherals::default());
    r.frame([]);
    assert_eq!(
        key_packets(&r),
        [
            (161, true),
            (81, true),
            (81, false),
            (87, true),
            (87, false),
            (161, false)
        ]
    );
}

#[test]
fn key_down_is_immediate_and_only_desktop_chords_dismiss() {
    for count in [3, 4] {
        let mut r = gesture_keyboard(count);
        let mut sample = key_touch(0, 0);
        r.pad.1.set(sample);
        r.frame([]);
        assert_eq!(key_packets(&r), [(81, true)]);
        sample.touch_count = count as _;
        for (i, finger) in sample.touches[..count as usize]
            .iter_mut()
            .enumerate()
            .skip(1)
        {
            *finger = artemis_pad::Finger {
                id: i as u32 + 10,
                x: 100 * i as u32,
                y: 30,
            };
        }
        r.pad.1.set(sample);
        r.frame([]);
        assert!(r.menu.visible());
        sample.touches[0].y = 30;
        r.pad.1.set(sample);
        r.frame([]);
        assert!(r.menu.visible());
        r.pad.1.set(Peripherals::default());
        r.frame([]);
        assert_eq!(key_packets(&r), [(81, true), (81, false)]);
        sample.touch_count = (count - 1) as _;
        r.pad.1.set(sample);
        r.frame([]);
        assert!(r.menu.visible());
        sample.touch_count = count as _;
        r.pad.1.set(sample);
        r.frame([]);
        assert!(!r.menu.visible());
        r.frame([]);
        assert!(!r.menu.visible());
    }
}

#[test]
fn rollover_releases_ctrl_before_next_letter_in_same_frame() {
    let mut r = touch_keyboard();
    tap_key(&mut r, 3, 4);
    r.pad.1.set(key_touch(1, 8));
    r.frame([]);
    let mut q = key_touch(0, 0);
    q.touches[0].id = 9;
    r.pad.1.set(q);
    r.frame([]);
    assert_eq!(
        key_packets(&r),
        [
            (163, true),
            (76, true),
            (76, false),
            (163, false),
            (81, true)
        ]
    );
}

#[test]
fn controller_shortcuts_consume_tapped_ctrl() {
    for button in [X, Y, Lb, Rb] {
        let mut r = Rig::new(Settings::default());
        r.open();
        r.focus_keyboard();
        r.press(A);
        tap_key(&mut r, 3, 4);
        r.press(button);
        let events = key_packets(&r);
        assert_eq!(events[0], (163, true));
        assert_ne!(events[1].0, 163);
        assert_eq!(events[2], (163, false));
    }
}

#[test]
fn physical_key_and_desktop_click_consume_virtual_ctrl() {
    for keyboard in [true, false] {
        let mut r = touch_keyboard();
        tap_key(&mut r, 3, 4);
        let mut sample = Peripherals::default();
        if keyboard {
            sample.key_count = 1;
            sample.keys[0].bits[0] = 1 << 20;
        } else {
            sample.touch_count = 1;
            sample.touches[0].y = 30;
        }
        r.pad.1.set(sample);
        r.frame([]);
        r.pad.1.set(Peripherals::default());
        r.frame([]);
        assert!(key_packets(&r).contains(&(163, false)));
    }
}

#[test]
fn full_layout_shortcuts_release_all_tapped_modifiers() {
    let grid = artemis_overlay::keyboard::Grid::new(1, 0);
    for codes in [
        &[162, 67][..],
        &[162, 86],
        &[162, 160, 84],
        &[164, 9],
        &[91, 82],
        &[165, 81],
    ] {
        let mut s = Settings::default();
        s.stream.keyboard_type = 1;
        let mut r = Rig::new(s);
        r.open();
        r.focus_keyboard();
        r.press(A);
        for &code in codes {
            let cap = grid.rows.iter().flatten().find(|c| {
                matches!(c.button.action, artemis_locale::Action::Key(k) if k.code() as u16 == code)
            }).unwrap();
            let mut sample = key_touch(0, 0);
            sample.touches[0].x = cap.rect[0] as u32 + 10;
            sample.touches[0].y = cap.rect[1] as u32 + 10;
            r.pad.1.set(sample);
            r.frame([]);
            r.pad.1.set(Peripherals::default());
            r.frame([]);
        }
        let events = key_packets(&r);
        assert_eq!(events.len(), codes.len() * 2, "{events:?}");
        assert_eq!(
            events[..codes.len()],
            codes.iter().map(|&code| (code, true)).collect::<Vec<_>>()
        );
        assert_eq!(events[codes.len()], (*codes.last().unwrap(), false));
        for &code in codes {
            assert!(events.contains(&(code, true)) && events.contains(&(code, false)));
        }
    }
}

#[test]
fn desktop_brush_waits_for_distance_not_time_and_chords_cancel_clicks() {
    for count in [3, 4] {
        let mut r = gesture_keyboard(count);
        let mut sample = key_touch(0, 0);
        sample.touches[0].y = 30;
        r.pad.1.set(sample);
        r.frame([]);
        sample.touches[0].y += 12;
        r.pad.1.set(sample);
        r.frame([]);
        assert!(!r
            .sink
            .packets
            .borrow()
            .iter()
            .any(|p| matches!(p, Input::MouseButton { .. })));
        for n in 2..=count {
            sample.touch_count = n as _;
            sample.touches[n as usize - 1] = artemis_pad::Finger {
                id: n as u32 + 5,
                x: n as u32 * 100,
                y: 30,
            };
            r.pad.1.set(sample);
            r.frame([]);
        }
        r.pad.1.set(Peripherals::default());
        r.frame([]);
        assert!(!r.menu.visible());
        assert!(!r
            .sink
            .packets
            .borrow()
            .iter()
            .any(|p| matches!(p, Input::MouseButton { .. })));
    }
    let mut r = touch_keyboard();
    let mut sample = key_touch(0, 0);
    sample.touches[0].y = 30;
    r.pad.1.set(sample);
    r.frame([]);
    sample.touches[0].x += 13;
    r.pad.1.set(sample);
    r.frame([]);
    assert!(r.sink.packets.borrow().contains(&Input::MouseButton {
        button: 1,
        pressed: true
    }));
}

#[test]
fn pan_steps_work_by_touch_and_repeat_while_held() {
    let steps = Action::PanSteps { vertical: false };
    for swap in [false, true] {
        let mut s = Settings::default();
        s.stream.swap_ui_ab = swap;
        let (accept, cancel) = if swap { (B, A) } else { (A, B) };
        let mut r = Rig::new(s);
        r.open();
        r.menu.model.select_tab(Page::Display);
        r.activate(Action::Open(Page::ZoomOptions));
        let effects = r.menu.model.slide(Action::Zoom, 1.);
        r.menu.apply(effects, &mut r.input, &r.sink, r.now);
        let tap = |r: &mut Rig, x, y| {
            r.contact(&[(1, x, y)]);
            r.contact(&[]);
        };
        // A tap on Horizontal pan, below Zoom, only selects it. Its track
        // still drags. The controller opens the buttons.
        tap(&mut r, 120, 205);
        assert_eq!(r.menu.model.page(), Page::ZoomOptions);
        assert_eq!(r.menu.model.focused(), Some(Action::PanX));
        r.press(accept);
        assert_eq!(r.menu.model.page(), Page::HorizontalPan);
        // Four buttons share the second row. The gaps between them do nothing.
        for _ in 0..3 {
            tap(&mut r, 350, 220);
        }
        assert_eq!(r.input.transform.pan, [0.03, 0.]);
        tap(&mut r, 100, 220);
        assert_eq!(r.input.transform.pan, [-0.07, 0.]);
        tap(&mut r, 230, 220);
        tap(&mut r, 291, 220);
        assert_eq!(r.input.transform.pan, [-0.08, 0.]);
        tap(&mut r, 470, 220);
        assert_eq!(r.input.transform.pan, [0.02, 0.]);
        tap(&mut r, 200, 290);
        assert_eq!(r.input.transform.pan, [0., 0.]);
        r.contact(&[(5, 291, 172)]);
        r.contact(&[(5, 400, 172)]);
        r.contact(&[]);
        assert!(r.input.transform.pan[0] > 0.2);
        assert_eq!(r.menu.model.focused(), Some(Action::PanX));

        tap(&mut r, 200, 290);
        r.press(Up);
        r.press(Left);
        assert_eq!(r.menu.model.focused(), Some(steps));
        // One step at once, then more after the usual delay.
        r.frame([accept]);
        assert_eq!(r.input.transform.pan[0], 0.01);
        for _ in 0..34 {
            r.frame([accept]);
        }
        assert_eq!(r.input.transform.pan[0], 0.01);
        for _ in 0..31 {
            r.frame([accept]);
        }
        assert_eq!(r.input.transform.pan[0], 0.05);
        r.frame([]);
        // Holding the press that opens the page never reaches a step.
        r.press(cancel);
        assert_eq!(r.menu.model.page(), Page::ZoomOptions);
        let pan = r.input.transform.pan;
        for _ in 0..60 {
            r.frame([accept]);
        }
        assert_eq!(r.input.transform.pan, pan);
        assert_eq!(r.menu.model.page(), Page::HorizontalPan);
    }
}

#[test]
fn vsync_follows_pacing_until_overridden_for_this_stream() {
    use artemis_settings::PacingPreset::*;
    for (preset, on) in [
        (Extreme, false),
        (LowLatency, false),
        (Balanced, true),
        (Smooth, false),
    ] {
        let mut settings = Settings::default();
        settings.global.show_performance_tab = true;
        settings.stream.set_pacing_preset(preset);
        let mut r = Rig::new(settings);
        r.menu.offer_preset_clock();
        assert_eq!(r.menu.live().display_clock, Some(on));
        r.open();
        r.menu.model.select_tab(Page::Performance);
        for expected in [Extreme, LowLatency, Balanced, Smooth] {
            for _ in 0..4 {
                if r.menu.live().profile.pacing_preset() == expected {
                    break;
                }
                r.activate(Action::LowLatency);
            }
            assert_eq!(r.menu.live().profile.pacing_preset(), expected);
            assert_eq!(r.menu.align_video(true, false), expected == Balanced);
        }
        r.activate(Action::DisplayClock);
        r.activate(Action::LowLatency);
        assert_eq!(r.menu.live().profile.pacing_preset(), Extreme);
        assert!(r.menu.align_video(true, false));
        r.activate(Action::DisplayClock);
        assert!(!r.menu.align_video(true, false));
        r.activate(Action::LowLatency);
        r.activate(Action::LowLatency);
        assert!(r.menu.align_video(true, false));
    }
}

/// Each pass is one stream: open the saved library, offer the row as play()
/// does, toggle it in the menu and save as the stream ends.
#[test]
fn vsync_choice_resets_on_reconnect_with_or_without_a_preset() {
    use crate::{hosts::Library, live_settings::LiveSettings};
    for (n, (performance, preset)) in [(true, false), (true, true), (false, false), (false, true)]
        .into_iter()
        .enumerate()
    {
        let home = std::env::temp_dir().join(format!("artemis-vsync-{}-{n}", std::process::id()));
        std::fs::create_dir(&home).unwrap();
        let mut library = Library::open(&home).unwrap();
        library.settings.global.show_performance_tab = performance;
        library
            .remember(artemis_library::Host {
                address: "test.invalid".into(),
                ..Default::default()
            })
            .unwrap();
        if preset {
            let id = library.profiles.create("Named", None);
            library.select_profile(0, Some(&id)).unwrap();
        }
        let profiles = std::fs::read(home.join("profile.json")).ok();
        for toggle in [true, false, true, false] {
            let mut library = Library::open(&home).unwrap();
            let volume = library.settings.stream.volume;
            let mut pending = LiveSettings::new(&library, 0).unwrap();
            let key = library.hosts.list()[0].profile_key("");
            let profile = library.settings.effective_profile(&library.profiles, key);
            assert_eq!(profile.id.is_empty(), !preset);
            let mut r = Rig::with_profile(library.settings.clone(), profile);
            assert_eq!(r.menu.live().display_clock, None);
            let before = r.menu.live().profile.pacing_preset().vsync_default();
            r.menu.offer_preset_clock();
            // Known before any frame runs.
            assert_eq!(r.menu.live().display_clock, Some(before));
            r.menu.clock_status((true, 37, 2, 1));
            assert_eq!(r.menu.align_video(true, false), before);
            r.open();
            assert_eq!(r.menu.align_video(true, false), before);
            assert!(!r.menu.align_video(false, false));
            assert!(!r.menu.align_video(true, true));
            r.menu.model.select_tab(if performance {
                Page::Performance
            } else {
                Page::Options
            });
            let detail = |r: &Rig| {
                let rows = r.menu.model.rows();
                let row = rows.iter().find(|row| row.action == Action::DisplayClock);
                row.unwrap().detail.clone()
            };
            let shown = |on| {
                if on {
                    "On · 37 ticks · 2 late"
                } else {
                    "Off"
                }
            };
            assert_eq!(detail(&r), shown(before));
            if toggle {
                r.activate(Action::DisplayClock);
                assert_eq!(r.menu.live().display_clock, Some(!before));
                assert_eq!(r.menu.align_video(true, false), !before);
                assert_eq!(detail(&r), shown(!before));
            }
            // A preset still keeps this stream's volume to itself.
            r.menu.adjust_volume(-5);
            let changes: Vec<_> = r.menu.changes().collect();
            pending.record(changes.into_iter(), r.menu.live());
            pending.save(&mut library).unwrap();
            let saved = Library::open(&home).unwrap().settings;
            let json = std::fs::read_to_string(home.join("settings.json")).unwrap();
            assert!(!json.contains("rust_vsync_aligned_pacing"));
            assert_eq!(saved.stream.volume == volume, preset);
        }
        assert_eq!(std::fs::read(home.join("profile.json")).ok(), profiles);
        std::fs::remove_dir_all(home).unwrap();
    }
}
