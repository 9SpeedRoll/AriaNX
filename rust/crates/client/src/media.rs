//! Switch playback loop. Only the application thread acquires the default
//! window or submits pictures. HID is lent exclusively during video work.
use crate::logging::heartbeat::{Heartbeat, Step};
use crate::{
    connection::{Command, Connection, Discard, Request},
    control::{Connected, Result},
    controls::{sweep::Launch, Outcome, StreamMenu},
    desktop::Desktop,
    display_recovery::{Candidate, DisplayRecovery, Present},
    hud::gpu_wait::SWITCH_NOMINAL_X100,
    image_rotation::{ImageRotation, Startup},
    layer::Layer,
    lifecycle::{before_present, gameplay, FrameStop, InputState, VideoGate},
    logging::{Logging, Severity, StreamWaits},
    playing_input::PlayingInput,
    presentation_delay::PresentationDelay,
    switch::Window,
    switch_system::{Shortcut, StreamSystem},
};
use artemis_audio::stream::StreamAudio;
use artemis_benchmark::OperationMode;
use artemis_display::{Mode, Page};
use artemis_host::App;
use artemis_overlay::StreamPreferences;
use artemis_playback::{telemetry::ScheduledFrame, Options, Player};
use artemis_render::{Renderer, Submission};
use artemis_settings::Profile;
use artemis_video::{
    pacing::{FrameTuning, Pacing},
    presentation::{DisplayTransform, ScaleMode, Size},
};
use std::time::{Duration, Instant};

extern "C" {
    fn artemis_docked() -> bool;
    fn artemis_stream_tick() -> bool;
    fn ar_video_phase_once(offset_us: u32) -> u64;
    fn aria_wifi_at_launch() -> bool;
}

#[cfg(feature = "switch-display-clock")]
mod display_clock {
    extern "C" {
        fn ar_clock_start() -> bool;
        fn ar_clock_stop();
        fn ar_clock_age_ns() -> u64;
        fn ar_clock_period_ns() -> u64;
    }

    pub struct Observer;
    impl Observer {
        pub fn refresh_x100(&self) -> i32 {
            // SAFETY: the observer owns the live subscription. Atomic read only.
            crate::hud::gpu_wait::switch_refresh_x100(unsafe { ar_clock_period_ns() })
        }

        pub fn start() -> Option<Self> {
            // SAFETY: started once per playback session on the owner thread.
            unsafe { ar_clock_start() }.then_some(()).map(|_| Self)
        }
    }
    impl Drop for Observer {
        fn drop(&mut self) {
            // SAFETY: only a successful start creates the owning guard.
            unsafe { ar_clock_stop() }
        }
    }
    pub fn age() -> std::time::Duration {
        // SAFETY: reads only an atomic timestamp and the system counter.
        std::time::Duration::from_nanos(unsafe { ar_clock_age_ns() })
    }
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

/// Current handheld or docked output, before any stream opens.
pub(crate) fn output_size() -> (i32, i32) {
    let size = screen(mode());
    (size.width, size.height)
}

fn screen(mode: Mode) -> Size {
    let (w, h) = mode.dimensions();
    Size::new(w as i32, h as i32)
}

fn volume(p: &Profile) -> u16 {
    p.volume
        .clamp(0, if p.volume_amplification { 500 } else { 100 }) as u16
}

enum LaunchScreen {
    #[cfg(feature = "switch-stream-startup")]
    Animated(Window, artemis_display::StreamStart),
    Static(Window, artemis_settings::Theme, bool),
}

struct Video {
    watch: Heartbeat,
    // Drop the renderer (including any fenced frame) before the decoder.
    display: Option<(Renderer, Size, Mode)>,
    launch_screen: Option<LaunchScreen>,
    startup: Vec<[i64; 20]>,
    startup_active: bool,
    vsync_tick: u64,
    #[cfg(feature = "switch-display-clock")]
    clock_available: bool,
    first_offset: Option<u32>,
    retained: Option<ScheduledFrame>,
    // Renderer::present copies both planes synchronously. One lazy slot suffices.
    fallback: Option<artemis_playback::Nv12Frame>,
    last_view: Option<crate::layer::VideoView>,
    last_draw: Instant,
    player: Player,
    hud: crate::hud::Hud,
    corner: i32,
    virtual_controls: crate::virtual_controls::VirtualControls,
    pacing: Option<Pacing>,
    // None unless the user opted in at session start. Only an explicitly
    // negotiated control extension may steer the host.
    phase: Option<crate::phase::Feedback>,
    phase_offered: bool,
    // The explicit Recovery + phase action opts into feedback for its final
    // window only. This never enables the global gameplay observer.
    diagnostic_steering: bool,
    recording_drain: bool,
    // Read once per session. The image count is fixed with the swapchain.
    triple_buffer: bool,
    early_images: Option<Startup>,
    auto_queue: Option<DisplayRecovery>,
    delay: Option<PresentationDelay>,
    #[cfg(feature = "switch-display-sweep")]
    reservation: Option<Box<crate::presentation_delay::ReserveTrial>>,
    #[cfg(feature = "switch-display-sweep")]
    reservation_control: bool,
    #[cfg(feature = "switch-display-sweep")]
    extreme_recovery: bool,
    /// Only with triple buffering. See image_rotation.rs.
    images: Option<ImageRotation>,
    recovery_skips: u64,
    awaiting_fresh: bool,
    measure: bool,
    waits: StreamWaits,
    probe: crate::stream_probe::Probe,
    layer: Layer,
}

enum Progress {
    Waiting,
    Omitted,
    InputDue(Instant),
    Presented,
    Interrupted(FrameStop),
}

impl Video {
    fn update_launch(&mut self, _ms: u64, _connected: bool) -> Result<()> {
        match &mut self.launch_screen {
            None => Ok(()),
            #[cfg(feature = "switch-stream-startup")]
            Some(LaunchScreen::Animated(window, page)) => {
                let display = window.0.as_mut().ok_or("Startup display unavailable")?;
                display
                    .present_startup(page, _ms, _connected)
                    .map_err(|_| "Cannot draw the startup screen".into())
            }
            Some(LaunchScreen::Static(window, theme, first)) => {
                let mut screen = InputScreen {
                    window,
                    theme: *theme,
                    first: std::mem::take(first),
                };
                if !screen.starting(STARTING) {
                    return Err("Cannot draw the startup screen".into());
                }
                Ok(())
            }
        }
    }

    fn release_steering(&mut self) {
        if std::mem::take(&mut self.diagnostic_steering) {
            crate::phase::publish(crate::phase::Message::Release);
        }
    }

