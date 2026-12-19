//! Switch playback loop. Only the application thread acquires the default
//! window, touches HID or owns decoded frames.
use crate::{
    connection::{Command, Connection, Discard, Request},
    control::{Connected, Result},
    controls::{Outcome, StreamMenu},
    desktop::Desktop,
    hosts::Library,
    layer::Layer,
    live_settings::LiveSettings,
    logging::{Logging, Severity},
    playing_input::PlayingInput,
    switch::Window,
};
use artemis_audio::stream::StreamAudio;
use artemis_benchmark::OperationMode;
use artemis_display::{Mode, Page};
use artemis_host::App;
use artemis_playback::{Options, Player};
use artemis_render::Renderer;
use artemis_settings::Profile;
use artemis_video::{
    pacing::Pacing,
    presentation::{DisplayTransform, ScaleMode, Size},
};
use std::time::{Duration, Instant};

extern "C" {
    fn artemis_docked() -> bool;
    fn artemis_stream_tick() -> bool;
}

fn mode() -> Mode {
    // SAFETY: libnx applet services remain active throughout this loop.
    if unsafe { artemis_docked() } {
        Mode::Docked
    } else {
        Mode::Handheld
    }
}

fn tick() -> bool {
    // SAFETY: only the UI thread advances the applet loop. libnx will
    // update the console here only when it owns the window.
    unsafe { artemis_stream_tick() }
}

fn screen(mode: Mode) -> Size {
    let (w, h) = mode.dimensions();
    Size::new(w as i32, h as i32)
}

fn volume(p: &Profile) -> u16 {
    p.volume
        .clamp(0, if p.volume_amplification { 500 } else { 100 }) as u16
}

struct Video {
    // Drop the renderer (including any fenced frame) before the decoder.
    display: Option<(Renderer, Size, Mode)>,
    player: Player,
    retries: u8,
    low_latency: Option<bool>,
    layer: Layer,
}

