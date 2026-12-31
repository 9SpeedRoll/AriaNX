use super::*;
use artemis_display::Layout;
use artemis_input::{Button, Motors, MAX_CONTROLLERS};
use artemis_pad::{Finger, Pads, Peripherals, Sample};
use artemis_settings::{Profile, Settings};
use artemis_stream::{Input, PEN_TOUCH_EVENTS};
use artemis_video::presentation::Size;
use std::{cell::Cell, rc::Rc};

#[derive(Clone, Default)]
struct Panel(Rc<Cell<Peripherals>>);

impl Backend for Panel {
    fn sample(&mut self, _: &mut [Sample; MAX_CONTROLLERS]) -> usize {
        0
    }
    fn peripherals(&mut self) -> Peripherals {
        self.0.get()
    }
    fn rumble(&mut self, _: u32, _: Motors) -> bool {
        true
    }
    fn suspend(&mut self) -> bool {
        true
    }
}

impl Panel {
    fn session(&self) -> PlayingInput<Self> {
        PlayingInput::new(
            Pads::new(self.clone()),
            &Settings::default(),
            &Profile::default(),
        )
    }

    fn touch(&self, points: &[[u32; 2]]) {
        let mut raw = Peripherals {
            touch_count: points.len() as u32,
            ..Default::default()
        };
        for (id, &[x, y]) in points.iter().enumerate() {
            raw.touches[id] = Finger {
                id: id as u32,
                x,
                y,
            };
        }
        self.0.set(raw);
    }
}

const HAND: Mode = Mode::Handheld;
const ON: PointerMode = PointerMode::Multitouch;

fn enabled() -> VirtualControls {
    VirtualControls {
        options: Options {
            virtual_pad: true,
            local_pinch: true,
        },
        ..Default::default()
    }
}

fn forward(input: &mut PlayingInput<Panel>, now: u64) -> Vec<Input> {
    let screen = Size::new(1280, 720);
    let mut sent = Vec::new();
    input.sample(now);
    assert!(input.submit(
        now,
        PEN_TOUCH_EVENTS,
        screen,
        screen,
        |packet| {
            sent.push(packet);
            true
        },
        |_| {}
    ));
    sent
}