    fn pump(
        &mut self,
        connection: &Connection,
        menu: &mut StreamMenu,
        output: Mode,
        scale: ScaleMode,
        transform: DisplayTransform,
        input_due: Option<Instant>,
        input_lent: bool,
        last_frame: Instant,
        lane: &gameplay::Lane<'_, artemis_pad::Libnx>,
    ) -> Result<Progress> {
        let drain = menu.drain_active();
        let recording = drain && menu.drain_recording();
        let probe = recording && menu.probe_active();
        // Presentation diagnostics require actual swapchain rotation. Ordinary
        // gameplay uses the same owner cadence across all pacing presets.
        let in_place = menu.overlay().in_place == Some(true) && !menu.visible() && !drain;
        if cfg!(feature = "switch-in-place") {
            if let Some((display, _, _)) = &mut self.display {
                let writes = display.set_in_place(in_place);
                if menu.visible() {
                    menu.in_place_writes(writes);
                }
            }
        }
        #[cfg(feature = "switch-display-clock")]
        let aligning = menu.align_video(self.clock_available, drain);
        #[cfg(not(feature = "switch-display-clock"))]
        let aligning = false;
        if let Some(early) = self.early_images.as_mut().filter(|s| s.active()) {
            early.expire(Instant::now());
            if early.stopped {
                menu.capture_startup_images(*early);
            }
        }
        let rotation = probe && menu.rotation_active();
        if probe && (menu.visible() || !self.triple_buffer) {
            menu.stop_probe(if menu.visible() {
                "Menu opened"
            } else {
                "Needs triple buffering"
            });
        }
        // Passive benchmarks follow gameplay. The explicit diagnostics
        // take sole control of omissions and repeats for their entire run.
        let trace = menu.trace_pump();
        let dashboard = menu.visible()
            && menu.overlay().page().dashboard()
            && menu.overlay().results.is_none()
            && !drain;
        // Alignment schedules submissions. It cannot detect a GPU queue that
        // is already a refresh behind. Keep the measured watchdog running
        // with the menu open or closed.
        let allowed =
            !in_place && (!drain || (recording && !menu.visible() && menu.testing_recovery()));
        let track_delay = self.delay.as_mut().is_some_and(|d| d.set_active(allowed));
        if self.startup_active {
            if let Some((display, _, _)) = &self.display {
                while let Some(row) = display.take_gpu_trace() {
                    self.startup.push(row);
                    if self.startup.len() == 8192 {
                        self.startup_active = false;
                        break;
                    }
                }
            }
        }
        if trace == Some(true) {
            #[cfg(feature = "switch-display-sweep")]
            if recording
                && menu.testing_recovery()
                && cfg!(feature = "switch-gpu-overlap")
                && menu.live().profile.bitrate_kbps == 12_500
            {
                self.reservation = Some(Box::new(crate::presentation_delay::ReserveTrial::new(
                    self.reservation_control,
                )));
            }
            let continuous = rotation && self.startup_active;
            self.startup_active = false;
            if probe {
                menu.capture_startup(self.vsync_tick, &self.startup);
            }
            // Preserve pending submission IDs across startup and recording.
            if !continuous {
                if let Some((display, _, _)) = &mut self.display {
                    display.begin_gpu_trace();
                }
            }
        }
        let steering = recording && menu.steering_active() && !menu.visible();
        if !steering {
            self.release_steering();
            if recording && menu.visible() {
                menu.reset_steering();
            }
        }
        if recording != self.recording_drain {
            self.hud.diagnostic_boundary();
            self.recording_drain = recording;
        }
        if recording {
            // Steering needs the last completed submissions before selection.
            if let Some((display, _, _)) = &self.display {
                while let Some(row) = display.take_gpu_trace() {
                    self.hud.gpu_row(self.delay.as_mut(), dashboard, &row);
                    #[cfg(feature = "switch-display-sweep")]
                    if let Some(t) = &mut self.reservation {
                        t.row(&row);
                    }
                    let message = menu.capture_gpu(row);
                    if steering {
                        // On an incompatible host the same timing evidence is
                        // recorded in shadow mode. Never send unnegotiated data.
                        let supported = crate::phase::supported();
                        let queued = message.filter(|_| supported);
                        if let Some(m) = queued {
                            crate::phase::publish(m);
                            self.diagnostic_steering =
                                matches!(m, crate::phase::Message::Report { .. });
                        }
                        menu.capture_phase(supported, queued);
                    }
                }
            }
        }
        let p = &menu.live().profile;
        let pacing = menu.effective_pacing();
        self.player.set_motion_spacing(menu.motion_spacing());
        let changed = self.pacing != Some(pacing);
        // No waiting or redraw is needed to omit a selected picture. The
        // decision also works with uncapped input on the owner thread.
        let auto = !aligning
            && !in_place
            && self.auto_queue.is_some()
            && (!drain || (menu.wifi_comparison() && !menu.visible()))
            && DisplayRecovery::matched_rate(p.fps, p.refresh_rate_x100());
        if !auto || changed {
            if let Some(queue) = &mut self.auto_queue {
                queue.interrupt();
            }
            // An aligned watchdog omission still needs its empty slot,
            // even though the independent queue controller is disabled.
            if changed || (!track_delay && (!probe || menu.visible())) {
                self.awaiting_fresh = false;
            }
        }
        // The recovery sweep measures the delay before any image wakeup.
        let watch_images = !aligning
            && !in_place
            && self.images.is_some()
            && menu.image_wakeup_allowed()
            && !menu.visible()
            && DisplayRecovery::matched_rate(p.fps, p.refresh_rate_x100());
        if !watch_images || changed {
            if let Some(images) = &mut self.images {
                images.interrupt();
            }
        }
        if changed {
            if let Some(delay) = &mut self.delay {
                delay.interrupt();
            }
            self.player.set_pacing(pacing, 60);
            self.pacing = Some(pacing);
        }
        #[cfg(feature = "switch-display-clock")]
        {
            let status = self.player.set_display_clock(
                (aligning && !in_place).then(display_clock::age),
                p.rcas || p.dithering || matches!(p.upscaling_mode, 2..=4),
            );
            // Avoid invalidating the visible overlay for every clock tick.
            if !menu.visible() {
                menu.clock_status(status);
            }
        }
        let phase_eligible = !aligning
            && !in_place
            && self.phase_offered
            && !drain
            && !menu.visible()
            && crate::phase::Feedback::eligible(pacing, menu.live().profile.fps);
        if changed || !phase_eligible {
            if let Some(release) = self.phase.as_mut().and_then(crate::phase::Feedback::reset) {
                crate::phase::publish(release);
            }
        }
        let mut prepared = false;
        let mut defer = None;
        let mut interrupted = None;
        let mut failed = false;
        let mut draw_start = None;
        self.watch.mark(Step::Decode);
        let previous = self
            .retained
            .as_ref()
            .filter(|_| input_lent && !menu.visible());
        let early_post = cfg!(all(
            feature = "switch-early-post-fence",
            feature = "switch-gpu-overlap"
        )) && previous.is_some()
            && self
                .display
                .as_ref()
                .is_some_and(|(display, _, _)| display.pending_post());
        // Opt-in diagnostic only. A retained picture requires an independent
        // input lane. Never park this owner if it owes a controller poll.
        let recovery = previous
            .filter(|_| recording && input_lent && input_due.is_none())
            .and_then(|old| menu.recovery_budget().map(|budget| (old, budget)))
            .filter(|(old, _)| {
                self.player.can_redraw(old)
                    && matches!(&self.display, Some((_, size, current)) if *current == output
                        && *size == Size::new(old.frame.width() as i32, old.frame.height() as i32))
            });
        if let Some((old, (us, minimum))) = recovery {
            if let Some(limit) = menu.recovery_deadline() {
                self.player.arm_recovery_until(old, us, minimum, limit);
            }
        }
        if drain && !recording && input_lent && !menu.visible() {
            if let Some(sweep) = menu.display_sweep() {
                sweep.pace_start(|| {
                    // Only during the first eight fresh pictures of this arm.
                    // Pace before selecting, while input and decode run independently.
                    let start = Instant::now();
                    if let Some(left) =
                        Duration::from_micros(16_667).checked_sub(last_frame.elapsed())
                    {
                        std::thread::sleep(left);
                    }
                    start.elapsed().as_micros() as u64
                });
            }
        }
        let result = self.player.pump_traced(
            previous,
            early_post,
            menu.capture_decoded(),
            |frame, fence_only| {
                // Don't start potentially blocking display work just before a
                // controller read. Leave the refresh slot open until that read.
                if let Some(deadline) = input_due.filter(|t| {
                    t.saturating_duration_since(Instant::now()) <= Duration::from_micros(750)
                }) {
                    defer = Some(deadline);
                    return false;
                }
                let Some((display, size, current)) = self.display.as_mut() else {
                    return true;
                };
                if *current != output
                    || *size != Size::new(frame.width() as i32, frame.height() as i32)
                {
                    return true;
                }
                interrupted = before_present(lane.applet(crate::lifecycle::poll), || {
                    connection.can_present()
                });
                if interrupted.is_some() {
                    return false;
                }
                draw_start = self.measure.then(Instant::now);
                self.watch.mark(Step::Prepare);
                prepared = !fence_only;
                failed = if fence_only {
                    display.retire_post()
                } else {
                    display.prepare_for_selection(cfg!(feature = "switch-gpu-overlap"), early_post)
                }
                .is_err();
                !failed
            },
        );
        if recovery.is_some() {
            if let Some(row) = self.player.take_recovery() {
                menu.recovery_result(row);
            }
        }
        if failed {
            return Err("Video display preparation failed".into());
        }
        if let Some(reason) = interrupted {
            return Ok(Progress::Interrupted(reason));
        }
        if let Some(deadline) = defer {
            return Ok(Progress::InputDue(deadline));
        }
        // A disconnect during decode takes precedence over a video error.
        if !connection.can_present() {
            return Ok(Progress::Waiting);
        }
        let next = result.map_err(|_| "Video decoder failed. Start a new session.")?;
        // Never fill the omitted slot with a retained HUD repaint. Resume
        // UI work on the next picture or after a real stall.
        if self.awaiting_fresh {
            if next.is_none() && last_frame.elapsed() < Duration::from_millis(50) {
                return Ok(Progress::Waiting);
            }
            self.awaiting_fresh = false;
        }
        // Wait for a fresh candidate. Only restart closes the menu, so keep
        // processing menu repaints while a frame action waits for video.
        #[cfg(feature = "switch-renderer-restart")]
        let (manual, manual_skip) = {
            use artemis_overlay::Action;
            let waiting = next.is_none()
                && menu.overlay().renderer_request.is_some_and(|(action, at)| {
                    (action != Action::SkipNextFrame || menu.visible())
                        && at.elapsed() <= Duration::from_millis(500)
                });
            if waiting && !menu.visible() {
                return Ok(Progress::Waiting);
            }
            let valid = menu.overlay().renderer_request.is_some() && !drain && !in_place && next.as_ref().is_some_and(|fresh| {
                self.retained.as_ref().is_some_and(|old| old.generation == fresh.generation)
                    && self.player.can_redraw(fresh)
                    && matches!(&self.display, Some((_, size, current)) if *current == output
                        && *size == Size::new(fresh.frame.width() as i32, fresh.frame.height() as i32))
            });
            let request = if waiting {
                None
            } else {
                menu.take_renderer_request(input_lent || !valid)
                    .filter(|_| valid)
            };
            (
                request == Some(Action::RestartRenderer) && input_lent,
                request == Some(Action::SkipNextFrame),
            )
        };
        #[cfg(not(feature = "switch-renderer-restart"))]
        let (manual, manual_skip) = (false, false);
        let intervention = manual || manual_skip || menu.overlay().renderer_request.is_some();
        let mut queue_sample = None;
        if let Some(fresh) = next
            .as_ref()
            .filter(|_| auto || track_delay || intervention)
        {
            let same_display = self
                .retained
                .as_ref()
                .is_some_and(|old| old.generation == fresh.generation)
                && matches!(&self.display, Some((_, size, current)) if *current == output
                    && *size == Size::new(fresh.frame.width() as i32, fresh.frame.height() as i32));
            if let Some(unit) = fresh.decoded.transport.filter(|_| same_display) {
                let candidate = Candidate {
                    generation: fresh.generation,
                    frame: unit.number,
                    rtp: unit.rtp_timestamp,
                    selected_us: fresh.selected.as_micros() as u64,
                    decoded_us: fresh.decoded.timing.decode_done.as_micros() as u64,
                };
                if manual_skip && self.player.can_redraw(fresh) {
                    if let Some(delay) = &mut self.delay {
                        delay.manual_skip();
                    }
                    if let Some(queue) = &mut self.auto_queue {
                        queue.interrupt();
                    }
                    menu.capture_intervention(
                        "skip",
                        candidate.frame,
                        self.player.playback_time().as_micros() as u64,
                    );
                    if let Some((display, _, _)) = &self.display {
                        let _ = display.timings();
                    }
                    self.recovery_skips = self.recovery_skips.saturating_add(1);
                    self.awaiting_fresh = true;
                    return Ok(Progress::Omitted);
                }
                let mut omit = false;
                let mut severe = false;
                if let Some(delay) = self.delay.as_mut().filter(|_| track_delay) {
                    if trace.is_none() && !self.startup_active {
                        // Normal play never allocates a trace or polls for it while idle.
                        // Preparation has already retired any available command slots.
                        if let Some((display, _, _)) = &self.display {
                            while let Some(row) = display.take_gpu_trace() {
                                self.hud.gpu_row(Some(delay), dashboard, &row);
                            }
                        }
                    }
                    // Each retry verifies the previous skip. Only a new
                    // episode has to wait for the other controller's cooldown.
                    let cooling = !delay.verifying()
                        && self
                            .auto_queue
                            .as_ref()
                            .is_some_and(|q| q.blocks_watchdog(candidate.selected_us));
                    severe = !intervention && delay.suppress_redraw();
                    if severe && (cooling || !self.player.can_redraw(fresh)) {
                        delay.blocked(cooling);
                    } else if severe {
                        omit = delay.should_skip(candidate.frame, candidate.selected_us);
                        if omit {
                            if let Some(queue) = &mut self.auto_queue {
                                queue.external_skip(candidate.selected_us);
                            }
                        }
                    }
                }
                // A queue transition and a two-image episode cannot both
                // spend an omission. Give the measured GPU state priority.
                if let Some(queue) = self.auto_queue.as_mut().filter(|_| auto) {
                    if severe || intervention {
                        queue.interrupt();
                    } else if queue.armed()
                        && self.player.can_redraw(fresh)
                        && queue.should_skip(candidate)
                    {
                        omit = true;
                        if let Some(delay) = &mut self.delay {
                            delay.interrupt();
                        }
                    }
                    queue_sample = Some(candidate);
                }
                if omit {
                    if trace.is_some() {
                        menu.capture_auto_omission(candidate.frame, candidate.selected_us);
                    }
                    if let Some((display, _, _)) = &self.display {
                        // Keep the acquired slot for the next fresh picture.
                        let _ = display.timings();
                    }
                    self.recovery_skips = self.recovery_skips.saturating_add(1);
                    self.awaiting_fresh = true;
                    return Ok(Progress::Omitted);
                }
            } else {
                if let Some(queue) = &mut self.auto_queue {
                    queue.interrupt();
                }
                if let Some(delay) = &mut self.delay {
                    delay.interrupt();
                }
            }
        }
        // Diagnostic only. Consume one *selected* picture, leaving input,
        // decoder, previous displayed frame and the scheduler clock running.
        // Returning here also prevents a local HUD redraw filling the gap.
        if probe
            && next
                .as_ref()
                .zip(self.retained.as_ref())
                .is_some_and(|(fresh, old)| fresh.generation != old.generation)
        {
            menu.stop_probe("Stream changed");
        }
        if probe && !rotation && next.is_some() && !input_lent {
            menu.stop_probe("No input lane");
        }
        if recording && (prepared || probe) && !menu.visible() && (!rotation || input_lent) {
            if let (Some(fresh), Some(old), Some((display, _, _))) =
                (next.as_ref(), previous, self.display.as_ref())
            {
                if let Some(unit) = fresh
                    .decoded
                    .transport
                    .filter(|_| old.generation == fresh.generation && self.player.can_redraw(fresh))
                {
                    let sample = crate::controls::drain::Candidate {
                        frame: i64::from(unit.number),
                        submitted_us: fresh.decoded.timing.network_complete.as_micros() as i64,
                        decoded_us: fresh.decoded.timing.decode_done.as_micros() as i64,
                        selected_us: fresh.selected.as_micros() as i64,
                        prepared,
                    };
                    if menu.drain_selection(sample, || {
                        let t = display.timings();
                        (t.acquire_us, t.fence_us)
                    }) {
                        if probe {
                            self.awaiting_fresh = true;
                            return Ok(Progress::Omitted);
                        }
                        return Ok(Progress::Waiting);
                    }
                    if probe {
                        // One diagnostic pulse on the render owner only. The
                        // retained frame above requires independent HID polling.
                        menu.probe_delay(|us| {
                            let start = Instant::now();
                            std::thread::sleep(Duration::from_micros(us));
                            start.elapsed().as_micros() as u64
                        });
                    }
                }
            }
        }
        if next.is_none()
            && self
                .retained
                .as_ref()
                .is_some_and(|f| !self.player.can_redraw(f))
        {
            self.retained = None;
        }
        let picture = next.as_ref().or(self.retained.as_ref());
        let check = || {
            before_present(lane.applet(crate::lifecycle::poll), || {
                connection.can_present() && picture.is_none_or(|f| self.player.can_redraw(f))
            })
        };
        if let Some(picture) = picture {
            let frame = &picture.frame;
            let size = Size::new(frame.width() as i32, frame.height() as i32);
            if !matches!(&self.display,Some((_,old,old_output)) if *old==size && *old_output==output)
            {
                if let Some(reason) = check() {
                    return Ok(Progress::Interrupted(reason));
                }
                self.display = None;
                prepared = false;
                if std::mem::take(&mut self.diagnostic_steering) {
                    crate::phase::publish(crate::phase::Message::Release);
                }
                if steering {
                    menu.reset_steering();
                }
                if let Some(release) = self.phase.as_mut().and_then(crate::phase::Feedback::reset) {
                    crate::phase::publish(release);
                }
                self.last_view = None;
                self.virtual_controls.reset(&mut self.layer);
                self.hud.reset();
                // Release the menu only when a usable picture establishes
                // geometry. Don't pump the console between owners.
                drop(self.launch_screen.take());
                let open =
                    || Renderer::open_buffered(size, output == Mode::Docked, self.triple_buffer);
                let renderer = match open() {
                    Ok(renderer) => renderer,
                    // Never retry a failed retirement. A transient allocation
                    // failure can end just the sweep and restore normal video.
                    Err(_) if menu.abort_reset() && Renderer::recover_display() => {
                        if let Some(reason) = check() {
                            return Ok(Progress::Interrupted(reason));
                        }
                        open().map_err(|_| "Cannot restore video display")?
                    }
                    Err(_) => return Err("Cannot open video display".into()),
                };
                menu.renderer_opened(
                    self.triple_buffer,
                    output == Mode::Docked,
                    size,
                    screen(output),
                );
                self.display = Some((renderer, size, output));
                if let Some(early) = &mut self.early_images {
                    early.renderer_opened();
                    menu.capture_startup_images(*early);
                }
                #[cfg(feature = "switch-display-sweep")]
                {
                    self.hud.triple_buffer = Some(self.triple_buffer);
                }
                if let Some(images) = &mut self.images {
                    images.renderer_opened();
                }
                if let Some(delay) = &mut self.delay {
                    delay.renderer_opened();
                }
                #[cfg(feature = "switch-display-sweep")]
                {
                    self.reservation = None;
                }
                self.hud.reset_gpu_reading();
                self.hud.gpu_recent = None;
                self.startup.clear();
                self.startup_active = drain && trace.is_none() && self.triple_buffer;
                if self.startup_active {
                    self.startup.reserve(8192);
                }
                self.vsync_tick = 0;
                self.first_offset = menu.search_offset();
            }
        } else if !matches!(&self.display, Some((_, _, current)) if *current == output) {
            // Startup or a mode change needs a real picture to establish geometry.
            return Ok(Progress::Waiting);
        }
        self.watch.mark(Step::Overlay);
        let (display, _, _) = self.display.as_mut().ok_or("Display unavailable")?;
        let p = &menu.live().profile;
        let view = crate::layer::VideoView {
            output,
            scale,
            transform,
            filters: artemis_render::profile_filters(
                p.upscaling_mode,
                // A filter transition on an idle poll would itself refill the
                // queue. Apply the RCAS timing control only on fresh draws.
                if recording && next.is_none() && !menu.visible() {
                    self.last_view
                        .map_or(p.rcas, |previous| previous.filters.rcas)
                } else if recording {
                    menu.effective_rcas()
                } else {
                    p.rcas
                },
                p.rcas_strength,
                p.dithering,
                p.dithering_strength,
            ),
            full_range: p.force_full_range_video,
        };
        use crate::hud::DashboardRefresh;
        let mut page = menu.page();
        // Decide before either cache consumes the change. The old overlay is
        // still valid for this picture if only telemetry changed.
        let refresh = if picture.is_some() && menu.visible() && self.last_view == Some(view) {
            self.hud.dashboard_refresh(
                menu.overlay(),
                &self.layer,
                page.as_ref(),
                [last_frame.elapsed(), self.last_draw.elapsed()],
                next.is_some(),
                trace.is_some() && drain,
            )
        } else {
            DashboardRefresh::Immediate
        };
        // A recording uploads the whole overlay before each draw. Keep its
        // rows comparable and take the readings in the same picture.
        let refresh = match refresh {
            DashboardRefresh::MenuFirst if trace.is_some() => DashboardRefresh::Immediate,
            refresh => refresh,
        };
        if refresh == DashboardRefresh::WaitForVideo {
            return Ok(Progress::Waiting);
        }
        // Bypass both layer and HUD updates. Even an invisible texture upload
        // or an extra draw for a timer tick would contaminate this experiment.
        let immediate = refresh == DashboardRefresh::Immediate && !menu.suppress_overlay();
        let menu_first = refresh == DashboardRefresh::MenuFirst && !menu.suppress_overlay();
        let dirty = (immediate || menu_first)
            && self
                .virtual_controls
                .refresh(&mut self.layer, output, page.take());
        // A debug-only tick on the retained picture would itself disturb
        // the display queue being observed. Do not defer UI or stall updates.
        if auto
            && !dirty
            && next.is_none()
            && self.last_view == Some(view)
            && self.hud.debug_refresh_pending(menu.overlay())
            && last_frame.elapsed() < Duration::from_millis(100)
        {
            return Ok(Progress::Waiting);
        }
        let hud_dirty = immediate
            && self
                .hud
                .update_video(output, menu.overlay(), self.corner, next.is_some());
        if picture.is_none() && !dirty && !hud_dirty {
            return Ok(Progress::Waiting);
        }
        if !view.needs_draw(self.last_view, next.is_some(), dirty || hud_dirty) {
            return Ok(Progress::Waiting);
        }
        // Includes overlay upload, mapping and fallback conversion as well
        // as the individual GPU waits. No extra clock reads when disabled.
        let draw_start = draw_start.or_else(|| self.measure.then(Instant::now));
        let mut upload_pixels = None;
        if dirty || hud_dirty {
            let (w, h) = output.dimensions();
            let visible = self.layer.page().is_some();
            let hidden = !visible && !menu.visible() && !self.virtual_controls.has_pad();
            let keyboard = menu.keyboard_frame(output);
            let crop = if hidden && keyboard.is_none() {
                self.hud.standalone_region()
            } else {
                None
            };
            let (overlay, revision) = match keyboard {
                Some(k) => (Some(k), None),
                None => self.hud.draw_upload(&mut self.layer),
            };
            let pixels = self.virtual_controls.compose(output, visible, overlay);
            // This upload belongs to the display, not the decoder generation.
            // A generation reset must not consume a dirty overlay without
            // applying it to the next picture on this same display.
            if let Some(reason) = before_present(lane.applet(crate::lifecycle::poll), || {
                connection.can_present()
            }) {
                return Ok(Progress::Interrupted(reason));
            }
            match (pixels, crop, revision) {
                (Some(src), Some(bounds), _) => display.set_badge(src, w as u32, h as u32, bounds),
                (Some(src), None, Some(revision)) if visible && trace.is_none() => {
                    display.set_dashboard(src, w as u32, h as u32, revision)
                }
                _ => display.set_overlay(pixels, w as u32, h as u32),
            }
            .map_err(|_| "Overlay upload failed")?;
            upload_pixels = Some(match (pixels, crop) {
                (Some(_), Some([_, _, width, height])) => width * height,
                (Some(_), None) => (w * h) as u32,
                (None, _) => 0,
            });
        }
        if let Some(reason) = check() {
            return Ok(Progress::Interrupted(reason));
        }
        let Some(picture) = picture else {
            // A local repaint never counts as fresh video or delays IDR recovery.
            if let Some(queue) = &mut self.auto_queue {
                queue.interrupt();
            }
            self.watch.mark(Step::Present);
            if trace.is_some() {
                display.trace_submission(-1, 4);
            }
            return match display.present_overlay(&|| !connection.can_present()) {
                Ok(Submission::Drawn) => Ok(Progress::Waiting),
                Ok(Submission::Stale) => Ok(Progress::Interrupted(FrameStop::Stale)),
                _ => Err("Recovery overlay presentation failed".into()),
            };
        };
        let frame = &picture.frame;
        // Copy the generation before the submission borrows anything the
        // decoder reset or teardown may touch. Each probe re-runs the same
        // currency check inside the native call after every blocking fence
        // wait, so a disconnect or generation reset mid-wait can never
        // present an obsolete picture. A fresh probe per call keeps the
        // borrow of the player confined to the synchronous submission.
        let generation = picture.generation;
        display.set_filters(view.filters);
        self.watch.mark(Step::Present);
        if input_lent
            && !menu.visible()
            && self.first_offset.is_some()
            && menu.search_offset() == self.first_offset
        {
            // One bounded diagnostic wait before first acquisition. The player
            // and the input lane keep running. Check the generation again.
            if let Some(offset) = self.first_offset.take() {
                let start = Instant::now();
                // SAFETY: VI is active on the application thread. No handles escape.
                self.vsync_tick = unsafe { ar_video_phase_once(offset) };
                if let (Some(unit), Some(sweep)) = (picture.decoded.transport, menu.display_sweep())
                {
                    sweep.delayed(
                        i64::from(unit.number),
                        picture.selected.as_micros() as i64,
                        start.elapsed().as_micros() as u64,
                        self.vsync_tick != 0,
                    );
                }
                if let Some(reason) = check() {
                    return Ok(Progress::Interrupted(reason));
                }
            }
        }
        self.first_offset = None;
        // Two images in steady use leave no spare one. Then a Wi-Fi hitch can
        // add a refresh of delay that never clears. One redraw can bring in
        // the third. Wait for a picture without its own overlay upload.
        let wake_image = !intervention && watch_images
            // Isolate the treatment for the rest of a measured pass.
            // In normal play, resume image wakeups once verification ends.
            && !self.delay.as_ref().is_some_and(|d| {
                (track_delay && d.suppress_redraw())
                    || (recording && menu.testing_recovery() && d.stats().detected)
            })
            && input_lent
            && !dirty
            && !hud_dirty
            && match (&self.images, next.as_ref()) {
                (Some(images), Some(fresh)) => fresh
                    .decoded
                    .transport
                    .is_some_and(|u| images.due(u.number, fresh.selected.as_micros() as u64)),
                _ => false,
            };
        // All redraw arms have a real fresh picture ready. Reuse the
        // retained AVFrame only for this draw. Its GPU slot pins the surface
        // independently, then the fresh draw prepares its own command slot.
        let fresh_id = next
            .as_ref()
            .and_then(|f| f.decoded.transport)
            .map(|u| i64::from(u.number));
        let legacy_redraw = rotation
            && input_lent
            && !menu.visible()
            && fresh_id.is_some_and(|id| menu.take_rotation_redraw(id));
        let mut redraws = u8::from(wake_image || legacy_redraw);
        if drain && input_lent && !menu.visible() {
            if let (Some(id), Some(sweep)) = (fresh_id, menu.display_sweep()) {
                if !recording && prepared {
                    sweep.startup_draw(id, picture.selected.as_micros() as i64);
                }
                redraws = redraws.max(sweep.redraw_count(id));
            }
        }
        for _ in 0..redraws {
            if let Some(old) = self
                .retained
                .as_ref()
                .filter(|f| f.generation == generation && self.player.can_redraw(f))
            {
                if trace.is_some() || self.startup_active || track_delay {
                    display.trace_submission(
                        old.decoded.transport.map_or(-1, |u| i64::from(u.number)),
                        8,
                    );
                }
                let result =
                    display.present_nvtegra(&old.frame, view.full_range, scale, transform, &|| {
                        !connection.can_present() || !self.player.is_current_generation(generation)
                    });
                display.trace_submission(0, 0);
                match result {
                    Ok(Submission::Drawn) => {
                        if wake_image {
                            // A separate controller has changed the queue.
                            // Do not credit its redraw to a previous skip.
                            if let Some(delay) = &mut self.delay {
                                delay.interrupt();
                            }
                            if let Some(images) = self.images.as_mut().filter(|_| wake_image) {
                                images.redrawn(picture.selected.as_micros() as u64);
                            }
                        }
                        let _ = display.timings();
                        if drain {
                            if let (Some(id), Some(sweep)) = (fresh_id, menu.display_sweep()) {
                                sweep.redrawn(id);
                                if sweep.reserve_due(id, true) {
                                    let image = display
                                        .reserve_next_image()
                                        .map_err(|_| "Cannot reserve image after redraw")?;
                                    sweep.reserved(image);
                                }
                            }
                        }
                        if let Some(reason) = check() {
                            return Ok(Progress::Interrupted(reason));
                        }
                        self.watch.mark(Step::Prepare);
                        display
                            .prepare_for_selection(
                                cfg!(feature = "switch-gpu-overlap"),
                                cfg!(feature = "switch-early-post-fence") && display.pending_post(),
                            )
                            .map_err(|_| "Fresh display preparation failed")?;
                        if let Some(reason) = check() {
                            return Ok(Progress::Interrupted(reason));
                        }
                        self.watch.mark(Step::Present);
                    }
                    Ok(Submission::Stale) => return Ok(Progress::Interrupted(FrameStop::Stale)),
                    Ok(Submission::Fallback) => {
                        menu.stop_probe("Redraw unavailable");
                        break;
                    }
                    Err(_) => return Err("Repeat presentation failed".into()),
                }
            }
        }
        if trace.is_some() || self.startup_active || track_delay || (dashboard && next.is_some()) {
            display.trace_submission(
                picture
                    .decoded
                    .transport
                    .map_or(-1, |u| i64::from(u.number)),
                match (
                    next.is_some(),
                    (self.startup_active || rotation) && menu.visible(),
                ) {
                    (true, true) => 6,
                    (false, true) => 7,
                    (true, false) => 1,
                    (false, false) => 2,
                },
            );
        }
        let direct =
            match display.present_nvtegra(frame, view.full_range, scale, transform, &|| {
                !connection.can_present() || !self.player.is_current_generation(generation)
            }) {
                Ok(Submission::Drawn) => true,
                Ok(Submission::Fallback) => false,
                Ok(Submission::Stale) => return Ok(Progress::Interrupted(FrameStop::Stale)),
                Err(_) => return Err("Hardware presentation failed".into()),
            };
        // A reservation moves the next dequeue forward. Ordinary preparation
        // still retires the command slot and consumes the image fence once.
        let mut saved = None;
        if let Some(early) = self.early_images.as_mut() {
            let was_active = early.active();
            if in_place {
                early.cancel("in_place");
            } else if !direct {
                early.cancel("fallback");
            } else if !connection.can_present() {
                early.cancel("disconnected");
            } else if !self.player.is_current_generation(generation) {
                early.cancel("generation_changed");
            } else if drain || menu.visible() {
                early.cancel("interrupted");
            } else if next.is_some()
                && early.eligible(aligning, in_place, option_env!("ARTEMIS_VERSION"))
            {
                // Snapshot the completed frame before dequeue resets the
                // cached reply and starts the next frame's acquisition time.
                let now = Instant::now();
                saved = Some((now, display.timings(), display.consumer_running_behind()));
                early
                    .after_present_at(display.last_image(), now, || {
                        display.try_reserve_next_image()
                    })
                    .map_err(|_| "Display image acquisition failed")?;
            }
            if was_active {
                menu.capture_startup_images(*early);
            }
        }
        if !direct {
            let conversion = self.measure.then(Instant::now);
            let image = frame.to_nv12_reusing(view.full_range, self.fallback.take());
            if let Some(start) = conversion {
                self.waits.conversion(start.elapsed());
            }
            if let Some(reason) = check() {
                // No software submission will consume the pending fallback tag.
                if trace.is_some() || self.startup_active || track_delay || dashboard {
                    display.trace_submission(0, 0);
                }
                return Ok(Progress::Interrupted(reason));
            }
            let Ok(image) = image else {
                self.player.recover();
                self.retained = None;
                return Err("Video download failed. Start a new session.".into());
            };
            let image = self.fallback.insert(image);
            let color = image.color.transform();
            match display.present(
                image.luma(),
                image.chroma(),
                color.matrix,
                color.offset,
                scale,
                transform,
                &|| !connection.can_present() || !self.player.is_current_generation(generation),
            ) {
                Ok(Submission::Drawn) | Ok(Submission::Fallback) => {}
                Ok(Submission::Stale) => return Ok(Progress::Interrupted(FrameStop::Stale)),
                Err(_) => return Err("Video upload failed".into()),
            }
        }
        if let Some(start) = draw_start {
            let end = saved.as_ref().map_or_else(Instant::now, |(at, _, _)| *at);
            self.waits
                .draw(direct, end.saturating_duration_since(start));
        }
        self.last_view = Some(view);
        self.last_draw = Instant::now();
        // A local redraw also occupies the HID thread, but must not advance
        // the stream's video counters or stall timers.
        let t = saved
            .as_ref()
            .map_or_else(|| display.timings(), |(_, timings, _)| *timings);
        #[cfg(feature = "switch-display-clock")]
        {
            if next.is_some() && !menu.visible() {
                self.player.observe_display_gpu(t.passes.gpu_us);
            }
            menu.clock_sample(self.clock_available, self.player.display_phase_us());
        }
        self.waits.observe(t.fence_us, t.acquire_us, t.present_us);
        self.probe.fence.push(t.fence_us);
        self.probe.present.push(t.present_us);
        let Some(next) = next else {
            if let Some(queue) = &mut self.auto_queue {
                queue.interrupt();
            }
            return Ok(Progress::Waiting);
        };
        // The network callback can replace the generation during a GPU wait.
        // Commit the timer only for a current picture.
        if !connection.can_present()
            || !self.player.record_presentation_at(
                &next,
                t.direct,
                t.passes,
                t.gpu_submit_us,
                saved.as_ref().map_or_else(Instant::now, |(at, _, _)| *at),
            )
        {
            if let Some(queue) = &mut self.auto_queue {
                queue.interrupt();
            }
            return Ok(Progress::Waiting);
        }
        if watch_images {
            if let Some(images) = &mut self.images {
                match (next.decoded.transport, display.last_image()) {
                    (Some(unit), Some(image)) => {
                        images.observe(unit.number, image, next.selected.as_micros() as u64)
                    }
                    _ => images.interrupt(),
                }
            }
        }
        let (at, rtt) = self.player.last_display();
        if let Some(delay) = self.delay.as_mut().filter(|_| track_delay) {
            if let Some(unit) = next.decoded.transport.filter(|_| direct) {
                delay.submitted(
                    unit.number,
                    next.selected.as_micros() as u64,
                    at.as_micros() as u64,
                    next.decoded.timing.network_complete.as_micros() as u64,
                );
            } else {
                delay.interrupt();
            }
        }
        // Include the cached reply in on/off captures even with recovery off.
        let reply = if queue_sample.is_some() || trace.is_some() {
            saved.map_or_else(|| display.consumer_running_behind(), |(_, _, reply)| reply)
        } else {
            None
        };
        #[cfg(feature = "switch-display-sweep")]
        if trace.is_some() && self.extreme_recovery && !drain {
            let profile = &menu.live().profile;
            // Include startup, busy queues, badge updates and healthy rotation.
            // The automatic pair starts after first video and stops on menu open.
            let valid = direct
                && t.direct
                && self.triple_buffer
                && pacing == Pacing::Extreme
                && profile.bitrate_kbps == 11_000
                && profile.fps == 60
                && DisplayRecovery::matched_rate(profile.fps, profile.refresh_rate_x100())
                && !menu.visible()
                && connection.can_present()
                && self.player.is_current_generation(generation);
            if let Some(trial) = menu.extreme_trial() {
                trial
                    .after_present(valid, || display.reserve_next_image())
                    .map_err(|_| "Continuous image reservation failed")?;
            }
        } else if trace.is_some() && recording && self.reservation.is_some() {
            let clean_capture = menu.recovery_trace_clean();
            let profile = &menu.live().profile;
            let failed_verification = self
                .delay
                .as_ref()
                .is_some_and(|d| d.stats().reason == "insufficient_gain" && d.stats().skipped == 1);
            let valid = clean_capture
                && direct
                && t.direct
                && self.triple_buffer
                && profile.fps == 60
                && DisplayRecovery::matched_rate(profile.fps, profile.refresh_rate_x100())
                && pacing == Pacing::LowLatency
                && profile.bitrate_kbps == 12_500
                && !menu.visible()
                && self
                    .retained
                    .as_ref()
                    .is_some_and(|old| old.generation == generation);
            let input = !input_lent || input_due.is_some();
            let overlay = dirty || hud_dirty || upload_pixels.is_some() || menu.visible();
            let preparation = !prepared || wake_image || legacy_redraw;
            let queue = reply != Some(false) || !self.player.can_redraw(&next);
            let trial = self.reservation.as_deref_mut();
            if let Some(trial) = trial {
                let point = crate::presentation_delay::ReturnTrial {
                    id: next.decoded.transport.map_or(-1, |unit| unit.number),
                    selected: next.selected.as_micros() as u64,
                    shown: at.as_micros() as u64,
                    assembly: next.decoded.timing.network_complete.as_micros() as u64,
                    image: display.last_image().unwrap_or(255),
                    generation,
                    valid,
                    clean: valid && !input && !overlay && !preparation && !queue,
                    failed_verification,
                };
                trial.blocked(point.shown, input, overlay, preparation, queue);
                let act = trial
                    .fresh(point, || display.trial_ready())
                    .map_err(|_| "Display trial readiness failed")?;
                if act && connection.can_present() && self.player.is_current_generation(generation)
                {
                    let image = display
                        .reserve_next_image()
                        .map_err(|_| "Display trial reservation failed")?;
                    trial.reserved(image);
                }
                self.reservation_control = trial.next_control();
                if let Some(delay) = &mut self.delay {
                    delay.evidence.reservation_trial = Some(trial.report());
                }
            }
        }
        // Read the cached reply before reserving. Reserve only an image:
        // the next command slot and its pinned frame still retire as usual.
        if drain && direct && !menu.visible() {
            if let (Some(id), Some(sweep)) = (fresh_id, menu.display_sweep()) {
                if !recording {
                    sweep.startup_presented(id, next.selected.as_micros() as i64);
                } else {
                    sweep.burst(id, next.selected.as_micros() as i64);
                }
                if input_lent && sweep.reserve_due(id, false) {
                    let image = display
                        .reserve_next_image()
                        .map_err(|_| "Cannot reserve next display image")?;
                    sweep.reserved(image);
                }
            }
        }
        if let (Some(queue), Some(candidate)) = (&mut self.auto_queue, queue_sample) {
            if let Some(behind) = reply {
                queue.observe(Present {
                    candidate,
                    presented_us: at.as_micros() as u64,
                    acquire_us: t.acquire_us,
                    behind,
                });
            } else {
                queue.interrupt();
            }
        }
        if let Some(phase) = &mut self.phase {
            let message = match next.decoded.transport {
                Some(unit)
                    if phase_eligible
                        && self
                            .retained
                            .as_ref()
                            .is_some_and(|f| f.generation == next.generation) =>
                {
                    phase.observe(crate::phase::Sample {
                        decoded_ns: next.decoded.timing.decode_done.as_nanos() as i64,
                        selected_ns: next.selected.as_nanos() as i64,
                        acquire_us: if prepared { t.acquire_us } else { 0 },
                        rtp: unit.rtp_timestamp,
                    })
                }
                _ => phase.reset(),
            };
            if let Some(message) = message {
                crate::phase::publish(message);
            }
            if !steering {
                menu.capture_phase(self.phase_offered, message);
            }
        }
        if trace.is_some() {
            menu.capture_present(
                [
                    next.decoded.transport.map_or(-1, |u| i64::from(u.number)),
                    next.decoded.timing.network_complete.as_micros() as i64,
                    next.decoded.timing.decode_done.as_micros() as i64,
                    next.selected.as_micros() as i64,
                    at.as_micros() as i64,
                    t.acquire_us as i64,
                    t.fence_us as i64,
                    t.present_us as i64,
                    i64::from(menu.visible()),
                ],
                reply,
                t.direct,
                upload_pixels,
                t.gpu_submit_us,
                &t.passes,
            );
        }
        self.hud.shown(
            at,
            next.decoded.transport,
            rtt,
            [t.acquire_us, t.fence_us, t.present_us],
            [
                next.decoded.worker_start,
                next.decoded.timing.decode_done,
                next.selected,
            ],
            self.player.last_late(),
        );
        // The intervention uses one extra native draw of the just-committed
        // picture. Keep the decoder surface alive and leave input on its lane.
        // Neither the player clock nor the fresh-frame history sees a repeat.
        if recording && direct && input_lent && !menu.visible() && self.player.can_redraw(&next) {
            if let Some(action) = menu.drain_repeat() {
                let current =
                    || connection.can_present() && self.player.is_current_generation(generation);
                if let Some(reason) = before_present(lane.applet(crate::lifecycle::poll), current) {
                    return Ok(Progress::Interrupted(reason));
                }
                self.watch.mark(Step::Prepare);
                display
                    .prepare_for_selection(
                        cfg!(feature = "switch-gpu-overlap"),
                        cfg!(feature = "switch-early-post-fence") && display.pending_post(),
                    )
                    .map_err(|_| "Repeat display preparation failed")?;
                if let Some(reason) = before_present(lane.applet(crate::lifecycle::poll), current) {
                    return Ok(Progress::Interrupted(reason));
                }
                self.watch.mark(Step::Present);
                display.trace_submission(
                    next.decoded.transport.map_or(-1, |u| i64::from(u.number)),
                    action as i64,
                );
                let result = display.present_nvtegra(
                    &next.frame,
                    view.full_range,
                    scale,
                    transform,
                    &|| !current(),
                );
                // This draw owns its own preparation and submission counters.
                // Drop any fallback tag if the mapping became unavailable.
                display.trace_submission(0, 0);
                let _ = display.timings();
                match result {
                    Ok(Submission::Drawn) => menu.drain_repeated(action),
                    Ok(Submission::Stale) => return Ok(Progress::Interrupted(FrameStop::Stale)),
                    Ok(Submission::Fallback) => {}
                    Err(_) => return Err("Repeat presentation failed".into()),
                }
            }
        }
        self.retained = Some(next);
        if refresh == DashboardRefresh::AfterPresent || menu_first {
            // The submission keeps its own surface. Prepare the next overlay
            // through the normal slot ownership checks, without a second draw.
            let refresh_start = trace.is_some().then(Instant::now);
            self.watch.mark(Step::Overlay);
            // MenuFirst already committed this page before the draw.
            if !menu_first {
                self.virtual_controls.refresh(&mut self.layer, output, page);
            }
            self.hud
                .update_video(output, menu.overlay(), self.corner, true);
            let (overlay, revision) = self.hud.draw_upload(&mut self.layer);
            let pixels = self.virtual_controls.compose(output, true, overlay);
            if let Some(reason) = before_present(lane.applet(crate::lifecycle::poll), || {
                connection.can_present()
            }) {
                self.hud.reset();
                return Ok(Progress::Interrupted(reason));
            }
            let (w, h) = output.dimensions();
            let upload_start = refresh_start.map(|_| Instant::now());
            match (pixels, revision) {
                (Some(src), Some(revision)) => {
                    display.set_dashboard(src, w as u32, h as u32, revision)
                }
                _ => display.set_overlay(pixels, w as u32, h as u32),
            }
            .map_err(|_| "Overlay upload failed")?;
            if let (Some(start), Some(upload)) = (refresh_start, upload_start) {
                // This CPU work can delay the following selection. Keep it out
                // of the just-presented picture's pre-submit upload count.
                menu.capture_dashboard_refresh(
                    at.as_micros() as i64,
                    upload.duration_since(start),
                    upload.elapsed(),
                );
            }
        }
        // Only retire a renderer immediately after a fresh, committed draw.
        // HID is lent to the gameplay lane. Keep the decoder and the last
        // picture alive. The regular mode-change path opens the next display.
        if (manual || (drain && !recording))
            && input_lent
            && !menu.visible()
            && connection.can_present()
        {
            if let Some(last) = self.retained.as_ref().filter(|f| self.player.can_redraw(f)) {
                if manual
                    || (drain
                        && !recording
                        && last.decoded.transport.is_some_and(|unit| {
                            menu.search_boundary(unit.number, at.as_micros() as u64)
                        }))
                {
                    if let Some(reason) =
                        before_present(lane.applet(crate::lifecycle::poll), || {
                            connection.can_present() && self.player.can_redraw(last)
                        })
                    {
                        return Ok(Progress::Interrupted(reason));
                    }
                    // The passive drain after pump cannot see the old renderer.
                    if manual && menu.passive_recording() {
                        if let Some((display, _, _)) = &self.display {
                            while let Some(row) = display.take_gpu_trace() {
                                menu.capture_gpu(row);
                            }
                        }
                    }
                    #[cfg(feature = "switch-renderer-restart")]
                    if manual {
                        menu.capture_intervention(
                            "restart",
                            last.decoded.transport.map_or(-1, |unit| unit.number),
                            self.player.playback_time().as_micros() as u64,
                        );
                    }
                    drop(self.display.take());
                    if !Renderer::recover_display() {
                        return Err("Display did not retire during renderer restart".into());
                    }
                }
            }
        }
        Ok(Progress::Presented)
    }
}

#[derive(PartialEq)]
pub enum End {
    #[cfg(feature = "switch-display-sweep")]
    NextBank(Launch),
    #[cfg(feature = "switch-private-tests")]
    Measured,
    Exit,
    Refresh,
    Quit,
}

const STARTING: &str = "Starting stream...    B  Cancel";

/// Input-only sessions still use the stream menu. Never allocate an audio
/// device, decoder or deko3d renderer for them.
struct InputScreen<'a> {
    window: &'a mut Window,
    theme: artemis_settings::Theme,
    first: bool,
}

