//! A real codec-to-SDL smoke test. Never open the user's library or a host.
use crate::{
    devices::{Devices, SdlPads},
    sdl::Event,
    settings,
    ui::Ui,
    Console, Library, Result, Window,
};
use artemis_audio::stream::{AudioStatus, StreamAudio};
use artemis_client::{
    control::{Endpoint, Transport},
    controls::{Outcome, Queue, StreamMenu},
    playing_input::PlayingInput,
};
use artemis_pad::Pads;
use artemis_playback::Options;
use artemis_settings::Settings;
use artemis_stream::Input;
use artemis_stream::{AudioRenderer, OpusConfig, HEVC_MAIN10, STEREO};
use artemis_video::presentation::ScaleMode;
use artemis_video::presentation::{DisplayTransform, Rotation, Size};
use std::cell::RefCell;
use std::{
    env, fs,
    thread::sleep,
    time::{Duration, Instant},
};

pub fn run() -> Result<()> {
    let ui = Ui::new(Window::open(true)?, &crate::Desktop);
    let home = env::temp_dir().join(format!("artemis-desktop-test-{}", std::process::id()));
    fs::create_dir(&home)?;
    let menus = (|| -> Result<()> {
        let mut console = Console::new(Library::open(&home)?);
        let hosts = console.page();
        if !hosts.tabs.iter().any(|t| t == "Saved hosts") {
            return Err("Host menu unavailable".into());
        }
        ui.draw(&hosts)?;
        let prefs = settings(console.library_mut(), &ui.platform.locale())?.display();
        if prefs.rows.is_empty() {
            return Err("Empty settings page".into());
        }
        ui.draw(&prefs)?;
        Ok(())
    })();
    // The profile store creates defaults on first open.
    let profile = home.join("profile.json");
    if profile.exists() {
        fs::remove_file(profile)?;
    }
    fs::remove_dir(&home)?;
    menus?;
    video(&ui.window)?;
    controls(&ui)?;
    audio(&ui.window)?;
    drop(ui);
    if !Window::closed() {
        return Err("SDL subsystem still initialized".into());
    }
    println!("Passed menus, scheduled HEVC, video transforms, Quick Actions, performance dashboard, keyboard grid, key holds and languages, retained-frame redraw, hotplug, input release, Opus, packet loss and SDL shutdown.");
    Ok(())
}

