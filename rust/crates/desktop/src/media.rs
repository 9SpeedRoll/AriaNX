use crate::{
    dashboard::Dashboard,
    devices::{Devices, InputBurst, SdlPads},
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
use artemis_display::{Mode, Page};
use artemis_host::App;
use artemis_overlay::{Action, Live};
use artemis_pad::Pads;
use artemis_playback::{
    telemetry::{Pacing, ScheduledFrame},
    Options, Player,
};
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

#[derive(Debug, PartialEq, Eq)]
enum Shortcut {
    Disconnect,
    Typing,
    Open,
    Volume(i32),
    Pinch,
    Guide,
    Ignore,
}

// Esc and B may cancel startup. A transient decoder reset must never make a
// gameplay button disconnect an already established session.
fn can_cancel_startup(connected: bool, input_only: bool, presented: bool, menu: bool) -> bool {
    !menu && (!connected || (!input_only && !presented))
}

// SDL scancodes are physical, including on non-US layouts. Never let
// autorepeat toggle a local action, open a second menu or quit the host.
fn shortcut(event: &Event, typing: bool, visible: bool) -> Option<Shortcut> {
    use Shortcut::*;
    let Event::Key {
        code,
        down,
        repeat,
        mods,
    } = *event
    else {
        return None;
    };
    let chord = mods & 7 == 7;
    let action = match code {
        20 if chord => Disconnect,
        66 => Typing,
        41 if typing => Typing,
        _ if typing => return None,
        67 if !visible => Open,
        67 if repeat => Ignore,
        45 | 86 if chord => Volume(-5),
        46 | 87 if chord => Volume(5),
        19 if chord => Pinch,
        10 if chord && !visible => Guide,
        _ => return None,
    };
    Some(if repeat || !down { Ignore } else { action })
}

struct Video {
    player: Player,
    source: Size,
    retained: Option<ScheduledFrame>,
    scratch: Vec<u8>,
    pacing: Option<(Pacing, u32)>,
    last_frame: Instant,
}
impl Video {
    fn valid(&self) -> bool {
        self.retained
            .as_ref()
            .is_some_and(|frame| self.player.can_redraw(frame))
    }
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
        let pacing = (
            artemis_overlay::frame_pacing(&live.profile),
            window.refresh(),
        );
        if self.pacing != Some(pacing) {
            self.player.set_pacing(pacing.0, pacing.1);
            self.pacing = Some(pacing);
        }
        // Query SDL after draining the decoder. On eligible streams the owner
        // can pick up a newer picture published during the output-size query.
        // A minimized window still consumes its normal slots, avoiding a spin.
        let mut output = None;
        let scheduled = self.player.pump_prepared(|_| {
            output = Some(window.size());
            true
        });
        let drawable = output.unwrap_or_else(|| window.size())?.valid();
        if !drawable {
            // A minimized window cannot produce a draw for the watchdog.
            self.last_frame = Instant::now();
        } else if self.last_frame.elapsed() > Duration::from_secs(15) {
            return Err("Video stopped arriving".into());
        }
        let full = live.profile.force_full_range_video;
        if self.player.is_live() {
            let mut metrics = self.player.metrics();
            metrics.connection_poor = (status >= 0).then_some(status != 0);
            menu.observe(now, &metrics.snapshot, &Default::default());
            hud.renderer.observe(now, &metrics);
        }
        let next = match scheduled {
            Ok(Some(next)) if self.player.is_live() => next,
            Ok(_) => return Ok(false),
            Err(_) => return Err("Video decoder failed. Start a new session.".into()),
        };
        if !drawable {
            return Ok(false);
        }
        let size = Size::new(
            next.frame.width().try_into()?,
            next.frame.height().try_into()?,
        );
        if !self.player.can_redraw(&next) {
            return Ok(false);
        }
        if !window.surface(&next.frame, full, input.mode, input.transform)? {
            let Ok(image) = next.frame.to_nv12(full) else {
                self.player.recover();
                return Err("Video decoder failed. Start a new session.".into());
            };
            if !self.player.can_redraw(&next) {
                return Ok(false);
            }
            window.video(&image, input.mode, input.transform, &mut self.scratch, None)?;
        }
        self.player
            .record_presentation(&next, false, Default::default(), None);
        self.retained = Some(next);
        self.source = size;
        self.last_frame = Instant::now();
        Ok(true)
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
    input_only: bool,
) {
    let mut profile = l.profile.clone();
    if input_only {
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
        fps_position: l.fps_position,
        show_fps: l.show_fps,
        logs: l.logs,
        debug: l.debug,
        hints: l.hints,
    };
    pending.record(changes.into_iter(), &view);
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
    let frontend = ui.platform.frontend();
    let mut published: Option<(bool, bool, bool)> = None;
    let mut next_panel = 0;
    let mut video_shown = frontend.is_none();
    if let Some(f) = frontend {
        f.publish(page, vec![], false);
    } else {
        ui.draw(&page)?;
    }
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
    let mut hud = Dashboard::new(library.settings.global.debug_stats_corner);
    menu.configure(&app.name, library.home(), screen);
    menu.set_upscaling_supported(false);
    if input_only {
        menu.set_input_only();
    } else {
        menu.set_quit_allowed(host.info().paired);
    }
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
            player: crate::player(
                window,
                receiver,
                Options {
                    hardware: profile.use_hw_decoding,
                    threads: profile.decoder_threads,
                    low_delay: true,
                    force_full: profile.force_full_range_video,
                    device: window.d3d11(),
                },
            )?,
            source: Size::default(),
            retained: None,
            scratch: vec![],
            pacing: None,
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
    let send = |packet| conn.input(packet);
    let outcome: Result<End> = (|| 'stream: loop {
        if ui.platform.interrupted() {
            break Ok(End::Refresh);
        }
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
        if let Some(gesture) = frontend.and_then(|f| f.command()) {
            use artemis_display::Action as G;
            use artemis_host_ui::keys::{A, B};
            match gesture {
                G::Buttons(u64::MAX) => break Ok(End::Exit),
                G::Buttons(crate::DISCONNECT) => {
                    break Ok(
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
                _ if !connected => break Ok(End::Refresh),
                _ if menu.visible() => {
                    menu.frontend_action(gesture);
                    next_panel = 0;
                }
                G::Activate(0) | G::Buttons(A) => {
                    menu.open();
                    devices.borrow_mut().reset(true);
                }
                G::Back | G::Buttons(B) | G::Activate(1) if !video_shown && !input_only => {
                    break Ok(End::Refresh)
                }
                G::Back | G::Buttons(B) | G::Activate(1) => window.raise(),
                _ => {}
            }
        }
        let screen = window.size()?;
        let ready = input_only || video.as_ref().is_some_and(Video::valid);
        if !ready && video.as_mut().is_some_and(|v| v.retained.take().is_some()) {
            menu.suspend_input(&mut input);
            devices.borrow_mut().reset(visible);
            releasing = true;
            if typing {
                window.text(false)?;
                typing = false;
            }
            if frontend.is_none() {
                ui.status("Waiting for video")?;
            }
            hud.invalidate();
        }
        let frame = video
            .as_ref()
            .filter(|v| v.valid())
            .map(|v| v.source)
            .unwrap_or_default();
        let mut burst = InputBurst::new(std::iter::from_fn(|| window.poll()));
        loop {
            let mut edge = false;
            for e in burst.events.by_ref() {
                if focused {
                    if let Some(action) = shortcut(&e, typing, visible) {
                        match action {
                            Shortcut::Disconnect => {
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
                            _ if !connected || releasing => continue,
                            Shortcut::Typing if ready => {
                                typing = !typing;
                                window.text(typing)?;
                                devices.borrow_mut().reset(visible);
                                releasing = true;
                                hud.invalidate();
                                break;
                            }
                            Shortcut::Open => {
                                menu.open();
                                devices.borrow_mut().reset(true);
                                break;
                            }
                            Shortcut::Volume(delta) if !input_only => menu.adjust_volume(delta),
                            Shortcut::Pinch if !input_only => input.pinch = !input.pinch,
                            Shortcut::Guide if ready => input.pulse_guide(now),
                            _ => {}
                        }
                        continue;
                    }
                }
                match e {
                    Event::Quit => {
                        break 'stream Ok(if frontend.is_some() {
                            End::Refresh
                        } else {
                            End::Exit
                        })
                    }
                    Event::Redraw => {
                        hud.invalidate();
                    }
                    Event::InputReset => {
                        devices.borrow_mut().apply(e, screen, false);
                        menu.suspend_input(&mut input);
                        releasing = connected;
                        hud.invalidate();
                        break;
                    }
                    Event::Focus(focus) => {
                        focused = focus;
                        if !focus {
                            menu.suspend_input(&mut input);
                            if typing {
                                window.text(false)?;
                                typing = false;
                                hud.invalidate();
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
                        if focused
                            && can_cancel_startup(
                                connected,
                                input_only,
                                video.as_ref().is_some_and(|v| v.source.valid()),
                                visible,
                            ) =>
                    {
                        break 'stream Ok(End::Refresh)
                    }
                    _ if !connected || !focused || releasing || (!ready && !visible) => {}
                    Event::Text(text) if typing => {
                        if !text.is_empty() && !conn.text(text.to_string()) {
                            return Err("Host text queue unavailable".into());
                        }
                    }
                    _ if typing => {}
                    Event::Finger(..) | Event::Drag(..) if visible && frontend.is_some() => {}
                    _ => {
                        if devices
                            .borrow_mut()
                            .apply(e, screen, menu.live().profile.swap_ui_ab)
                        {
                            edge = !visible;
                            break;
                        }
                    }
                }
            }
            if !connected {
                if conn.features().is_none() {
                    sleep(Duration::from_millis(5));
                    continue 'stream;
                }
                connected = true;
                if let Some(v) = &mut video {
                    v.last_frame = Instant::now();
                }
                if focused {
                    window.mouse(true)?;
                }
                if input_only && frontend.is_none() {
                    ui.status("Remote input connected")?;
                }
            }
            if releasing {
                releasing = !input.pause(send);
            }
            if (focused || (frontend.is_some() && menu.visible()))
                && !typing
                && !releasing
                && (ready || menu.visible())
            {
                let capture = input.sample(now);
                match menu.frame(&mut input, capture, &conn, now, frame, screen) {
                    Outcome::Continue => {}
                    Outcome::Disconnect { quit } => {
                        break 'stream Ok(if quit && !input_only {
                            End::Quit
                        } else {
                            End::Refresh
                        })
                    }
                    Outcome::Exit => break 'stream Ok(End::Exit),
                }
                if menu.visible() != visible {
                    visible = menu.visible();
                    window.mouse(focused && !visible)?;
                    devices.borrow_mut().reset(visible);
                    hud.invalidate();
                }
                if menu.take_applet_returned()
                    && (if frontend.is_some() {
                        !menu.frontend_keys().is_empty()
                    } else {
                        menu.keyboard_frame(Mode::Handheld).is_some()
                    })
                {
                    if frontend.is_some() {
                        window.raise();
                    }
                    window.text(true)?;
                    typing = true;
                    devices.borrow_mut().reset(visible);
                    releasing = true;
                    hud.invalidate();
                }
                if let Some(control) = &control {
                    let current = volume(&menu.live().profile, input_only);
                    if current != control.volume() {
                        control.set_volume(current);
                        hud.invalidate();
                    }
                }
            } else {
                // Do not forward gameplay or start rumble while focus is elsewhere.
                for _ in conn.events() {}
            }
            // Submit queued key, mouse and contact edges before a potentially
            // blocking present. Keep UI focus changes and releases as barriers.
            if !cfg!(any(windows, target_os = "linux"))
                || !edge
                || visible
                || typing
                || releasing
                || !focused
                || !burst.more()
            {
                break;
            }
        }
        // The video owner never waits on the frontend. Republish after a
        // dropped update and limit menu sampling independently of video FPS.
        let redraw = if let Some(frontend) = frontend {
            let showing = menu.visible();
            let diagnostics = menu.live().debug || menu.live().logs;
            let changed = published != Some((showing, typing, ready));
            if changed || now >= next_panel && (showing || diagnostics) {
                let mut page = menu.page().unwrap_or_else(|| {
                    let title = if typing {
                        "Typing to host · F9 to finish"
                    } else if input_only {
                        "Remote input connected"
                    } else if ready {
                        "Streaming"
                    } else {
                        "Waiting for video"
                    };
                    if showing {
                        Page::rows("Mouse controls", ["Keyboard"])
                    } else {
                        Page::rows(
                            title,
                            [
                                "Quick Actions",
                                if input_only {
                                    "Capture keyboard and mouse"
                                } else if !ready {
                                    "Cancel connection"
                                } else {
                                    "Return to video"
                                },
                            ],
                        )
                    }
                });
                if let Some(v) = &video {
                    if diagnostics || menu.overlay().page() == artemis_overlay::Page::Performance {
                        let m = v.player.metrics();
                        let d = &m.snapshot.decode;
                        page.footer_status = true;
                        page.footer=format!("Received {:.1} fps    ·    Decoded {:.1} fps    ·    {:.1} Mbps    ·    {} presented    ·    {} skipped",d.received_fps,d.decoded_fps,d.video_mbps,m.presented,m.snapshot.queue.skipped);
                    }
                }
                let activate = showing && !published.is_some_and(|(prev, _, _)| prev);
                if frontend.publish(page, menu.frontend_keys(), activate) {
                    if video_shown && !showing && published.is_some_and(|(prev, _, _)| prev) {
                        window.raise();
                    }
                    published = Some((showing, typing, ready));
                }
                next_panel = now + if showing { 80 } else { 500 };
            }
            false
        } else {
            hud.refresh(ui, &mut menu, typing, input_only)?
        };
        let presented = if let Some(v) = &mut video {
            v.pump(window, &input, &mut menu, now, &mut hud, conn.status())?
        } else {
            false
        };
        if presented && !video_shown && !menu.visible() {
            window.raise();
            video_shown = true;
        }
        if !presented {
            if redraw {
                if frame.valid() && video.as_ref().is_some_and(Video::valid) {
                    window.draw(frame, input.mode, input.transform, None)?;
                } else if !frame.valid() {
                    window.draw(
                        Size::new(1280, 720),
                        ScaleMode::Fit,
                        Default::default(),
                        None,
                    )?;
                }
            }
            #[cfg(any(windows, target_os = "linux"))]
            {
                // SDL handles both HID and decoder notifications. Bound the
                // wait for non-SDL work (feedback, held actions and teardown).
                let budget = Duration::from_millis(if releasing { 1 } else { 8 });
                window.wait_input(
                    video
                        .as_ref()
                        .map_or(budget, |v| v.player.presentation_wait(budget)),
                );
            }
            #[cfg(not(any(windows, target_os = "linux")))]
            {
                let budget = Duration::from_millis(2);
                if let Some(v) = &video {
                    v.player.wait_for_video(budget);
                } else {
                    sleep(budget);
                }
            }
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
    menu.cancel_transfer();
    let stopped = conn.stop();
    if connected {
        let changes = menu.changes().collect();
        record(
            &mut pending,
            changes,
            menu.live(),
            input.transform,
            input_only,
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
    fn startup_cancel_stays_disabled_through_a_decoder_reset() {
        assert!(can_cancel_startup(false, true, false, false));
        assert!(can_cancel_startup(true, false, false, false));
        assert!(!can_cancel_startup(true, false, true, false));
        assert!(!can_cancel_startup(true, true, false, false));
        assert!(!can_cancel_startup(true, false, false, true));
    }

    #[test]
    fn local_shortcuts_are_edge_triggered_and_respect_text_and_menu_focus() {
        use Shortcut::*;
        let key = |code, mods, repeat| Event::Key {
            code,
            mods,
            repeat,
            down: true,
        };
        for (code, action) in [
            (20, Disconnect),
            (45, Volume(-5)),
            (46, Volume(5)),
            (19, Pinch),
            (10, Guide),
        ] {
            assert_eq!(shortcut(&key(code, 7, false), false, false), Some(action));
            assert_eq!(shortcut(&key(code, 3, false), false, false), None);
            assert_eq!(shortcut(&key(code, 7, true), false, false), Some(Ignore));
        }
        assert_eq!(shortcut(&key(66, 0, false), false, true), Some(Typing));
        assert_eq!(shortcut(&key(41, 0, false), true, true), Some(Typing));
        assert_eq!(shortcut(&key(67, 0, false), false, false), Some(Open));
        assert_eq!(shortcut(&key(67, 0, false), false, true), None);
        assert_eq!(shortcut(&key(67, 0, true), false, true), Some(Ignore));
        assert_eq!(shortcut(&key(19, 7, false), true, false), None);
        assert_eq!(shortcut(&key(10, 7, false), false, true), None);
    }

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
            fps_position: 0,
            show_fps: false,
            logs: false,
            debug: false,
            hints: false,
        };
        live.profile.keyboard_type = 2;
        live.profile.volume = 65;
        let transform = DisplayTransform {
            rotation: live.rotation,
            zoom: 2.,
            pan: [0.25, -0.25],
        };
        let mut pending = LiveSettings::new(&library, 0).unwrap();
        record(
            &mut pending,
            vec![Action::KeyboardType, Action::Rotate, Action::Volume],
            &live,
            transform,
            false,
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
        record(&mut pending, vec![Action::Remember], &live, transform, true);
        pending.save(&mut reloaded).unwrap();
        let unchanged = Library::open(&home).unwrap();
        assert_eq!(unchanged.settings.zoom_pan, original);
        assert!(unchanged.settings.stream.remember_zoom_pan);
        let mut pending = LiveSettings::new(&reloaded, 0).unwrap();
        record(&mut pending, vec![Action::Volume], &live, transform, false);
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