impl InputScreen<'_> {
    fn starting(&mut self, status: &str) -> bool {
        if !self.first && !self.window.0.as_ref().is_some_and(|w| w.needs_resize()) {
            return true;
        }
        self.first = false;
        // Gameplay startup reads physical B, independent of browser swaps.
        // Reconnecting accepts only the quit chord.
        let (status, cancel) = status
            .strip_suffix("    B  Cancel")
            .map_or((status, ""), |task| (task, "B  Cancel"));
        let mut page = Page::rows("AriaNX", [status, "L + R + Minus + Plus   Disconnect"]);
        page.footer = cancel.into();
        page.theme = self.theme;
        self.show(&page)
    }

    fn update(&mut self, layer: &mut Layer, menu: &mut StreamMenu, mode: Mode) -> bool {
        if !layer.update(mode, menu.page())
            && !self.first
            && !self.window.0.as_ref().is_some_and(|w| w.needs_resize())
        {
            return true;
        }
        self.first = false;
        if let (Some(display), Some(frame)) = (&mut self.window.0, menu.keyboard_frame(mode)) {
            match display.present_frame(frame) {
                Ok(drawn) => {
                    self.first = !drawn;
                    return true;
                }
                Err(_) => self.window.close(),
            }
        }
        let mut fallback = Page::rows(
            "AriaNX",
            [
                "Remote input connected",
                "L + R + Minus + Plus   Disconnect",
            ],
        );
        fallback.footer.clear();
        fallback.theme = self.theme;
        self.show(layer.page().unwrap_or(&fallback))
    }

    fn show(&mut self, page: &Page) -> bool {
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
            if !page.footer.is_empty() {
                println!("{}", page.footer);
            }
        }
        true
    }
}

