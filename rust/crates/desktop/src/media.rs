use crate::{
    dashboard::Dashboard,
    devices::{Devices, SdlPads},
    sdl::{Event, Window},
    ui::Ui,
};
use artemis_audio::stream::StreamAudio;
use artemis_client::{
    connection::{Connection, Discard, Request},
    console::Console,
    control::{Connected, Result},
    controls::{Outcome, Queue, StreamMenu},
    desktop::Desktop,
    live_settings::LiveSettings,
    playing_input::PlayingInput,
};
use artemis_display::{Layout, Mode, Page};
use artemis_host::App;
use artemis_overlay::{Action, Live};
use artemis_pad::Pads;
use artemis_playback::{telemetry::Pacing, Options, Player};
use artemis_settings::{Profile, ZoomPan};
use artemis_video::presentation::{Rotation, ScaleMode, Size};
use std::{
    cell::RefCell,
    thread::sleep,
    time::{Duration, Instant},
};

pub enum End {
    Exit,
    Quit,
    Refresh,
}

struct Video {
    player: Player,
    source: Size,
    scratch: Vec<u8>,
    pacing: Option<(bool, u32)>,
    retries: u8,
    last_frame: Instant,
}
impl Video {
    fn pump(
        &mut self,
        window: &Window,
        input: &PlayingInput<SdlPads<'_>>,
        menu: &mut StreamMenu,
        now: u64,
        hud: &mut Dashboard,
        status: i32,
    ) -> Result<bool> {
        let live = menu.live();
        let pacing = (live.profile.low_latency_pacing, window.refresh());
        if self.pacing != Some(pacing) {
            self.player.set_pacing(
                if pacing.0 {
                    Pacing::LowLatency
                } else {
                    Pacing::Adaptive
                },
                pacing.1,
            );
            self.pacing = Some(pacing);
        }
        if !window.size()?.valid() {
            // A minimized window cannot produce a draw for the watchdog.
            self.last_frame = Instant::now();
        } else if self.last_frame.elapsed() > Duration::from_secs(15) {
            return Err("Video stopped arriving".into());
        }
        let full = live.profile.force_full_range_video;
        let scheduled = self.player.pump_scheduled();
        if self.player.is_live() {
            let mut metrics = self.player.metrics();
            metrics.connection_poor = (status >= 0).then_some(status != 0);
            menu.observe(now, &metrics.snapshot, &Default::default());
            hud.observe(now, &metrics);
        }
        let next = match scheduled {
            Ok(Some(next)) if self.player.is_live() => next,
            Ok(_) => return Ok(false),
            Err(_) => return self.retry(),
        };
        let Ok(image) = next.frame.to_nv12(full) else {
            self.player.recover();
            return self.retry();
        };
        let layout = image.layout();
        let size = Size::new(layout.width.try_into()?, layout.height.try_into()?);
        if !self.player.is_live() || !window.size()?.valid() {
            return Ok(false);
        }
        window.video(&image, input.mode, input.transform, &mut self.scratch, None)?;
        self.player.presented(next, false, Default::default(), None);
        self.source = size;
        self.last_frame = Instant::now();
        self.retries = 0;
        Ok(true)
    }
    fn retry(&mut self) -> Result<bool> {
        self.retries += 1;
        if self.retries > 2 {
            return Err("Video decoder could not recover".into());
        }
        Ok(false)
    }
}

fn input_callbacks(input_only: bool) -> Option<(Discard, Discard)> {
    input_only.then_some((Discard, Discard))
}

fn volume(p: &Profile, input_only: bool) -> u16 {
    if input_only {
        0
    } else {
        p.volume
            .clamp(0, if p.volume_amplification { 500 } else { 100 }) as u16
    }
}

pub fn rotation(degrees: u16) -> Rotation {
    match degrees {
        90 => Rotation::Deg90,
        180 => Rotation::Deg180,
        270 => Rotation::Deg270,
        _ => Rotation::Deg0,
    }
}

