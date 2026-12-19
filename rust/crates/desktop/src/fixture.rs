//! A real codec-to-SDL smoke test. Never open the user's library or a host.
use crate::{settings, ui::Ui, Console, Library, Result, Window};
use artemis_audio::stream::{AudioStatus, StreamAudio};
use artemis_playback::{Options, Player};
use artemis_stream::{AudioRenderer, OpusConfig, HEVC_MAIN10, STEREO};
use artemis_video::presentation::ScaleMode;
use std::{
    env, fs,
    thread::sleep,
    time::{Duration, Instant},
};

pub fn run() -> Result<()> {
    let ui = Ui::new(Window::open(true)?);
    let home = env::temp_dir().join(format!("artemis-desktop-test-{}", std::process::id()));
    fs::create_dir(&home)?;
    let menus = (|| -> Result<()> {
        let mut console = Console::new(Library::open(&home)?);
        let hosts = console.page();
        if !hosts.tabs.iter().any(|t| t == "Saved hosts") {
            return Err("Host menu unavailable".into());
        }
        ui.draw(&hosts)?;
        let prefs = settings(console.library_mut())?.display();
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
    audio(&ui.window)?;
    drop(ui);
    if !Window::closed() {
        return Err("SDL subsystem still initialized".into());
    }
    println!("Passed host and settings menus, HEVC playback, letterboxing, Opus, packet loss and SDL shutdown.");
    Ok(())
}

fn video(window: &Window) -> Result<()> {
    let data = include_bytes!("../../decoder/tests/data/red.hevc");
    let (renderer, receiver) = artemis_playback::channel(2).ok_or("Fixture queue failed")?;
    if !renderer.configure(HEVC_MAIN10, 64, 48, 60) {
        return Err("HEVC configuration failed".into());
    }
    renderer.begin();
    if !renderer.enqueue(1, true, 0, std::iter::once(data.as_slice())) {
        return Err("Fixture rejected".into());
    }
    let mut player = Player::new(
        receiver,
        Options {
            threads: 1,
            ..Default::default()
        },
    );
    let mut pictures = player
        .pump()
        .map_err(|_| "Fixture decode failed")?
        .ok_or("Missing fixture")?;
    pictures.extend(player.finish().map_err(|_| "Decoder flush failed")?);
    if pictures.len() != 1 {
        return Err("Expected one decoded frame".into());
    }
    let mut pixels = [0u8; 8];
    window.video(
        &pictures[0].image,
        ScaleMode::Fit,
        &mut vec![],
        Some(&mut pixels),
    )?;
    if pixels[0] < 200 || pixels[1] > 40 || pixels[2] > 40 || pixels[4..7] != [0; 3] {
        return Err(format!("Expected red center and black side bar, got {pixels:?}").into());
    }
    for mode in [ScaleMode::Fill, ScaleMode::Stretch] {
        window.video(&pictures[0].image, mode, &mut vec![], Some(&mut pixels))?;
        if pixels[4] < 200 || pixels[5] > 40 || pixels[6] > 40 {
            return Err(format!("Unexpected side bar in {mode:?} mode {pixels:?}").into());
        }
    }
    renderer.halt();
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