impl Video {
    fn pump(
        &mut self,
        menu: &StreamMenu,
        output: Mode,
        scale: ScaleMode,
        transform: DisplayTransform,
    ) -> Result<bool> {
        let p = &menu.live().profile;
        if self.low_latency != Some(p.low_latency_pacing) {
            self.player.set_pacing(
                if p.low_latency_pacing {
                    Pacing::LowLatency
                } else {
                    Pacing::Adaptive
                },
                60,
            );
            self.low_latency = Some(p.low_latency_pacing);
        }
        let next = match self.player.pump_scheduled() {
            Ok(Some(next)) if self.player.is_live() => next,
            Ok(_) => return Ok(false),
            Err(_) => return self.retry(),
        };
        let frame = &next.frame;
        let size = Size::new(frame.width() as i32, frame.height() as i32);
        if !matches!(&self.display,Some((_,old,old_output)) if *old==size && *old_output==output) {
            self.display = None;
            self.layer.reset();
            let renderer = Renderer::open(size, output == Mode::Docked)
                .map_err(|_| "Cannot open video display")?;
            self.display = Some((renderer, size, output));
        }
        let (display, _, _) = self.display.as_mut().ok_or("Display unavailable")?;
        display.set_filters(artemis_render::profile_filters(
            p.upscaling_mode,
            p.fsr_preset,
            p.rcas,
            p.rcas_strength,
            p.dithering,
            p.dithering_strength,
        ));
        if self.layer.update(output, menu.page()) {
            let (w, h) = output.dimensions();
            let pixels = self.layer.draw().map(|f| f.rgba());
            display
                .set_overlay(pixels, w as u32, h as u32)
                .map_err(|_| "Overlay upload failed")?;
        }
        let direct = display
            .present_nvtegra(frame, p.force_full_range_video, scale, transform)
            .map_err(|_| "Hardware presentation failed")?;
        if !direct {
            let Ok(image) = frame.to_nv12(p.force_full_range_video) else {
                self.player.recover();
                return self.retry();
            };
            let color = image.color.transform();
            display
                .present(
                    image.luma(),
                    image.chroma(),
                    color.matrix,
                    color.offset,
                    scale,
                    transform,
                )
                .map_err(|_| "Video upload failed")?;
        }
        self.player
            .presented(next, direct, Default::default(), None);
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

#[derive(PartialEq)]
pub enum End {
    Exit,
    Refresh,
    Quit,
}

/// Input-only sessions still use the stream menu. Never allocate an audio
/// device, decoder or deko3d renderer for them.
struct InputScreen {
    window: Window,
    first: bool,
}

impl InputScreen {
    fn update(&mut self, layer: &mut Layer, menu: &StreamMenu, mode: Mode) -> bool {
        if !layer.update(mode, menu.page())
            && !self.first
            && !self.window.0.as_ref().is_some_and(|w| w.needs_resize())
        {
            return true;
        }
        self.first = false;
        let fallback = Page::rows(
            "Artemis Switch",
            [
                "Remote input connected",
                "L + R + Minus + Plus   Disconnect",
            ],
        );
        let page = layer.page().unwrap_or(&fallback);
        if !self.window.show(page) {
            if !unsafe { crate::switch::artemis_console_ready() } {
                return false;
            }
            println!("\x1b[2J\x1b[H{}", page.title);
            for (i, row) in page.rows.iter().enumerate() {
                println!(
                    "{} {}   {}",
                    if i == page.selected { ">" } else { " " },
                    row.label,
                    row.detail
                );
            }
        }
        true
    }
}

pub fn play(
    library: &mut Library,
    mut settings: LiveSettings,
    logging: Option<&Logging>,
    host: Connected<Desktop>,
    app: App,
    profile: Profile,
    encrypted: bool,
    input_only: bool,
) -> Result<End> {
    let mut pads = PlayingInput::open(&library.settings, &profile)?;
    let mut menu = StreamMenu::new(&library.settings, &profile, &host);
    let viewport = screen(mode());
    let screen_size = (viewport.width, viewport.height);
    menu.configure(&app.name, library.home(), screen_size);
    menu.set_upscaling_supported(!input_only);
    if input_only {
        menu.set_quit_allowed(false);
    }
    let request = Request {
        app,
        profile: profile.clone(),
        encrypted,
        screen: screen_size,
        controllers: pads.sample(0).controllers,
    };
    let (renderer, receiver) =
        artemis_playback::channel(profile.frames_queue_size.clamp(1, 16) as usize)
            .ok_or("Invalid video queue length")?;
    let mut video = Video {
        display: None,
        player: Player::new(
            receiver,
            Options {
                hardware: profile.use_hw_decoding,
                threads: profile.decoder_threads,
                low_delay: true,
                force_full: profile.force_full_range_video,
            },
        ),
        retries: 0,
        low_latency: None,
        layer: Layer::default(),
    };
    let (mut connection, control) = if input_only {
        (Connection::start(host, request, Discard, Discard)?, None)
    } else {
        let (audio, control) = StreamAudio::audren(volume(&profile));
        (
            Connection::start(host, request, renderer, audio)?,
            Some(control),
        )
    };
    let epoch = Instant::now();
    let mut connected = false;
    let mut last_frame = epoch;
    let mut input_screen = None;
    let mut next_sample = 0;
    println!("\x1b[2J\x1b[HStarting stream...    B  Cancel\nL + R + Minus + Plus  Disconnect");
    let outcome: Result<End> = (|| loop {
        if !tick() {
            break Ok(End::Exit);
        }
        if connection.finished() {
            break Err("Stream startup or input failed".into());
        }
        if let Some(code) = connection.terminated() {
            if code == 0 {
                break Ok(End::Refresh);
            }
            break Err(format!("Host ended the stream ({code})").into());
        }
        if let Some(audio) = &control {
            if audio.shutdown_requested() {
                break Err("Audio device failed".into());
            }
            audio.set_volume(volume(&menu.live().profile));
        }
        let now = epoch.elapsed().as_millis() as u64;
        let capture = pads.sample(now);
        if connection.features().is_none() {
            if capture.cancel || capture.quit {
                break Ok(End::Refresh);
            }
            std::thread::sleep(Duration::from_millis(8));
            continue;
        }
        if !connected {
            connected = true;
            if let Some(log) = logging {
                log.stream(Severity::Info, "Stream connected");
            }
            last_frame = Instant::now();
            if input_only {
                input_screen = Some(InputScreen {
                    window: Window::open(),
                    first: true,
                });
            }
        }
        let output = mode();
        let frame = video
            .display
            .as_ref()
            .map(|(_, size, _)| *size)
            .unwrap_or_default();
        match menu.frame(&mut pads, capture, &connection, now, frame, screen(output)) {
            Outcome::Disconnect { quit } => {
                break Ok(if quit && !input_only {
                    End::Quit
                } else {
                    End::Refresh
                })
            }
            Outcome::Exit => break Ok(End::Exit),
            Outcome::Continue => (),
        }
        if menu.take_applet_returned() {
            last_frame = Instant::now();
            continue;
        }
        if let Some(device) = &mut input_screen {
            if !device.update(&mut video.layer, &menu, output) {
                break Ok(End::Exit);
            }
            std::thread::sleep(Duration::from_millis(4));
            continue;
        }
        if now >= next_sample {
            next_sample = now.saturating_add(artemis_benchmark::SAMPLE_INTERVAL_MS);
            video.player.connection_status(connection.status());
            if let Some(probe) = video.player.diagnostic_probe() {
                connection.send(Command::Telemetry(probe));
            }
            let metrics = video.player.metrics();
            let mut runtime = metrics.runtime();
            runtime.operation_mode = match output {
                Mode::Handheld => OperationMode::Handheld,
                Mode::Docked => OperationMode::Docked,
            };
            menu.observe(now, &metrics.snapshot, &runtime);
            if let Some(log) = logging.filter(|log| log.enabled()) {
                if let Some(sample) = video.player.take_log(Duration::from_secs(1)) {
                    log.telemetry(&sample);
                }
            }
        }
        if video.pump(&menu, output, pads.mode, pads.transform)? {
            last_frame = Instant::now();
        } else {
            if last_frame.elapsed() > Duration::from_secs(15) {
                break Err("Video stopped arriving".into());
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    })();
    let deadline = Instant::now() + Duration::from_millis(32);
    while !pads.disconnect(|packet| connection.send(Command::Input(packet))) {
        if Instant::now() >= deadline || connection.finished() || connection.terminated().is_some()
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    let stopped = connection.stop();
    let mut exiting = matches!(outcome, Ok(End::Exit));
    let changes: Vec<_> = menu.changes().collect();
    settings.record(changes.into_iter(), menu.live());
    let joined = menu.shutdown(|| {
        if !exiting {
            exiting = !tick();
        }
    });
    drop(input_screen);
    drop(video);
    drop(pads);
    let saved = if connected {
        settings.save(library)
    } else {
        Ok(())
    };
    if let Some(log) = logging {
        if stopped.is_err() || outcome.is_err() {
            log.stream(Severity::Warning, "Stream interrupted");
        } else {
            log.stream(Severity::Info, "Stream disconnected");
        }
    }
    // The renderer retains the complete mapping while the GPU still owns
    // a frame. Do not resume the text console or open another swapchain.
    let deadline = Instant::now() + Duration::from_secs(1);
    while !Renderer::recover_display() {
        if exiting || Instant::now() >= deadline || !tick() {
            return Ok(End::Exit);
        }
        std::thread::sleep(Duration::from_millis(8));
    }
    if exiting {
        return Ok(End::Exit);
    }
    if outcome.is_err() || connected {
        stopped?;
    }
    joined?;
    saved?;
    outcome
}