// Pinch gestures update PlayingInput directly, even with the menu closed.
// Keep the final transform together with the overlay's scoped edits.
fn record(
    pending: &mut LiveSettings,
    mut changes: Vec<Action>,
    l: &Live,
    transform: artemis_video::presentation::DisplayTransform,
    final_volume: Option<u16>,
) {
    let mut profile = l.profile.clone();
    if let Some(value) = final_volume {
        // Desktop volume shortcuts go directly to the audio control.
        if value != volume(&profile, false) {
            profile.volume = i32::from(value);
            changes.push(Action::Volume);
        }
    } else {
        // An input-only session has no display transform to remember.
        profile.remember_zoom_pan = false;
        changes.retain(|action| *action != Action::Remember);
    }
    let view = Live {
        profile,
        rotation: l.rotation,
        zoom: ZoomPan {
            zoom: transform.zoom,
            pan_x: transform.pan[0],
            pan_y: transform.pan[1],
        }
        .normalized(),
        guide_buttons: l.guide_buttons.clone(),
        mouse_buttons: l.mouse_buttons.clone(),
        guide_system: l.guide_system,
        mouse_hold: l.mouse_hold,
        logs: l.logs,
        debug: l.debug,
        hints: l.hints,
    };
    pending.record(changes.into_iter(), &view);
}

fn key_help() -> Page {
    let mut page = Page::rows(
        "Text input",
        [
            "Typing sends text directly to the host",
            "F9 or Esc    Finish typing",
        ],
    );
    page.layout = Layout::Overlay;
    page.footer = "F9  Done".into();
    page
}