#[test]
fn explicit_independent_options_and_safe_defaults() {
    let dir = std::env::temp_dir().join(format!("artemis-virtual-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let path = dir.join("virtual_controls.ini");
    let mut input = Panel::default().session();
    let mut controls = VirtualControls::load(&dir, false);
    controls
        .sync(
            &mut input,
            HAND,
            ON,
            Settings::load(&dir).unwrap().global.pinch_to_zoom,
        )
        .unwrap();
    assert!(!input.pinch);
    assert_eq!(input.sample(0).controllers, 0);
    assert!(!path.exists());

    std::fs::write(&path, "\u{feff}# gesture only\r\nlocal_pinch = true\r\n").unwrap();
    let mut controls = VirtualControls::load(&dir, false);
    controls
        .sync(
            &mut input,
            HAND,
            ON,
            Settings::load(&dir).unwrap().global.pinch_to_zoom,
        )
        .unwrap();
    assert!(input.pinch);
    for mode in [
        PointerMode::NaturalTrackpad,
        PointerMode::GamingTrackpad,
        PointerMode::Absolute,
        PointerMode::AbsoluteSwapped,
        PointerMode::Disabled,
    ] {
        controls.sync(&mut input, HAND, mode, true).unwrap();
        assert!(!input.pinch);
    }
    controls.sync(&mut input, HAND, ON, true).unwrap();
    assert!(input.pinch);
    let mut settings = Settings::load(&dir).unwrap();
    settings.global.pinch_to_zoom = false;
    settings.save(&dir).unwrap();
    assert!(!Settings::load(&dir).unwrap().global.pinch_to_zoom);
    std::fs::remove_file(dir.join("settings.json")).unwrap();
    assert_eq!(input.sample(1).controllers, 0);
    controls.sync(&mut input, Mode::Docked, ON, true).unwrap();
    assert!(!input.pinch);

    std::fs::write(&path, "virtual_pad=true\nlocal_pinch=false").unwrap();
    let mut controls = VirtualControls::load(&dir, true);
    controls
        .sync(
            &mut input,
            HAND,
            ON,
            Settings::load(&dir).unwrap().global.pinch_to_zoom,
        )
        .unwrap();
    assert_eq!(input.sample(2).controllers, 0);
    let mut controls = VirtualControls::load(&dir, false);
    controls
        .sync(
            &mut input,
            HAND,
            ON,
            Settings::load(&dir).unwrap().global.pinch_to_zoom,
        )
        .unwrap();
    assert!(!input.pinch);
    assert_eq!(input.sample(3).controllers, 1);
    std::fs::remove_file(path).unwrap();
    std::fs::remove_dir_all(dir).unwrap();

    for bad in [
        "virtual_pad=yes",
        "virtual_pad=true\nlocal_pinch=1",
        "virtual_pad=true\nvirtual_pad=false",
        "virtual_pad=true\ninvalid",
    ] {
        assert!(Options::read(bad.as_bytes()).is_none());
    }
    assert!(Options::read(&[b' '; 1025][..]).is_none());
}

#[test]
fn held_pad_and_two_free_fingers_coexist_without_host_gestures() {
    let panel = Panel::default();
    let mut input = panel.session();
    let mut controls = enabled();
    controls.sync(&mut input, HAND, ON, true).unwrap();
    assert_eq!(input.sample(0).controllers, 1);
    panel.touch(&[[1170, 520], [520, 360], [760, 360]]);
    let sent = forward(&mut input, 1);
    assert!(sent
        .iter()
        .any(|p| matches!(p, Input::Controller(c) if c.buttons == Button::A as u32)));
    assert!(sent
        .iter()
        .all(|p| matches!(p, Input::Controller(_) | Input::ControllerArrival { .. })));
    controls.sync(&mut input, HAND, ON, true).unwrap();
    panel.touch(&[[1170, 520], [400, 360], [880, 360]]);
    assert!(forward(&mut input, 2).is_empty());
    assert!((input.transform.zoom - 2.).abs() < 0.001);

    // Docking with the button still down must release the synthetic pad.
    controls.sync(&mut input, Mode::Docked, ON, true).unwrap();
    assert!(!input.pinch);
    assert_eq!(input.sample(3).controllers, 0);
    let sent = forward(&mut input, 4);
    assert!(sent
        .iter()
        .any(|p| matches!(p, Input::Controller(c) if c.active_mask == 0 && c.buttons == 0)));
    assert!(sent.iter().all(|p| matches!(p, Input::Controller(_))));
}

#[test]
fn debug_text_and_pad_keep_independent_caches() {
    let mut controls = enabled();
    let mut input = Panel::default().session();
    controls.sync(&mut input, HAND, ON, true).unwrap();
    let mut hud = Frame::new(HAND);
    hud.rgba_mut().fill(0);
    let pixel = [255, 20, 40, 255];
    hud.rgba_mut()[..4].copy_from_slice(&pixel);
    let plain = controls.compose(HAND, false, None).unwrap().to_vec();
    let composed = controls.compose(HAND, false, Some(&hud)).unwrap();
    assert_eq!(composed[..4], pixel);
    assert!(composed[4..] == plain[4..]);
    assert!(controls.compose(HAND, false, None).unwrap() == plain);
    assert!(controls.compose(HAND, true, Some(&hud)).unwrap() == hud.rgba());
    assert!(controls.compose(Mode::Docked, false, None).is_none());
}

#[test]
fn menu_replaces_pad_until_dismissal_and_reset_restores_texture() {
    let mut layer = Layer::default();
    let mut input = Panel::default().session();
    let mut controls = enabled();
    controls
        .sync(&mut input, HAND, PointerMode::Disabled, true)
        .unwrap();
    assert!(!input.pinch);
    assert_eq!(input.sample(0).controllers, 0);
    assert!(controls.update(&mut layer, HAND, None).is_none());
    controls.sync(&mut input, HAND, ON, true).unwrap();
    let pixels = controls.update(&mut layer, HAND, None).unwrap().unwrap();
    let alpha = |x, y| pixels[(y * 1280 + x) * 4 + 3];
    assert_eq!(pixels.len(), 1280 * 720 * 4);
    assert_eq!(alpha(640usize, 360usize), 0);
    let profile = TouchProfile::default();
    for c in &profile.landscape {
        let [l, t, w, h] = c.rect;
        let x = ((l + w / 2.) * 1280.) as usize;
        let y = ((t + h / 2.) * 720.) as usize;
        assert_eq!(alpha(x, y), (255. * c.opacity).round() as u8, "{}", c.id);
    }
    assert!(controls.update(&mut layer, HAND, None).is_none());
    let menu = || {
        let mut page = Page::rows("Quick actions", ["Keyboard"]);
        page.layout = Layout::Overlay;
        Some(page)
    };
    let page = controls.update(&mut layer, HAND, menu()).unwrap().unwrap();
    assert_eq!(page[3], 160);
    assert!(controls.update(&mut layer, HAND, menu()).is_none());
    assert_eq!(
        controls.update(&mut layer, HAND, None).unwrap().unwrap()[3],
        0
    );
    controls.reset(&mut layer);
    assert!(matches!(
        controls.update(&mut layer, HAND, None),
        Some(Some(_))
    ));
    controls
        .sync(&mut input, HAND, PointerMode::Disabled, true)
        .unwrap();
    assert!(matches!(
        controls.update(&mut layer, HAND, None),
        Some(None)
    ));
    assert!(controls.update(&mut layer, HAND, None).is_none());
}