#[allow(clippy::too_many_arguments)]
pub fn play(
    ui: &mut crate::console::Console,
    logging: Option<&Logging>,
    host: &Connected<Desktop>,
    app: &App,
    preferences: StreamPreferences,
    encrypted: bool,
    input_window: Option<&mut Window>,
    startup: Option<Window>,
    #[cfg(feature = "switch-private-tests")] mut test: Option<&mut crate::combinations::Run>,
    #[cfg(feature = "switch-display-sweep")] choice: Launch,
) -> Result<End> {
    #[cfg(not(feature = "switch-display-sweep"))]
    let choice = Launch::Normal;
    #[cfg(feature = "switch-private-tests")]
    let testing = test.is_some();
    #[cfg(not(feature = "switch-private-tests"))]
    let testing = false;
    // Keep measured starts free of UI submissions when animation is off.
    // Normal play keeps the browser for a static cancel hint until video.
    let animated = cfg!(feature = "switch-stream-startup")
        && ui.library_mut().settings.global.animate_stream_startup;
    let startup = startup.filter(|_| animated || (choice == Launch::Normal && !testing));
    let _lifecycle = crate::lifecycle::Playback::begin();
    let input_only = input_window.is_some();
    // Label the actual stream endpoint. The cable alone says nothing about
    // which saved PC or transport was selected.
    #[cfg(feature = "switch-usb-probe")]
    let usb_route = host.uses_usb();
    #[cfg(not(feature = "switch-usb-probe"))]
    let usb_route = false;
    let mut preferences = preferences;
    #[cfg(feature = "switch-display-sweep")]
    choice.apply(&mut preferences.profile);
    let mut profile = preferences.profile.clone();
    let mut settings = if testing {
        None
    } else {
        Some(ui.live_settings(host, &profile)?)
    };
    let library = ui.library_mut();
    // Automated captures require an explicit build-time opt-in. Releases
    // leave both ARTEMIS_DISPLAY_SWEEP and ARTEMIS_ROTATION_TRIAL unset.
    // The temporary bitrate belongs to this stream only. Keep the saved
    // profile and its identity intact. Low Latency endurance accepts USB
    // as well as Wi-Fi, while Extreme reservations remain Wi-Fi only.
    #[cfg(feature = "switch-display-sweep")]
    let extreme_run = choice.extreme_run()?;
    #[cfg(feature = "switch-display-sweep")]
    let extreme = extreme_run.is_some();
    #[cfg(not(feature = "switch-display-sweep"))]
    let extreme = false;
    #[cfg(feature = "switch-display-sweep")]
    let low_early = extreme_run.and_then(|run| run.startup_override());
    #[cfg(not(feature = "switch-display-sweep"))]
    let low_early: Option<bool> = None;
    if extreme {
        if testing
            || input_only
            || (usb_route && low_early.is_none())
            || mode() != Mode::Handheld
            || !cfg!(feature = "switch-gpu-overlap")
            // SAFETY: libnx services are active. No handles escape the call.
            || (!usb_route && !unsafe { aria_wifi_at_launch() })
        {
            if low_early.is_some() {
                return Err(
                    "Low Latency endurance requires handheld USB or Wi-Fi and GPU overlap".into(),
                );
            }
            return Err("Extreme recovery requires handheld Wi-Fi and GPU overlap".into());
        }
        if !library.settings.global.auto_display_queue_recovery {
            return Err("Enable automatic display queue recovery for this test".into());
        }
    }
    let sweep = cfg!(feature = "switch-display-sweep")
        && !extreme
        && choice != Launch::Normal
        && profile.dimensions(1280, 720) == (1280, 720)
        && DisplayRecovery::matched_rate(profile.fps, profile.refresh_rate_x100());
    let trial = (sweep || option_env!("ARTEMIS_ROTATION_TRIAL") == Some("1"))
        && !extreme
        && !testing
        && !input_only
        && profile.fps == 60
        && (sweep || !library.settings.global.disable_triple_buffer);
    let wifi_trial = trial
        && !usb_route
        && profile.dimensions(1280, 720) == (1280, 720)
        // SAFETY: libnx services are active, no handles escape the call.
        && unsafe { aria_wifi_at_launch() };
    if wifi_trial && !sweep {
        profile.bitrate_kbps = 12_500;
        preferences.profile.bitrate_kbps = profile.bitrate_kbps;
    }
    let mut system = StreamSystem::new(library.settings.global.overlay_system_button);
    let mut gate = VideoGate::default();
    // Uncapped input has no deadline, so the owner cannot lend input and
    // a saved sweep would wait forever for a safe renderer reset. Match the
    // original trials' 250 Hz only for that case, without saving a setting.
    let run_sweep = sweep && (wifi_trial || (trial && usb_route));
    if sweep && !run_sweep {
        return Err("Display tests require Wi-Fi or direct Aria Link USB".into());
    }
    let triple_buffer = run_sweep || extreme || !library.settings.global.disable_triple_buffer;
    let hz = match library.settings.global.input_poll_hz {
        0 if run_sweep || extreme => 250,
        hz => hz,
    };
    let mut pads = PlayingInput::open(&library.settings, &profile)?;
    if library.settings.global.raw_usb_mouse && !testing {
        pads.use_raw_mouse(library.home());
    }
    // Only the repeated-start sweep forces FPS on. Place any badge by the
    // timer so progress ticks upload a compact rectangle at both sizes.
    let mut menu = if extreme || (run_sweep && choice.repeat()) {
        let mut temporary = library.settings.clone();
        if !extreme {
            temporary.show_fps = true;
        }
        temporary.fps_position = Some(1);
        temporary.global.write_log = false;
        StreamMenu::from_preferences(&temporary, preferences, host)
    } else {
        StreamMenu::from_preferences(&library.settings, preferences, host)
    };
    #[cfg(feature = "switch-display-sweep")]
    if let Some(run) = extreme_run {
        menu.arm_extreme_plan(run);
    }
    if !input_only && !testing && choice == Launch::Normal {
        menu.offer_frame_recovery();
        if cfg!(feature = "switch-display-clock") {
            menu.offer_preset_clock();
        } else if cfg!(feature = "switch-in-place") {
            menu.offer_in_place();
        }
    }
    menu.set_initial_rotation(pads.transform.rotation);
    let mut virtual_controls =
        crate::virtual_controls::VirtualControls::load(library.home(), input_only);
    let initial_mode = mode();
    virtual_controls.sync(
        &mut pads,
        initial_mode,
        profile.pointer_mode,
        !input_only && menu.live().pinch_to_zoom,
    )?;
    let viewport = screen(initial_mode);
    let screen_size = (viewport.width, viewport.height);
    menu.configure(&app.name, library.home(), screen_size);
    menu.set_upscaling_supported(!input_only);
    if input_only {
        menu.set_input_only();
    }
    let g = &library.settings.global;
    let tuning = FrameTuning {
        jitter_buffer: g.jitter_buffer,
        spike_buffer: g.spike_buffer,
        gradual_release: g.gradual_release,
        preallocate_frames: g.preallocate_frames,
    };
    #[cfg(feature = "switch-private-tests")]
    let tuning = test.as_ref().map_or(tuning, |run| run.case.tuning());
    let initial = pads.sample(0);
    let extended = choice == Launch::Extended;
    // Read the small progress checkpoint before the connection starts.
    // Never read SD while a frame is waiting for selection.
    let sweep_history = (run_sweep && !choice.passive()).then(|| {
        let key = format!(
            "{}-{}-{:?}-{}-{}-{:?}",
            if usb_route { "usb" } else { "wifi" },
            profile.bitrate_kbps,
            profile.video_codec,
            profile.refresh_rate_x100(),
            hz,
            initial_mode
        );
        let seed = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;
        crate::controls::sweep::History::load(library.home(), key, seed)
    });
    let request = Request {
        // Leave Rubylight negotiation off pending hardware validation.
        // None suppresses both the launch parameter and native control messages.
        video_wifi: None,
        app: app.clone(),
        profile: profile.clone(),
        encrypted,
        screen: screen_size,
        controllers: initial.controllers,
    };
    let queue_size = profile.frames_queue_size.clamp(1, 16);
    let startup_scope = !input_only
        && triple_buffer
        && ((choice == Launch::Normal && !testing && !trial) || low_early.is_some());
    let early_requested = low_early.unwrap_or(
        !input_only
            && triple_buffer
            && choice == Launch::Normal
            && !testing
            && !trial
            && library.settings.global.early_image_acquisition,
    );
    menu.capture_queue(
        queue_size,
        tuning,
        library.settings.global.auto_display_queue_recovery,
        early_requested,
    );
    let (renderer, receiver) = artemis_playback::switch_channel(queue_size as usize)
        .ok_or("Invalid video queue length")?;
    let renderer = renderer.with_slice_threads(profile.request_slice_threads());
    let diagnostic_log = logging.filter(|l| !input_only && l.enabled());
    let measuring = diagnostic_log.is_some();
    #[cfg(feature = "switch-tailscale")]
    let builtin = library.mesh.tailscale_monitor().filter(|_| !usb_route);
    let cpu_label = diagnostic_log.map(|_| std::sync::Arc::new(std::sync::Mutex::new(None)));
    unsafe extern "C" {
        fn ariaEnableTiming(enabled: u32);
    }
    // SAFETY: initialize before the single video receiver starts.
    unsafe { ariaEnableTiming(u32::from(diagnostic_log.is_some())) };
    let watch = if let Some(log) = diagnostic_log {
        unsafe extern "C" {
            fn threadGetCurHandle() -> u32;
        }
        // SAFETY: read only the current UI thread's borrowed handle.
        let main_thread = unsafe { threadGetCurHandle() };
        let mut cpu = crate::receive_timing::CpuSampler::default();
        let label = cpu_label.clone();
        #[cfg(feature = "switch-tailscale")]
        let tunnel = builtin.clone();
        let read = receiver.progress_reader();
        let mut baseline: Option<[u32; 4]> = None;
        Heartbeat::start(log, Duration::from_millis(500), move || {
            unsafe extern "C" {
                fn ariaReadProgress(out: *mut u32);
                fn ariaTakeTiming(out: *mut u64);
                fn ar_stream_cpu_ticks(out: *mut u64, main: u32, worker: u32);
                fn ar_video_wait_stage() -> u32;
            }
            let mut totals = [0; 4];
            // SAFETY: four outputs from relaxed atomic loads, no reset or retained pointer.
            unsafe { ariaReadProgress(totals.as_mut_ptr()) };
            // SAFETY: reads only the renderer's atomic wait marker.
            let gpu = match unsafe { ar_video_wait_stage() } {
                1 => "fence",
                2 => "acquire",
                3 => "present",
                _ => "none",
            };
            let old = baseline.replace(totals).unwrap_or(totals);
            let mut line = format!("gpuWait={gpu} udpTotal={} assembledTotal={} udpDelta={} assembledDelta={} rtpExpected={} rtpMissing={}",
                totals[0], totals[1], totals[0].wrapping_sub(old[0]), totals[1].wrapping_sub(old[1]),
                totals[2].wrapping_sub(old[2]), totals[3].wrapping_sub(old[3]));
            if let Some(m) = read() {
                line.push_str(&format!(" rx={} accepted={} decoded={} shown={} queue={} discarded={} errors={} idr={} gen={}",
                    m.received, m.accepted, m.decoded, m.presented, m.pending_packets,
                    m.discarded_packets, m.decode_errors, m.need_idr, m.generation));
            } else {
                line.push_str(" playback=busy");
            }
            let mut timing = [0u64; 37];
            // SAFETY: two 17-bin histograms and three counters, no retained pointer.
            unsafe { ariaTakeTiming(timing.as_mut_ptr()) };
            line.push_str(&crate::receive_timing::summary(&timing));
            #[cfg(feature = "switch-tailscale")]
            let worker = tunnel.as_ref().map_or(0, |m| m.worker_handle());
            #[cfg(not(feature = "switch-tailscale"))]
            let worker = 0;
            let mut ticks = [0; 6];
            // SAFETY: six synchronous outputs. A retired thread reports unavailable.
            unsafe { ar_stream_cpu_ticks(ticks.as_mut_ptr(), main_thread, worker) };
            let text = cpu.sample(ticks, &mut line);
            if let Some(mut slot) = label.as_ref().and_then(|v| v.try_lock().ok()) {
                *slot = text;
            }
            line
        }).unwrap_or_else(|_| {
            log.stream(Severity::Info, "Stream watch unavailable");
            Heartbeat::default()
        })
    } else {
        Heartbeat::default()
    };
    let options = Options {
        hardware: profile.use_hw_decoding,
        threads: profile.decoder_threads,
        low_delay: true,
        force_full: profile.force_full_range_video,
        full_clock: library.settings.global.full_decoder_clock,
        device: None,
    };
    #[cfg(feature = "switch-display-clock")]
    // Start even when saved Off, so turning it on takes effect in this stream.
    let _observer = menu
        .live()
        .display_clock
        .and_then(|_| display_clock::Observer::start());
    #[cfg(feature = "switch-display-clock")]
    menu.clock_sample(_observer.is_some(), None);
    let mut player = if input_only {
        Player::new(receiver, options)
    } else {
        Player::threaded_with_setup(receiver, options, move || {
            crate::lifecycle::schedule_decoder();
            if measuring {
                unsafe extern "C" {
                    fn ariaRegisterDecoder();
                }
                // SAFETY: register once on the decoder thread before its loop.
                unsafe { ariaRegisterDecoder() };
            }
        })
        .map_err(|_| "Cannot start video decoder thread")?
    };
    if !input_only {
        player.set_frame_tuning(tuning);
    }
    player.set_adaptive_reserve(cfg!(feature = "switch-adaptive-reserve"));
    let recovery_test = run_sweep && choice.recovery_test();
    let detect_delay = !input_only
        && triple_buffer
        && (recovery_test
            || extreme
            || (choice == Launch::Normal
                && !testing
                && !trial
                && library.settings.global.auto_display_queue_recovery
                && DisplayRecovery::matched_rate(profile.fps, SWITCH_NOMINAL_X100)));
    let mut video = Video {
        launch_screen: startup.map(|window| {
            let theme = library.settings.global.theme;
            #[cfg(feature = "switch-stream-startup")]
            if animated {
                let page = artemis_display::StreamStart::new(
                    theme,
                    &app.name,
                    &host.info().hostname,
                    choice.startup_label(),
                );
                return LaunchScreen::Animated(window, page);
            }
            LaunchScreen::Static(window, theme, true)
        }),
        #[cfg(feature = "switch-display-sweep")]
        reservation: None,
        #[cfg(feature = "switch-display-sweep")]
        reservation_control: false,
        #[cfg(feature = "switch-display-sweep")]
        extreme_recovery: extreme && low_early.is_none(),
        delay: detect_delay.then(|| PresentationDelay::new(profile.fps, SWITCH_NOMINAL_X100)),
        startup: Vec::new(),
        startup_active: false,
        vsync_tick: 0,
        #[cfg(feature = "switch-display-clock")]
        clock_available: _observer.is_some(),
        first_offset: None,
        watch,
        display: None,
        retained: None,
        fallback: None,
        last_view: None,
        last_draw: Instant::now(),
        hud: {
            let mut hud = crate::hud::Hud::default();
            hud.set_display_refresh(SWITCH_NOMINAL_X100);
            hud
        },
        corner: library.settings.global.debug_stats_corner,
        virtual_controls,
        player,
        pacing: None,
        // Preserve the saved opt-in without starting a feedback observer.
        phase: None,
        phase_offered: false,
        diagnostic_steering: false,
        recording_drain: false,
        triple_buffer,
        early_images: startup_scope.then(|| Startup::new(early_requested)),
        images: (!input_only && triple_buffer).then(ImageRotation::default),
        auto_queue: (!input_only && library.settings.global.auto_display_queue_recovery)
            .then(DisplayRecovery::default),
        recovery_skips: 0,
        awaiting_fresh: false,
        measure: !input_only && logging.is_some_and(Logging::enabled),
        waits: StreamWaits::default(),
        probe: Default::default(),
        layer: Layer::default(),
    };
    video.hud.usb_route = usb_route;
    if wifi_trial || extreme {
        video.hud.route = Some(if sweep || extreme {
            format!("Wi-Fi at launch | {} kbps", profile.bitrate_kbps)
        } else {
            "Wi-Fi at launch | 12.5 Mbps comparison".into()
        });
    }
    if !sweep && (wifi_trial || (trial && usb_route)) {
        menu.start_silent_rotation(wifi_trial);
    }
    if usb_route {
        video.hud.route = Some("Aria Link | Direct USB".into());
    }
    let address = host.address().host();
    let sysmodule = !usb_route
        && library.mesh.status().active_provider.is_none()
        && (address
            .parse::<std::net::Ipv4Addr>()
            .is_ok_and(|ip| matches!(ip.octets(), [100, 64..=127, _, _]))
            || address
                .trim_end_matches('.')
                .to_ascii_lowercase()
                .ends_with(".ts.net"));
    let mut route = None;
    let mut packets = [0u32; 5];
    let mut last_udp = None;
    let mut probe_at = Duration::ZERO;
    crate::stream_probe::QUERY.store(sysmodule, std::sync::atomic::Ordering::Relaxed);
    let mut network = crate::switch::STREAM_NETWORK
        .session(|| (crate::switch::read_network(), crate::stream_probe::peers()))?;
    video.update_launch(0, false)?;
    let (mut connection, control) = if input_only {
        (
            Connection::start(host.clone(), request, Discard, Discard)?,
            None,
        )
    } else {
        let (audio, control) = StreamAudio::audren(volume(&profile));
        (
            Connection::start(host.clone(), request, renderer, audio)?,
            Some(control),
        )
    };
    #[cfg(feature = "switch-private-tests")]
    if let Some(run) = test.as_deref_mut() {
        run.phase = if host.running_matches(app) {
            "resume"
        } else {
            "launch"
        };
    }
    let mut measure = video.measure;
    connection.measure_input(measure);
    let epoch = Instant::now();
    let mut connected = false;
    let mut last_frame = epoch;
    let mut input_screen = input_window.map(|window| InputScreen {
        window,
        theme: library.settings.global.theme,
        first: true,
    });
    let mut next_sample = 0;
    let mut network_tick = epoch.checked_sub(Duration::from_secs(2)).unwrap_or(epoch);
    let stop_audio = control.clone();
    let stop_decoder = video.player.stop_request();
    let stop_connection = connection.stop_request();
    let _stop = crate::app_lifecycle::on_stop(move || {
        if let Some(audio) = stop_audio {
            audio.request_stop();
        }
        stop_decoder();
        stop_connection();
    });
    let mut background = false;
    #[cfg(feature = "switch-display-sweep")]
    let mut can_resume = (run_sweep && matches!(choice, Launch::Check | Launch::Requested))
        || extreme_run.is_some_and(|r| r.number < r.total);
    let play = |lane: &gameplay::Lane<'_, artemis_pad::Libnx>, active: bool| -> Result<End> {
        if (run_sweep || extreme) && !active {
            return Err("Display test unavailable without a gameplay input thread".into());
        }
        if active {
            if let Some(history) = sweep_history {
                menu.start_display_sweep(history, extended);
            } else if run_sweep && choice.passive() {
                menu.start_display_monitor(choice);
            }
        }
        loop {
            video.watch.mark(Step::Input);
            let mut lease = lane.claim();
            let report = std::mem::take(&mut lease.report);
            if measure {
                video.waits.gameplay(&report);
            }
            let gameplay::State {
                pads,
                clock: hid_clock,
                ..
            } = &mut *lease;
            let pads = &mut **pads;
            match crate::lifecycle::poll() {
                crate::lifecycle::Action::Continue => (),
                crate::lifecycle::Action::Disconnect => {
                    // The host may still accept a launch while the owner is
                    // stopping. Decide after join, separately from B / Cancel.
                    background = true;
                    break Ok(End::Refresh);
                }
                crate::lifecycle::Action::Exit => break Ok(End::Exit),
            }
            #[cfg(feature = "switch-private-tests")]
            if let Some(run) = test.as_deref() {
                if run.finished(run.elapsed()) {
                    if run.has_samples() {
                        break Ok(End::Measured);
                    }
                    break Err("Combination test timed out".into());
                }
            }
            // The browser's applet loop is suspended during play. Keep link
            // changes flowing to the provider worker, including input-only mode.
            video.watch.mark(Step::Network);
            let due = network_tick.elapsed() >= Duration::from_secs(2);
            if let Some((snapshot, peers)) = network.poll(due) {
                if sysmodule {
                    route = crate::stream_probe::route(&peers, &host.info().hostname)
                        .map(|r| (Instant::now(), r));
                }
                let started = measure.then(Instant::now);
                crate::switch::apply_network(ui, snapshot);
                if let Some(start) = started {
                    video.waits.network(start.elapsed());
                }
            }
            if due {
                network_tick = Instant::now();
                if let (Some(log), Some(report)) = (logging, crate::nbx::report()) {
                    log.stream(Severity::Info, &report);
                }
                #[cfg(feature = "switch-remote")]
                if let Some(log) = logging {
                    log.netbird_pump(ui.library_mut());
                }
            }
            if connection.host_ended()? {
                break Ok(End::Refresh);
            }
            if connection.finished() {
                break Err("Stream startup or input failed".into());
            }
            if let Some(audio) = &control {
                if audio.shutdown_requested() {
                    break Err("Audio device failed".into());
                }
                audio.set_volume(volume(&menu.live().profile));
            }
            let now = epoch.elapsed().as_millis() as u64;
            let output = mode();
            video.virtual_controls.sync(
                pads,
                output,
                menu.live().profile.pointer_mode,
                !input_only && menu.live().pinch_to_zoom,
            )?;
            video.watch.mark(Step::Controls);
            let visible = input_only
                || video
                    .retained
                    .as_ref()
                    .is_some_and(|f| video.player.can_redraw(f));
            // Only throttle gameplay reads. Startup, recovery, overlay and
            // teardown bypass the clock. Presentation still runs every pass.
            let returned = report
                .capture
                .filter(|capture| visible || capture.quit || capture.overlay);
            let skipped_input = returned.is_none() && connected && visible && !menu.visible() && {
                hid_clock.follow_mouse(pads.mouse_captured());
                !hid_clock.due(epoch.elapsed())
            };
            if skipped_input {
                pads.flush_release(|packet| connection.send(Command::Input(packet)));
                // Input-only sessions have no video pump or frame timeout.
                if input_only {
                    std::thread::sleep(hid_clock.input_wait(epoch.elapsed(), menu.visible()));
                    continue;
                }
            } else {
                let sampled_at = measure.then(|| epoch.elapsed());
                let mut capture = returned.unwrap_or_else(|| pads.sample(now));
                if testing && (capture.cancel || capture.quit || capture.overlay) {
                    break Ok(End::Refresh);
                }
                let Some(server) = connection.server_info() else {
                    if gate.sample(false, capture.cancel, capture.quit) == InputState::Cancel {
                        break Ok(End::Refresh);
                    }
                    if let Some(screen) = &mut input_screen {
                        if !screen.starting(STARTING) {
                            break Ok(End::Exit);
                        }
                    }
                    video.update_launch(now, false)?;
                    std::thread::sleep(Duration::from_millis(8));
                    continue;
                };
                if !connected {
                    #[cfg(feature = "switch-private-tests")]
                    if let Some(run) = test.as_deref_mut() {
                        run.phase = "first_frame";
                        run.matched = Some(crate::nbx::matched());
                        if run.matched != Some(run.nx) {
                            break Err("NX peer availability changed".into());
                        }
                    }
                    menu.install_negotiated_info(server);
                    video.phase_offered = video.phase.is_some() && crate::phase::supported();
                    connected = true;
                    if let Some(log) = logging {
                        log.stream(Severity::Info, "Stream connected");
                    }
                    last_frame = Instant::now();
                    if let Some(screen) = &mut input_screen {
                        screen.first = true;
                    }
                }
                let state = gate.sample(visible, capture.cancel, capture.quit);
                let gameplay = state == InputState::Ready
                    && menu.gameplay_focus()
                    && !capture.quit
                    && !capture.overlay
                    && !capture.mouse;
                match system.tick(now, menu.live().guide_system, gameplay) {
                    Some(Shortcut::Overlay) => capture.overlay = true,
                    Some(Shortcut::Guide) => pads.pulse_guide(now),
                    None => (),
                }
                if testing && capture.overlay {
                    break Ok(End::Refresh);
                }
                if measure && returned.is_none() {
                    video
                        .waits
                        .hid(sampled_at.filter(|_| gameplay && !capture.overlay && !capture.mouse));
                }
                if state == InputState::Release {
                    menu.suspend_input(pads);
                }
                let recovery_menu = gate.recovery_menu(
                    &state,
                    capture.overlay,
                    menu.visible(),
                    menu.gameplay_focus(),
                );
                if state == InputState::Ready || recovery_menu {
                    if returned.is_some() && !recovery_menu {
                        menu.accept_gameplay(&report);
                    }
                    if capture.overlay || capture.mouse {
                        system.pause();
                    }
                    let frame = video
                        .display
                        .as_ref()
                        .map(|(_, size, _)| *size)
                        .unwrap_or_default();
                    match menu.frame(pads, capture, &connection, now, frame, screen(output)) {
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
                    #[cfg(feature = "switch-display-sweep")]
                    if menu.visible() {
                        can_resume = false;
                    }
                    if !menu.gameplay_focus() {
                        video.waits.hid(None);
                        system.pause();
                    }
                    if menu.take_applet_returned() {
                        crate::lifecycle::network::interrupt();
                        video.waits.hid(None);
                        last_frame = Instant::now();
                        continue;
                    }
                    if let Some(device) = &mut input_screen {
                        if !connection.can_present() {
                            continue;
                        }
                        if !device.update(&mut video.layer, &mut menu, output) {
                            break Ok(End::Exit);
                        }
                        std::thread::sleep(hid_clock.input_wait(epoch.elapsed(), menu.visible()));
                        continue;
                    }
                } else {
                    if state == InputState::Cancel {
                        break Ok(End::Refresh);
                    }
                    pads.flush_release(|packet| connection.send(Command::Input(packet)));
                }
            }
            video.watch.mark(Step::Metrics);
            if now >= next_sample {
                next_sample = now.saturating_add(artemis_benchmark::SAMPLE_INTERVAL_MS);
                video.player.connection_status(connection.status());
                if let Some(probe) = video.player.diagnostic_probe() {
                    connection.send(Command::Telemetry(probe));
                }
                menu.set_video_codec(video.player.negotiated_codec());
                let metrics = video.player.metrics();
                #[cfg(feature = "switch-private-tests")]
                if let Some(run) = test.as_deref_mut() {
                    run.observe_loss(run.elapsed(), metrics.missing_frames);
                }
                #[cfg(feature = "switch-display-clock")]
                if let Some(observer) = &_observer {
                    let refresh = observer.refresh_x100();
                    video.hud.set_display_refresh(refresh);
                    if let Some(delay) = &mut video.delay {
                        delay.update_display_refresh(refresh);
                    }
                }
                video.hud.observe(now, &metrics);
                video.hud.raw_mouse(crate::raw_mouse::state());
                if sysmodule {
                    let (path, title) = route
                        .as_ref()
                        .filter(|(at, _)| at.elapsed() < Duration::from_secs(5))
                        .map_or_else(
                            || {
                                (
                                    crate::hud::Tailscale::Unknown,
                                    "Tailscale-nx | Route and tunnel RTT unavailable".into(),
                                )
                            },
                            |(_, r)| r.clone(),
                        );
                    video.hud.tailscale = Some(path);
                    video.hud.route = Some(title);
                }
                let enabled = video.measure || menu.live().debug;
                if measure != enabled {
                    measure = enabled;
                    connection.measure_input(enabled);
                    video.waits.hid(None);
                }
                let mut batch = [0u32; 7];
                unsafe extern "C" {
                    fn ariaTakeVideoCounts(out: *mut u32);
                }
                // SAFETY: the Switch common-c patch exchanges exactly seven u32 counters.
                unsafe {
                    ariaTakeVideoCounts(batch.as_mut_ptr());
                }
                let wifi = metrics.device.filter(|_| !usb_route).and_then(|d| d.wifi());
                menu.capture_link(video.hud.link(now, batch), wifi);
                if batch[0] > 0 {
                    last_udp = Some(now);
                }
                video.hud.udp_active =
                    Some(last_udp.is_some_and(|at| now.saturating_sub(at) < 500));
                for (total, n) in packets.iter_mut().zip(batch[..5].iter().copied()) {
                    *total = total.saturating_add(n);
                }
                if connected && !input_only && connection.can_present() {
                    if let Some(attempt) = video.hud.recover(now, last_frame.elapsed(), || {
                        connection.send(Command::Keyframe(Instant::now()))
                    }) {
                        if let Some(log) = logging.filter(|log| log.enabled()) {
                            log.stream(Severity::Info, &format!(
                                "Keyframe request queued attempt={attempt} ageMs={} received={} decoded={} shown={}",
                                last_frame.elapsed().as_millis(),metrics.received,metrics.decoded,metrics.presented));
                        }
                    }
                }
                let mut runtime = metrics.runtime();
                runtime.wifi = wifi;
                runtime.operation_mode = match output {
                    Mode::Handheld => OperationMode::Handheld,
                    Mode::Docked => OperationMode::Docked,
                };
                menu.capture_route(video.hud.route.as_deref());
                video.hud.display_queue = video.auto_queue.as_ref().map(|queue| {
                    let s = queue.stats();
                    [s.behind, s.observations, video.recovery_skips]
                });
                if recovery_test {
                    if let Some(delay) = &video.delay {
                        menu.capture_recovery_stats(delay.stats(), animated);
                        menu.capture_delay_evidence(delay);
                    }
                }
                // A typical sample beats the newest one the dashboard kept.
                if let Some(gpu) = video.delay.as_ref().and_then(|d| d.recent_gpu()) {
                    video.hud.gpu_recent = Some(gpu);
                }
                menu.set_recovery(
                    (!input_only)
                        .then(|| video.delay.as_ref().map_or("Off", |delay| delay.status())),
                    Some(video.recovery_skips),
                    video.delay.as_ref().and_then(|d| {
                        d.cooldown_seconds(video.player.playback_time().as_micros() as u64)
                    }),
                );
                menu.observe_dashboard(now, &metrics.snapshot, &runtime);
                #[cfg(feature = "switch-display-sweep")]
                if can_resume && connected && !menu.visible() && connection.can_present() {
                    let status = menu.overlay().comparison_status;
                    if let Some(next) = choice
                        .resume(status)
                        .or_else(|| extreme_run.and_then(|run| run.resume(status)))
                    {
                        // Normal shutdown below joins the worker, releases pictures
                        // and retires the renderer before returning to the caller.
                        break Ok(End::NextBank(next));
                    }
                }
                if let Some(sample) = video.player.take_log(Duration::from_secs(1)) {
                    if let Some(mut slot) = cpu_label.as_ref().and_then(|v| v.try_lock().ok()) {
                        video.hud.cpu_line = slot.take();
                    }
                    let input = connection.take_input_dwell_us();
                    let waits = video.waits.take(sample.elapsed);
                    let span = sample.elapsed.saturating_sub(probe_at).as_millis() as u64;
                    probe_at = sample.elapsed;
                    video.player.swap_timings(&mut video.probe.timings);
                    unsafe extern "C" {
                        fn ariaTakeFrameCounts(out: *mut u32);
                    }
                    // SAFETY: the common-c frame probe writes six unsigned 32-bit values.
                    unsafe {
                        ariaTakeFrameCounts(video.probe.frames.as_mut_ptr());
                    }
                    video.hud.probe_lines = video.probe.lines(
                        span,
                        std::mem::take(&mut packets),
                        waits.hid_gap_us,
                        input,
                    );
                    #[cfg(feature = "switch-tailscale")]
                    if let Some(monitor) = &builtin {
                        video.hud.route = None;
                        video.hud.tailscale = None;
                        if let Some((path, title, lines, detail)) =
                            crate::stream_probe::builtin(monitor)
                        {
                            video.hud.tailscale = Some(path);
                            video.hud.route = Some(title);
                            video.hud.probe_lines.extend(lines);
                            if let Some(log) = logging.filter(|log| log.enabled()) {
                                log.stream(
                                    Severity::Info,
                                    &format!("t={:.3}s {detail}", probe_at.as_secs_f64()),
                                );
                            }
                        }
                    }
                    if let Some(log) = logging.filter(|log| log.enabled()) {
                        if let Some(queue) = &video.auto_queue {
                            let s = queue.stats();
                            video.hud.probe_lines.push(format!(
                                "displayQueue behind={}/{} episodes={} omitted={}",
                                s.behind, s.observations, s.episodes, s.skipped
                            ));
                        }
                        if let Some(images) = &video.images {
                            video
                                .hud
                                .probe_lines
                                .push(format!("imageRedraws={}", images.redraws()));
                        }
                        if let Some(early) = &video.early_images {
                            video
                                .hud
                                .probe_lines
                                .push(format!("startupImages={early:?}"));
                        }
                        if let Some(delay) = &video.delay {
                            video.hud.probe_lines.push(format!(
                                "gpuRecovery={} cooldown={:?}",
                                delay.stats().reason,
                                delay.outcomes()
                            ));
                        }
                        log.telemetry_with_waits(&sample, input, waits);
                        log.stream(
                            Severity::Info,
                            &format!(
                                "probe t={:.3}s {} | {} | {}",
                                probe_at.as_secs_f64(),
                                video.hud.route.as_deref().unwrap_or(""),
                                video.hud.loss.log(),
                                video.hud.probe_lines.join(" | ")
                            ),
                        );
                    }
                }
            }
            let input_due = hid_clock
                .deadline()
                .filter(|_| connected && visible && !menu.visible())
                .map(|due| epoch + due);
            let scale = pads.mode;
            let transform = pads.transform;
            let window = input_due
                .filter(|_| active && menu.can_lend_input() && connection.can_present())
                .map(|_| gameplay::Window {
                    features: connection.features().unwrap_or_default(),
                    frame: video
                        .display
                        .as_ref()
                        .map(|(_, size, _)| *size)
                        .unwrap_or_default(),
                    screen: screen(output),
                });
            lane.lend(lease, window);
            let progress = video
                .pump(
                    &connection,
                    &mut menu,
                    output,
                    scale,
                    transform,
                    input_due.filter(|_| skipped_input && window.is_none()),
                    window.is_some(),
                    last_frame,
                    lane,
                )
                .inspect_err(|e| menu.search_failure(e.as_ref()))?;
            let reclaimed = lane.claim();
            let sampled = reclaimed.report.count > 0;
            drop(reclaimed);
            if matches!(progress, Progress::Interrupted(_)) {
                if let Some(delay) = &mut video.delay {
                    delay.interrupt();
                }
                if let Some(queue) = &mut video.auto_queue {
                    queue.interrupt();
                }
            }
            // Drain passive measurements before the next input can stop the
            // recording. Never retire a slot just to obtain its timestamps.
            let passive = menu.passive_recording();
            let dashboard = menu.visible()
                && menu.overlay().page().dashboard()
                && menu.overlay().results.is_none()
                && !menu.drain_active();
            if !dashboard && video.hud.gpu_latest.is_some() {
                video.hud.reset_gpu_reading();
            }
            if passive || (dashboard && matches!(progress, Progress::Presented)) {
                if let Some((display, _, _)) = &video.display {
                    while let Some(row) = display.take_gpu_trace() {
                        video.hud.gpu_row(video.delay.as_mut(), dashboard, &row);
                        if passive {
                            menu.capture_gpu(row);
                        }
                    }
                }
            }
            if passive {
                if let Some(delay) = &video.delay {
                    menu.capture_delay_evidence(delay);
                }
            }
            match progress {
                Progress::Interrupted(FrameStop::Exit) => break Ok(End::Exit),
                Progress::Interrupted(FrameStop::Disconnect) => {
                    background = true;
                    break Ok(End::Refresh);
                }
                _ if !connection.can_present() => continue,
                Progress::Omitted => continue,
                Progress::Presented => {
                    last_frame = Instant::now();
                    #[cfg(feature = "switch-private-tests")]
                    if let (Some(run), Some(frame)) = (test.as_deref_mut(), video.retained.as_ref())
                    {
                        run.phase = "playback";
                        let (at, _) = video.player.last_display();
                        run.presented(
                            run.elapsed(),
                            frame
                                .decoded
                                .transport
                                .and_then(|unit| at.checked_sub(unit.submitted)),
                            frame.selected.checked_sub(frame.decoded.timing.decode_done),
                        );
                    }
                }
                Progress::InputDue(deadline) => {
                    if let Some(remaining) = deadline.checked_duration_since(Instant::now()) {
                        std::thread::sleep(remaining);
                    }
                }
                Progress::Waiting | Progress::Interrupted(FrameStop::Stale) => {
                    video.update_launch(now, true)?;
                    if last_frame.elapsed() > Duration::from_secs(15) {
                        match crate::lifecycle::poll() {
                            crate::lifecycle::Action::Exit => break Ok(End::Exit),
                            crate::lifecycle::Action::Disconnect => {
                                background = true;
                                break Ok(End::Refresh);
                            }
                            crate::lifecycle::Action::Continue if !connection.can_present() => {
                                continue
                            }
                            crate::lifecycle::Action::Continue => {
                                break Err("Video stopped arriving".into())
                            }
                        }
                    }
                    if sampled {
                        continue;
                    }
                    let budget = input_due.map_or(Duration::from_millis(2), |deadline| {
                        deadline
                            .saturating_duration_since(Instant::now())
                            .min(Duration::from_millis(4))
                    });
                    video.watch.mark(Step::Wait);
                    video.player.wait_for_video(budget);
                }
            }
        }
    };
    let outcome = {
        pads.watch_link(connection.silent());
        let (live, send) = connection.gameplay_port();
        gameplay::run(&mut pads, epoch, hz, !input_only, live, send, play)
    };
    // Release the borrow before teardown, even if a service read is stalled.
    video.release_steering();
    if let Some(release) = video.phase.as_mut().and_then(crate::phase::Feedback::reset) {
        crate::phase::publish(release);
    }
    drop(std::mem::take(&mut video.watch));
    drop(network);
    menu.cancel_transfer();
    system.pause();
    let deadline = Instant::now() + Duration::from_millis(32);
    while !pads.disconnect(|packet| connection.send(Command::Input(packet))) {
        if Instant::now() >= deadline || connection.finished() || connection.terminated().is_some()
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    let mut exiting = matches!(outcome, Ok(End::Exit));
    let stopped = connection.stop_with_pump(|| {
        if !exiting {
            exiting = !tick();
        }
    });
    #[cfg(feature = "switch-private-tests")]
    if let Some(run) = test
        .as_deref_mut()
        .filter(|_| outcome.is_err() || stopped.is_err())
    {
        if let Some((stage, code)) = connection.failed_stage.get() {
            run.phase = "stream_start";
            run.failure = format!("Moonlight stage {stage} ({code})");
        } else if let Some(code) = connection.terminated().filter(|c| *c != 0) {
            run.failure = format!("Stream ended ({code})");
        } else if connection.host_accepted() && !connected {
            run.phase = "stream_start";
        }
    }
    let changes: Vec<_> = menu.changes().collect();
    if let Some(settings) = &mut settings {
        settings.record(changes.into_iter(), menu.live());
    }
    let pointer_summary = menu.pointer_summary();
    let joined = menu.shutdown(|| {
        if !exiting {
            exiting = !tick();
        }
    });
    drop(video.display.take());
    drop(video.retained.take());
    video.player.shutdown_with_pump(|| {
        if !exiting {
            exiting = !tick();
        }
    });
    drop(pads);
    let saved = if let Some(settings) = settings.filter(|_| connected) {
        settings.save(ui.library_mut())
    } else {
        Ok(())
    };
    if let Some(log) = logging {
        if connected && log.enabled() {
            log.stream(Severity::Info, &pointer_summary);
        }
        if stopped.is_err() || outcome.is_err() {
            log.stream(Severity::Warning, "Stream interrupted");
        } else {
            log.stream(Severity::Info, "Stream disconnected");
        }
        log.flush();
    }
    // The renderer retains the complete mapping while the GPU still owns
    // a frame. Do not resume the text console or open another swapchain.
    let deadline = Instant::now() + Duration::from_secs(1);
    // A borrowed menu framebuffer has no GPU swapchain to retire and
    // intentionally keeps the console suspended.
    drop(video.launch_screen.take());
    while !input_only && !Renderer::recover_display() {
        if exiting || Instant::now() >= deadline || !tick() {
            // A display that cannot retire forces process exit. Keep its
            // mapping quarantined and still attempt the verified host quit.
            exiting = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(8));
    }
    let background = background || crate::app_lifecycle::wake_pending();
    if background && saved.is_err() {
        if let Some(log) = logging {
            log.stream(
                Severity::Warning,
                "Could not save live settings during sleep",
            );
            log.flush();
        }
    }
    let confirmed = !testing && !input_only && connection.host_accepted();
    if exiting {
        if crate::lifecycle::quit_on_exit(
            confirmed,
            background,
            matches!(outcome, Ok(End::Exit | End::Quit)),
        ) {
            let quit = host
                .after_stream_started(app)
                .and_then(|mut h| h.cancel_on_exit(app));
            if quit.is_err() {
                if let Some(log) = logging {
                    log.stream(
                        Severity::Warning,
                        "Host quit unavailable during application exit",
                    );
                }
            }
        }
        return Ok(End::Exit);
    }
    if outcome.is_err() || connected {
        stopped?;
    }
    joined?;
    // A suspend may arrive during teardown, after the original decision.
    // Let the browser revalidate the host only once all owners have retired.
    if background {
        saved?;
        return Ok(End::Refresh);
    }
    if matches!(outcome, Ok(End::Quit)) {
        if saved.is_err() {
            if let Some(log) = logging {
                log.stream(
                    Severity::Warning,
                    "Unable to save live settings before host quit",
                );
            }
        }
        return Ok(End::Quit);
    }
    saved?;
    #[cfg(feature = "switch-display-sweep")]
    if matches!(outcome, Ok(End::NextBank(_))) && !confirmed {
        return Ok(End::Refresh);
    }
    outcome
}