fn video(window: &Window) -> Result<()> {
    let data = include_bytes!("../../decoder/tests/data/red.hevc");
    let (renderer, receiver) = artemis_playback::channel(4).ok_or("Fixture queue failed")?;
    if !renderer.configure(HEVC_MAIN10, 64, 48, 60) {
        return Err("HEVC configuration failed".into());
    }
    renderer.begin();
    let mut player = crate::player(
        window,
        receiver,
        Options {
            threads: 1,
            ..Default::default()
        },
    )?;
    player.set_pacing(
        artemis_playback::telemetry::Pacing::LowLatency,
        window.refresh(),
    );
    // A live decoder retains reference pictures until the next access unit.
    // Exercise steady-state presentation without explicitly draining FFmpeg.
    for i in 0..4 {
        if !renderer.enqueue(
            i + 1,
            true,
            i as u64 * 16667,
            std::iter::once(data.as_slice()),
        ) {
            return Err("Fixture rejected".into());
        }
    }
    let deadline = Instant::now() + Duration::from_secs(2);
    #[cfg(any(windows, target_os = "linux"))]
    loop {
        if matches!(window.poll(), Some(Event::VideoReady)) {
            break;
        }
        if Instant::now() >= deadline {
            return Err("Missing SDL video wakeup".into());
        }
        window.wait_input(Duration::from_millis(50));
    }
    let next = loop {
        if let Some(frame) = player
            .pump_scheduled()
            .map_err(|_| "Scheduled decode failed")?
        {
            break frame;
        }
        if Instant::now() > deadline {
            return Err(format!(
                "Scheduled frame unavailable after {} decoded frames",
                player.metrics().decoded
            )
            .into());
        }
        player.wait_for_video(Duration::from_millis(2));
    };
    let image = next
        .frame
        .to_nv12(false)
        .map_err(|_| "Fixture conversion failed")?;
    let mut pixels = [0u8; 8];
    window.video(
        &image,
        ScaleMode::Fit,
        Default::default(),
        &mut vec![],
        Some(&mut pixels),
    )?;
    if pixels[0] < 200 || pixels[1] > 40 || pixels[2] > 40 || pixels[4..7] != [0; 3] {
        return Err(format!("Expected red center and black side bar, got {pixels:?}").into());
    }
    player.record_presentation(&next, false, Default::default(), None);
    if player.metrics().presented != 1 {
        return Err("Missing scheduler telemetry".into());
    }
    for mode in [ScaleMode::Fill, ScaleMode::Stretch] {
        window.video(
            &image,
            mode,
            Default::default(),
            &mut vec![],
            Some(&mut pixels),
        )?;
        if pixels[4] < 200 || pixels[5] > 40 || pixels[6] > 40 {
            return Err(format!("Unexpected side bar in {mode:?} mode {pixels:?}").into());
        }
    }
    let transform = DisplayTransform {
        rotation: Rotation::Deg90,
        zoom: 1.5,
        pan: [0.2, -0.5],
    };
    window.draw(
        Size::new(64, 48),
        ScaleMode::Fit,
        transform,
        Some(&mut pixels),
    )?;
    if pixels[0] < 200 || pixels[4] != 0 {
        return Err("Rotation and zoom presentation failed".into());
    }
    if !player.can_redraw(&next) {
        return Err("Live frame unexpectedly expired".into());
    }
    renderer.halt();
    if player.can_redraw(&next) {
        return Err("Retained frame outlived its decoder generation".into());
    }
    Ok(())
}

fn audio(window: &Window) -> Result<()> {
    // Same 5 ms stereo fixture as audio/tests/native.rs.
    let tone = &[
        0xec, 0xb5, 0x29, 0x44, 0x19, 0x4f, 0x76, 0x65, 0x44, 0xd4, 0xf1, 0x4f, 0x41, 0xa9, 0x4b,
        0x6f, 0xe1, 0xd3, 0xcf, 0x81, 0x6e, 0x13, 0x84, 0xc0, 0x46, 0x73, 0xbe, 0x7e, 0x5e, 0x7b,
        0xa2, 0xf8, 0x16, 0x4c, 0x3b, 0xc0, 0x5f, 0x98, 0x07, 0x2c,
    ];
    let (audio, control) = StreamAudio::sdl(0);
    let config = OpusConfig {
        sample_rate: 48000,
        channel_count: 2,
        streams: 1,
        coupled_streams: 1,
        samples_per_frame: 240,
        mapping: [0, 1, 0, 0, 0, 0, 0, 0],
    };
    if audio.init(STEREO, config) != 0 {
        return Err(format!("Audio init failed {:?}", control.status()).into());
    }
    if !window.dummy() {
        return Err("Unexpected SDL driver in isolated test".into());
    }
    audio.start();
    audio.play(Some(tone));
    audio.play(None);
    let deadline = Instant::now() + Duration::from_secs(2);
    while control.diagnostics().missing == 0
        && !control.shutdown_requested()
        && Instant::now() < deadline
    {
        sleep(Duration::from_millis(2));
    }
    audio.stop();
    audio.cleanup();
    let s = control.diagnostics();
    if control.status() != AudioStatus::Stopped
        || (s.packets, s.missing, s.decode_errors, s.driver_errors) != (1, 1, 0, 0)
    {
        return Err(format!("Audio fixture failed {s:?}").into());
    }
    Ok(())
}