pub fn play(
    ui: &mut Ui,
    console: &mut Console,
    host: Connected<Desktop>,
    app: App,
    profile: Profile,
    encrypted: bool,
    input_only: bool,
) -> Result<End> {
    let index = console.host_index();
    let library = console.library_mut();
    let mut pending = LiveSettings::new(library, index)?;
    let mut page = Page::rows(
        "Starting stream",
        [
            "F10    Quick Actions",
            "F9    Type text",
            "Ctrl + Alt + Shift + Q    Disconnect",
            "LB + RB + Back + Start    Disconnect",
        ],
    );
    page.footer = "Esc  Cancel".into();
    ui.draw(&page)?;
    let window = &ui.window;
    let devices = RefCell::new(Devices::default());
    let pads = Pads::new(SdlPads {
        window,
        events: &devices,
    });
    let mut input = PlayingInput::new(pads, &library.settings, &profile);
    let size = window.size()?;
    let screen = (size.width, size.height);
    let mut menu = StreamMenu::new(&library.settings, &profile, &host);
    menu.set_initial_rotation(rotation(library.settings.display_rotation));
    let mut hud = Dashboard::new(&library.settings, &profile, host.info());
    menu.configure(&app.name, library.home(), screen);
    menu.set_upscaling_supported(false);
    menu.set_quit_allowed(!input_only && host.info().paired);
    let request = Request {
        app,
        profile: profile.clone(),
        encrypted,
        screen,
        controllers: input.sample(0).controllers,
    };
    let (mut conn, control, mut video) = if let Some((video, audio)) = input_callbacks(input_only) {
        (Connection::start(host, request, video, audio)?, None, None)
    } else {
        let (renderer, receiver) =
            artemis_playback::channel(profile.frames_queue_size.clamp(1, 16) as usize)
                .ok_or("Invalid video queue length")?;
        let video = Video {
            player: Player::new(
                receiver,
                Options {
                    hardware: profile.use_hw_decoding,
                    threads: profile.decoder_threads,
                    low_delay: true,
                    force_full: profile.force_full_range_video,
                },
            ),
            source: Size::default(),
            scratch: vec![],
            pacing: None,
            retries: 0,
            last_frame: Instant::now(),
        };
        let (audio, control) = StreamAudio::sdl(volume(&profile, false));
        (
            Connection::start(host, request, renderer, audio)?,
            Some(control),
            Some(video),
        )
    };
    let epoch = Instant::now();
    let mut connected = false;
    let mut focused = window.focused();
    let mut releasing = false;
    let mut typing = false;
    let mut visible = false;
    let mut updated = Instant::now();
    let mut overlay_dirty = true;
    let mut extra_volume = 0;
    let mut profile_volume = volume(&profile, input_only);
    let send = |packet| conn.input(packet);
    let outcome: Result<End> = (|| 'stream: loop {
        if let Some(code) = conn.terminated() {
            if code == 0 {
                break Ok(End::Refresh);
            }
            break Err(format!("Host ended the stream ({code})").into());
        }
        if conn.finished() {
            break Err("Stream stopped".into());
        }
        if control.as_ref().is_some_and(|c| c.shutdown_requested()) {
            break Err("Audio device failed".into());
        }
        let now = epoch.elapsed().as_millis() as u64;
        let screen = window.size()?;
        for _ in 0..64 {
            let Some(e) = window.poll() else { break };
            match e {
                Event::Quit => break 'stream Ok(End::Exit),
                Event::Redraw => {
                    hud.renderer.reset();
                    overlay_dirty = true;
                }
                Event::Focus(focus) => {
                    focused = focus;
                    if !focus {
                        if typing {
                            window.text(false)?;
                            typing = false;
                            overlay_dirty = true;
                        }
                        devices.borrow_mut().reset(visible);
                        releasing = connected;
                    }
                    window.mouse(focus && connected && !visible)?;
                }
                Event::Key {
                    code: 41,
                    down: true,
                    ..
                }
                | Event::Gamepad(1)
                    if !connected =>
                {
                    break 'stream Ok(End::Refresh)
                }
                Event::Key {
                    code: 20,
                    down: true,
                    mods,
                    ..
                } if mods & 7 == 7 => {
                    break 'stream Ok(
                        if connected
                            && !input_only
                            && menu.live().profile.terminate_app_on_disconnect
                        {
                            End::Quit
                        } else {
                            End::Refresh
                        },
                    )
                }
                _ if !connected || !focused || releasing => {}
                Event::Key {
                    code: 66,
                    down: true,
                    repeat: false,
                    ..
                } => {
                    typing = !typing;
                    window.text(typing)?;
                    devices.borrow_mut().reset(visible);
                    releasing = true;
                    overlay_dirty = true;
                    break;
                }
                Event::Key {
                    code: 41,
                    down: true,
                    ..
                } if typing => {
                    window.text(false)?;
                    typing = false;
                    overlay_dirty = true;
                    break;
                }
                Event::Text(text) if typing => {
                    if !text.is_empty() && !conn.text(text.to_string()) {
                        return Err("Host text queue unavailable".into());
                    }
                }
                _ if typing => {}
                Event::Key {
                    code: 67,
                    down: true,
                    repeat: false,
                    ..
                } if !visible => {
                    menu.open();
                    devices.borrow_mut().reset(true);
                    break;
                }
                Event::Key {
                    code: code @ (45 | 46 | 19),
                    down: true,
                    mods,
                    repeat: false,
                } if mods & 7 == 7 => {
                    if code == 19 {
                        input.pinch = !input.pinch;
                    } else {
                        extra_volume = if code == 45 { -5 } else { 5 };
                    }
                }
                _ => {
                    if devices
                        .borrow_mut()
                        .apply(e, screen, menu.live().profile.swap_ui_ab)
                    {
                        break;
                    }
                }
            }
        }
        if !connected {
            if conn.features().is_none() {
                sleep(Duration::from_millis(5));
                continue;
            }
            connected = true;
            if let Some(v) = &mut video {
                v.last_frame = Instant::now();
            }
            if focused {
                window.mouse(true)?;
            }
            if input_only {
                ui.status("Remote input connected")?;
            }
        }
        if releasing {
            releasing = !input.pause(send);
        }
        let frame = video.as_ref().map(|v| v.source).unwrap_or_default();
        if focused && !typing && !releasing {
            let capture = input.sample(now);
            match menu.frame(&mut input, capture, &conn, now, frame, screen) {
                Outcome::Continue => {}
                Outcome::Disconnect { quit } => {
                    break Ok(if quit && !input_only {
                        End::Quit
                    } else {
                        End::Refresh
                    })
                }
                Outcome::Exit => break Ok(End::Exit),
            }
            if menu.visible() != visible {
                visible = menu.visible();
                window.mouse(!visible)?;
                devices.borrow_mut().reset(visible);
                overlay_dirty = true;
            }
            if menu.take_applet_returned() && menu.keyboard_frame(Mode::Handheld).is_some() {
                window.text(true)?;
                typing = true;
                devices.borrow_mut().reset(visible);
                releasing = true;
                overlay_dirty = true;
            }
            if let Some(control) = &control {
                let current = volume(&menu.live().profile, input_only);
                if current != profile_volume {
                    control.set_volume(current);
                    profile_volume = current;
                    overlay_dirty = true;
                }
                if extra_volume != 0 {
                    let maximum = if menu.live().profile.volume_amplification {
                        500
                    } else {
                        100
                    };
                    control.set_volume(
                        (i32::from(control.volume()) + extra_volume).clamp(0, maximum) as u16,
                    );
                    extra_volume = 0;
                }
            }
        } else {
            // Do not forward gameplay or start rumble while focus is elsewhere.
            for _ in conn.events() {}
        }
        let refresh =
            overlay_dirty || visible && !typing && updated.elapsed() >= Duration::from_millis(50);
        let panel = if refresh && visible && !typing {
            menu.page()
        } else {
            None
        };
        if refresh {
            hud.sync(panel.as_ref(), menu.live(), visible || typing || input_only);
        }
        let redraw = hud.update() || refresh;
        if redraw {
            if typing {
                ui.overlay(Some(&key_help()), &mut hud.renderer)?;
            } else if let Some(grid) = menu.keyboard_frame(Mode::Handheld) {
                window.overlay(Some(grid))?;
            } else {
                let page = if refresh { panel } else { menu.page() };
                ui.overlay(page.as_ref(), &mut hud.renderer)?;
            }
            updated = Instant::now();
            overlay_dirty = false;
        }
        let presented = if let Some(v) = &mut video {
            v.pump(window, &input, &mut menu, now, &mut hud, conn.status())?
        } else {
            false
        };
        if !presented {
            if redraw {
                if frame.valid() {
                    window.draw(frame, input.mode, input.transform, None)?;
                } else {
                    window.draw(
                        Size::new(1280, 720),
                        ScaleMode::Fit,
                        Default::default(),
                        None,
                    )?;
                }
            }
            sleep(Duration::from_millis(2));
        }
    })();
    if typing {
        let _ = window.text(false);
    }
    let restored = window.mouse(false);
    for _ in 0..8 {
        if !connected || input.disconnect(send) || conn.finished() {
            break;
        }
        sleep(Duration::from_millis(2));
    }
    let stopped = conn.stop();
    if connected {
        let changes = menu.changes().collect();
        record(
            &mut pending,
            changes,
            menu.live(),
            input.transform,
            control.as_ref().map(|c| c.volume()),
        );
    }
    let mut closing = false;
    let joined = menu.shutdown(|| {
        if matches!(window.poll(), Some(Event::Quit)) {
            closing = true;
        }
    });
    if connected {
        pending.save(library)?;
    }
    joined?;
    if closing || matches!(outcome, Ok(End::Exit)) {
        return Ok(End::Exit);
    }
    if connected || outcome.is_err() {
        stopped?;
    }
    restored?;
    outcome
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn input_only_acknowledges_media_without_sdl_or_decoding() {
        use artemis_stream::{
            AudioRenderer, DecodeResult, DecodeUnit, OpusConfig, VideoFormat, VideoRenderer,
            HEVC_MAIN10, STEREO,
        };
        assert!(input_callbacks(false).is_none());
        let (video, audio) = input_callbacks(true).unwrap();
        assert!(Window::closed());
        assert_eq!(
            video.setup(VideoFormat {
                format: HEVC_MAIN10,
                width: 1280,
                height: 720,
                fps: 60
            }),
            0
        );
        assert_eq!(
            audio.init(
                STEREO,
                OpusConfig {
                    sample_rate: 48000,
                    channel_count: 2,
                    streams: 1,
                    coupled_streams: 1,
                    samples_per_frame: 240,
                    mapping: [0, 1, 0, 0, 0, 0, 0, 0]
                }
            ),
            0
        );
        VideoRenderer::start(&video);
        AudioRenderer::start(&audio);
        audio.play(Some(&[0]));
        audio.play(None);
        assert!(matches!(
            video.submit(DecodeUnit {
                number: 1,
                idr: true,
                host_latency_tenths_ms: 0,
                receive_us: 0,
                enqueue_us: 0,
                presentation_us: 0,
                rtp_timestamp: 0,
                hdr: false,
                color_space: 0,
                fragments: &[]
            }),
            DecodeResult::Ok
        ));
        VideoRenderer::stop(&video);
        VideoRenderer::cleanup(&video);
        AudioRenderer::stop(&audio);
        AudioRenderer::cleanup(&audio);
        assert!(Window::closed());
    }

    #[test]
    fn profile_zoom_stays_private_but_rotation_and_keyboard_survive_reload() {
        use artemis_client::hosts::Library;
        use artemis_settings::Settings;
        use artemis_video::presentation::DisplayTransform;
        use std::fs;
        let home =
            std::env::temp_dir().join(format!("artemis-desktop-settings-{}", std::process::id()));
        fs::create_dir(&home).unwrap();
        let mut settings = Settings::default();
        settings
            .hosts
            .push(r#"{"address":"test.invalid"}"#.parse().unwrap());
        settings.stream.volume = 55;
        settings.stream.remember_zoom_pan = true;
        settings.zoom_pan = ZoomPan {
            zoom: 1.5,
            pan_x: 0.1,
            pan_y: 0.2,
        };
        settings.save(&home).unwrap();
        let mut library = Library::open(&home).unwrap();
        let original = library.settings.zoom_pan;
        let profile = Profile {
            remember_zoom_pan: true,
            keyboard_type_override: true,
            keyboard_type: 1,
            volume: 30,
            ..Default::default()
        };
        let id = library.profiles.create("Named", Some(&profile));
        library.select_profile(0, Some(&id)).unwrap();
        let mut live = Live {
            profile,
            rotation: Rotation::Deg270,
            zoom: Default::default(),
            guide_buttons: vec![],
            mouse_buttons: vec![],
            guide_system: 0,
            mouse_hold: 0,
            logs: false,
            debug: false,
            hints: false,
        };
        live.profile.keyboard_type = 2;
        let transform = DisplayTransform {
            rotation: live.rotation,
            zoom: 2.,
            pan: [0.25, -0.25],
        };
        let mut pending = LiveSettings::new(&library, 0).unwrap();
        record(
            &mut pending,
            vec![Action::KeyboardType, Action::Rotate],
            &live,
            transform,
            Some(65),
        );
        pending.save(&mut library).unwrap();
        let mut reloaded = Library::open(&home).unwrap();
        assert_eq!(reloaded.settings.zoom_pan, original);
        assert_eq!(reloaded.settings.stream.volume, 55);
        assert_eq!(
            rotation(reloaded.settings.display_rotation),
            Rotation::Deg270
        );
        assert_eq!(reloaded.profiles.get(&id).unwrap().keyboard_type, 2);

        reloaded.select_profile(0, None).unwrap();
        let mut pending = LiveSettings::new(&reloaded, 0).unwrap();
        record(&mut pending, vec![Action::Remember], &live, transform, None);
        pending.save(&mut reloaded).unwrap();
        let unchanged = Library::open(&home).unwrap();
        assert_eq!(unchanged.settings.zoom_pan, original);
        assert!(unchanged.settings.stream.remember_zoom_pan);
        let mut pending = LiveSettings::new(&reloaded, 0).unwrap();
        record(&mut pending, vec![], &live, transform, Some(65));
        pending.save(&mut reloaded).unwrap();
        let result = Library::open(&home).unwrap();
        assert_eq!(
            result.settings.zoom_pan,
            ZoomPan {
                zoom: 2.,
                pan_x: 0.25,
                pan_y: -0.25
            }
        );
        assert_eq!(result.settings.stream.volume, 65);
        fs::remove_dir_all(home).unwrap();
    }
    #[test]
    fn input_only_always_muted_and_boost_is_opt_in() {
        let mut p = Profile {
            volume: 420,
            volume_amplification: false,
            ..Default::default()
        };
        assert_eq!(volume(&p, false), 100);
        p.volume_amplification = true;
        assert_eq!(volume(&p, false), 420);
        assert_eq!(volume(&p, true), 0);
    }
}