// Transport and input stay in memory, even when this runs on a connected PC.
#[derive(Clone)]
struct Fixture;
impl Transport for Fixture {
    fn send(&self, _: &str, request: &artemis_host::Request) -> Result<Vec<u8>> {
        if !request.path.starts_with("/serverinfo") {
            return Err("Unexpected test request".into());
        }
        Ok(br#"<root status_code="200"><appversion>7.1.0</appversion><GsVersion>Apollo</GsVersion><PairStatus>1</PairStatus><currentgame>1</currentgame><state>BUSY</state><ServerCodecModeSupport>1</ServerCodecModeSupport></root>"#.to_vec())
    }
}
#[derive(Default)]
struct Packets(RefCell<Vec<Input>>);
impl Queue for Packets {
    fn features(&self) -> u32 {
        0
    }
    fn input(&self, packet: Input) -> bool {
        self.0.borrow_mut().push(packet);
        true
    }
    fn server(&self, _: u8) -> bool {
        false
    }
    fn text(&self, _: String) -> bool {
        false
    }
}
fn controls(ui: &Ui) -> Result<()> {
    let host = Endpoint::direct("test.invalid".parse()?).connect(Fixture)?;
    let mut settings = Settings::default();
    settings.display_rotation = 90;
    settings.global.show_performance_tab = true;
    settings.stream.keyboard_type = 0;
    settings.stream.keyboard_locale = 0;
    let mut menu = StreamMenu::new(&settings, &settings.stream, &host);
    menu.set_initial_rotation(crate::media::rotation(settings.display_rotation));
    let mut hud = crate::dashboard::Dashboard::new(settings.global.debug_stats_corner);
    let events = RefCell::new(Devices::default());
    let pads = Pads::new(SdlPads {
        window: &ui.window,
        events: &events,
    });
    let mut input = PlayingInput::new(pads, &settings, &settings.stream);
    let packets = Packets::default();
    let size = ui.window.size()?;
    let source = Size::new(64, 48);
    ui.window.fixture_unplug()?;
    #[cfg(any(windows, target_os = "linux"))]
    ui.window.wait_input(Duration::from_millis(8)); // Peeking must preserve all three events.
    let mut resets = 0;
    for _ in 0..64 {
        if matches!(ui.window.poll(), Some(Event::InputReset)) {
            resets += 1;
        }
        if resets == 3 {
            break;
        }
    }
    if resets != 3 {
        return Err("SDL hotplug notifications were lost".into());
    }
    let mut tick = |menu: &mut StreamMenu<Fixture>, now: u64| -> Result<()> {
        let capture = input.sample(now);
        if menu.frame(&mut input, capture, &packets, now, source, size) != Outcome::Continue {
            return Err("Unexpected menu exit".into());
        }
        if input.transform.rotation != Rotation::Deg90 {
            return Err("Saved rotation was not restored".into());
        }
        Ok(())
    };
    let press = |code| Event::Key {
        code,
        down: true,
        mods: 0,
        repeat: false,
    };
    tick(&mut menu, 0)?;
    events.borrow_mut().apply(press(4), size, false);
    tick(&mut menu, 10)?;
    menu.open();
    events.borrow_mut().reset(true);
    tick(&mut menu, 20)?;
    if !hud.refresh(ui, &mut menu, false, false)? {
        return Err("Missing Quick Actions".into());
    }
    let mut pixels = [0; 8];
    ui.window.draw(
        source,
        ScaleMode::Fill,
        Default::default(),
        Some(&mut pixels),
    )?;
    if pixels[0] < 200 || pixels[1] > 40 {
        return Err("Overlay obscured video".into());
    }
    let mut now = 30;
    let mut tap = |menu: &mut StreamMenu<Fixture>, code| -> Result<()> {
        events.borrow_mut().apply(press(code), size, false);
        tick(menu, now)?;
        tick(menu, now + 10)?;
        now += 20;
        Ok(())
    };
    for _ in 0..3 {
        tap(&mut menu, 21)?;
    }
    let panel = menu.page().ok_or("Missing performance panel")?;
    hud.renderer.observe(0, &Default::default());
    if !hud.refresh(ui, &mut menu, false, false)? || panel.title != "Performance" {
        return Err("Performance overlay did not open".into());
    }
    ui.window.draw(
        source,
        ScaleMode::Fill,
        Default::default(),
        Some(&mut pixels),
    )?;
    if pixels[0] >= 180 {
        return Err("Performance graph absent over video".into());
    }
    for _ in 0..3 {
        tap(&mut menu, 15)?;
    }
    if !hud.refresh(ui, &mut menu, false, false)? {
        return Err("Performance overlay did not clear".into());
    }
    // Find the row by name, since the order of Quick Actions changes.
    let page = menu.page().ok_or("Missing Quick Actions")?;
    let row = page
        .rows
        .iter()
        .position(|r| r.label == "Show keyboard")
        .ok_or("Missing keyboard action")?;
    for _ in page.selected..row {
        tap(&mut menu, 81)?;
    }
    tap(&mut menu, 40)?;
    let mode = artemis_display::Mode::Handheld;
    let grid = menu.keyboard_frame(mode).ok_or("Missing keyboard grid")?;
    if !grid.rgba().as_chunks::<4>().0.iter().any(|p| p[3] != 0) {
        return Err("Empty keyboard grid".into());
    }
    ui.window.overlay(Some(grid))?;
    tap(&mut menu, 46)?;
    if menu.keyboard_frame(mode).is_some()
        || menu.page().is_none_or(|p| p.title != "Keyboard language")
    {
        return Err("Keyboard language panel unavailable".into());
    }
    ui.overlay(menu.page().as_ref(), &mut hud.renderer)?;
    tap(&mut menu, 41)?;
    if menu.keyboard_frame(mode).is_none() {
        return Err("Keyboard grid did not return".into());
    }
    // The first key must remain down across samples, including a tick without an event.
    let [x, y, _, _] = artemis_overlay::keyboard::Grid::new(0, 0).rows[0][0].rect;
    let contact = |down| Event::Finger(12, down, (x + 12) as f32 / 1280., (y + 12) as f32 / 720.);
    let key_states = || {
        packets
            .0
            .borrow()
            .iter()
            .filter_map(|p| match p {
                Input::Key {
                    code: 0x51,
                    pressed,
                    ..
                } => Some(*pressed),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    events.borrow_mut().apply(contact(true), size, false);
    tick(&mut menu, now)?;
    tick(&mut menu, now + 10)?;
    if key_states() != [true] {
        return Err("Keyboard hold failed".into());
    }
    events.borrow_mut().apply(contact(false), size, false);
    tick(&mut menu, now + 20)?;
    if key_states() != [true, false] {
        return Err("Keyboard release failed".into());
    }
    events.borrow_mut().apply(press(41), size, false);
    tick(&mut menu, now + 30)?;
    if menu.visible() {
        return Err("Overlay failed to dismiss".into());
    }
    hud.invalidate();
    hud.refresh(ui, &mut menu, false, false)?;
    ui.window.draw(
        source,
        ScaleMode::Fill,
        Default::default(),
        Some(&mut pixels),
    )?;
    if pixels[0] < 200 || pixels[1] > 40 || pixels[4] < 200 {
        return Err("Dismissed panel did not restore the retained frame".into());
    }
    if ![true, false].into_iter().all(|state| {
        packets
            .0
            .borrow()
            .iter()
            .any(|p| matches!(p,Input::Key{code:65,pressed,..} if *pressed==state))
    }) {
        return Err("Overlay did not release physical keys".into());
    }
    // Lose the peripheral before any physical key-up. The release must
    // still reach the host, and a reattached keyboard must work immediately.
    events.borrow_mut().reset(false);
    tick(&mut menu, now + 40)?;
    events.borrow_mut().apply(press(5), size, false);
    tick(&mut menu, now + 50)?;
    events.borrow_mut().apply(Event::InputReset, size, false);
    menu.suspend_input(&mut input);
    if !input.pause(|p| packets.input(p)) {
        return Err("Peripheral removal did not release input".into());
    }
    for down in [true, false] {
        events.borrow_mut().apply(
            Event::Key {
                code: 5,
                down,
                repeat: false,
                mods: 0,
            },
            size,
            false,
        );
        let time = now + if down { 60 } else { 70 };
        let capture = input.sample(time);
        menu.frame(&mut input, capture, &packets, time, source, size);
    }
    let held: Vec<_> = packets
        .0
        .borrow()
        .iter()
        .filter_map(|p| match p {
            Input::Key {
                code: 66, pressed, ..
            } => Some(*pressed),
            _ => None,
        })
        .collect();
    if held != [true, false, true, false] {
        return Err(format!("Incorrect key edges after hotplug {held:?}").into());
    }
    input.disconnect(|p| packets.input(p));
    menu.shutdown(|| {})?;
    Ok(())
}

/// Matched local replay for the old SDL loop and the interactive loop.
/// Includes real software HEVC decoding. No GPU, network or scanout.
#[cfg(feature = "interactive")]
pub fn replay() -> Result<()> {
    use artemis_playback::{
        channel,
        telemetry::{Pacing, PassTimes},
        Player,
    };
    use std::thread;
    // Match the native window lifetime and timer policy without touching a host.
    let _window = Window::open(true)?;

    const FRAME: &[u8] = include_bytes!("../../decoder/tests/data/red.hevc");
    for interactive in [false, true, true, false] {
        let (tx, rx) = channel(4).ok_or("Invalid replay queue")?;
        let options = Options {
            threads: 1,
            low_delay: true,
            ..Default::default()
        };
        let mut player = if interactive {
            Player::interactive(rx, options)?
        } else {
            Player::new(rx, options)
        };
        player.set_pacing(Pacing::LowLatency, 60);
        if !tx.configure(HEVC_MAIN10, 64, 48, 60) {
            return Err("Replay requires HEVC Main10".into());
        }
        tx.begin();
        let epoch = Instant::now();
        let producer = thread::spawn(move || {
            for i in 0..240 {
                // Repeating 0..3 ms arrival jitter. The same access unit is independently decodable.
                let target = Duration::from_micros(i * 16667 + (i * 877) % 3001);
                thread::sleep(target.saturating_sub(epoch.elapsed()));
                if !tx.enqueue(i as i32 + 1, true, i * 16667, std::iter::once(FRAME)) {
                    return Err("Replay queue overflow");
                }
            }
            Ok(())
        });
        let mut waits = Vec::new();
        let mut total = Vec::new();
        let mut gaps = Vec::new();
        let mut last = Instant::now();
        while epoch.elapsed() < Duration::from_millis(4150) {
            gaps.push(last.elapsed().as_micros());
            last = Instant::now();
            if let Some(frame) = player
                .pump_prepared(|_| true)
                .map_err(|_| "Replay decode failed")?
            {
                let timing = frame.decoded.timing;
                waits.push((frame.selected - timing.decode_done).as_micros());
                total.push((frame.selected - timing.network_complete).as_micros());
                player.presented(frame, false, PassTimes::default(), None);
            } else {
                player.wait_for_video(Duration::from_millis(2));
            }
        }
        producer.join().map_err(|_| "Replay producer failed")??;
        if waits.is_empty() {
            return Err("Replay did not produce a frame".into());
        }
        waits.sort_unstable();
        total.sort_unstable();
        gaps.sort_unstable();
        println!(
            "owner_interval_us p95={} max={}",
            gaps[gaps.len() * 95 / 100],
            gaps.last().unwrap()
        );
        let n = waits.len();
        println!("interactive={interactive} selected={n}/240 decode_to_selection_us p50={} p95={} arrival_to_selection_us p50={} p95={}",
            waits[n/2], waits[n*95/100], total[n/2], total[n*95/100]);
    }
    Ok(())
}
