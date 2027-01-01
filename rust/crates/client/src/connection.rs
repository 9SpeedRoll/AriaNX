//! Dedicated owner for Moonlight. Keep all calls, including stop, on this
//! thread. Gameplay borrows only a nonblocking queue endpoint.
use crate::{
    control::{Connected, Result, Transport},
    launch::Launch,
    pair::Cancellation,
};
use artemis_host::{App, ServerInfo};
use artemis_settings::Profile;
use artemis_stream::{
    AudioRenderer, DecodeResult, DecodeUnit, Error as StreamError, Event, Input, InterruptHandle,
    OpusConfig, Startup, TouchPhase, VideoFormat, VideoRenderer, UNSUPPORTED,
};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::thread::{Builder, JoinHandle};
use std::time::{Duration, Instant};

#[cfg(test)]
mod tests;

// Probes carry weak session references. A slow service call can span a
// disconnect without retaining the player or blocking display retirement.
#[cfg(all(target_os = "horizon", feature = "switch-media"))]
pub(crate) static DEVICES: Mutex<Option<artemis_playback::telemetry::DeviceSampler>> =
    Mutex::new(None);

/// Acknowledge media on an input-only session without starting any devices.
pub struct Discard;

impl VideoRenderer for Discard {
    fn setup(&self, _: VideoFormat) -> i32 {
        0
    }

    fn submit(&self, _: DecodeUnit<'_>) -> DecodeResult {
        DecodeResult::Ok
    }
}

impl AudioRenderer for Discard {
    fn init(&self, _: u32, _: OpusConfig) -> i32 {
        0
    }

    fn play(&self, _: Option<&[u8]>) {}
}

pub struct Request {
    /// None disables Rubylight extensions. USB and unconfirmed links never advertise Wi-Fi.
    #[cfg(all(target_os = "horizon", feature = "switch-media"))]
    pub video_wifi: Option<bool>,
    pub app: App,
    pub profile: Profile,
    pub encrypted: bool,
    pub screen: (i32, i32),
    pub controllers: usize,
}

pub enum Command {
    #[cfg(all(target_os = "horizon", feature = "switch-media"))]
    Telemetry(artemis_playback::telemetry::Probe),
    #[cfg(all(target_os = "horizon", feature = "switch-media"))]
    Keyframe(Instant),
    Input(Input),
    Text(String),
    Server(u8),
}

impl Command {
    fn release(&self) -> bool {
        use TouchPhase::{Cancel, CancelAll, HoverLeave, Up};
        match self {
            Self::Input(Input::Controller(c)) => {
                c.buttons == 0 && c.triggers == [0; 2] && c.left == [0; 2] && c.right == [0; 2]
            }
            Self::Input(
                Input::Key { pressed: false, .. }
                | Input::RawKey { pressed: false, .. }
                | Input::MouseButton { pressed: false, .. }
                | Input::Touch {
                    phase: Up | Cancel | CancelAll | HoverLeave,
                    ..
                }
                | Input::ControllerTouch {
                    phase: Up | Cancel | CancelAll | HoverLeave,
                    ..
                }
                | Input::Pen {
                    phase: Up | Cancel | CancelAll | HoverLeave,
                    ..
                },
            ) => true,
            _ => false,
        }
    }
}

// Leave space for disconnect even if the UI is already ahead of the owner.
// One FIFO preserves ordering between accepted presses and releases.
const CAPACITY: usize = 256;
const RELEASE_RESERVE: usize = 64;

#[derive(Default)]
struct QueueStats {
    pending: AtomicUsize,
    // Zero means no samples this interval. Count only queue dwell, excluding
    // native send time and any retries of the same accepted command.
    input_max_ns: AtomicU64,
}

impl QueueStats {
    fn observe(&self, dwell: Duration) {
        let ns = dwell.as_nanos().clamp(1, u64::MAX.into()) as u64;
        self.input_max_ns.fetch_max(ns, Ordering::Relaxed);
    }

    #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
    fn take_input_us(&self) -> Option<u64> {
        let ns = self.input_max_ns.swap(0, Ordering::Relaxed);
        (ns != 0).then_some(ns / 1000)
    }
}

struct Sender {
    tx: mpsc::SyncSender<(Command, Option<Instant>)>,
    stats: Arc<QueueStats>,
    measure_input: std::sync::atomic::AtomicBool,
}

struct Receiver {
    rx: mpsc::Receiver<(Command, Option<Instant>)>,
    stats: Arc<QueueStats>,
}

impl Sender {
    fn channel() -> (Self, Receiver) {
        let (tx, rx) = mpsc::sync_channel(CAPACITY + RELEASE_RESERVE);
        let stats = Arc::new(QueueStats::default());
        (
            Self {
                tx,
                stats: stats.clone(),
                measure_input: false.into(),
            },
            Receiver { rx, stats },
        )
    }

    fn offer(&self, command: Command) -> bool {
        let queued = self.stats.pending.fetch_add(1, Ordering::Relaxed);
        if queued < CAPACITY || command.release() {
            let stamp = (self.measure_input.load(Ordering::Relaxed)
                && matches!(command, Command::Input(_)))
            .then(Instant::now);
            if self.tx.try_send((command, stamp)).is_ok() {
                return true;
            }
        }
        self.stats.pending.fetch_sub(1, Ordering::Relaxed);
        false
    }
}

// LinkedBlockingQueue.h in moonlight-common-c 206c79c. Apollo server commands
// use the control channel directly and never return input queue status.
const INTERRUPTED: i32 = 1;
const FULL: i32 = 2;
const DRAIN: Duration = Duration::from_millis(32);
/// Input queued past this long without the host is too old to play back.
#[cfg(any(test, feature = "native-stream"))]
const SILENCE: Duration = Duration::from_secs(1);
/// How often the owner looks, with or without input to send.
const WATCH: Duration = Duration::from_millis(50);

impl Receiver {
    /// `watch` runs between commands, and while there are none.
    fn run(
        self,
        cancel: &Cancellation,
        mut watch: impl FnMut(),
        mut send: impl FnMut(&Command) -> std::result::Result<(), StreamError>,
    ) -> std::result::Result<(), StreamError> {
        let mut deadline = None;
        let mut watched = Instant::now();
        loop {
            let next = self.rx.recv_timeout(WATCH);
            if watched.elapsed() >= WATCH {
                watched = Instant::now();
                watch();
            }
            let (command, stamp) = match next {
                Ok(next) => next,
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            };
            self.stats.pending.fetch_sub(1, Ordering::Relaxed);
            if let Some(start) = stamp {
                self.stats.observe(start.elapsed());
            }
            loop {
                if cancel.cancelled() {
                    if !command.release() {
                        break;
                    }
                    // One deadline across the entire FIFO, even if every
                    // accepted release encounters a full native queue.
                    let now = Instant::now();
                    if now >= *deadline.get_or_insert(now + DRAIN) {
                        return Ok(());
                    }
                }
                match send(&command) {
                    Ok(()) | Err(StreamError::Input(UNSUPPORTED)) => break,
                    Err(StreamError::Input(INTERRUPTED)) if cancel.cancelled() => return Ok(()),
                    Err(StreamError::Input(FULL)) if !matches!(command, Command::Server(_)) => {
                        // Staged common-c rejects controller arrivals before
                        // either packet and caches only accepted states.
                        // Relative moves update the native accumulator/cursor before
                        // queueing. Vertical scroll can already have sent some ticks.
                        if matches!(
                            command,
                            Command::Input(
                                Input::MouseMove(..)
                                    | Input::MouseMoveAsPosition { .. }
                                    | Input::Scroll(_)
                            )
                        ) {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(1));
                        if watched.elapsed() >= WATCH {
                            watched = Instant::now();
                            watch();
                        }
                    }
                    Err(error) => return Err(error),
                }
            }
        }
        Ok(())
    }
}

const EVENT_CAPACITY: usize = 64;
// common-c has 16 controller slots. Each has two motor pairs and two sensors.
const FEEDBACK_SLOTS: usize = 16 * 4;

// Controller feedback describes the desired state. In particular, a stop
// must supersede any unconsumed start even when the event FIFO is full.
struct Feedback(Mutex<[Option<Event>; FEEDBACK_SLOTS]>);

impl Feedback {
    fn new() -> Self {
        Self(Mutex::new([None; FEEDBACK_SLOTS]))
    }

    fn report(&self, events: &mpsc::SyncSender<Event>, event: Event) {
        let (controller, index) = match event {
            Event::Rumble { controller, .. } => (controller, 0),
            Event::TriggerRumble { controller, .. } => (controller, 1),
            Event::MotionRate {
                controller,
                kind: 1,
                ..
            } => (controller, 2),
            Event::MotionRate {
                controller,
                kind: 2,
                ..
            } => (controller, 3),
            Event::MotionRate { .. } => return,
            _ => {
                let _ = events.try_send(event);
                return;
            }
        };
        let mut slots = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(slot) = slots.get_mut(usize::from(controller) * 4 + index) {
            *slot = Some(event);
        }
    }

    fn drain(&self) -> impl Iterator<Item = Event> + '_ {
        // Visit each slot at most once per frame. Never hold the lock while
        // the application handles an event, or discard unvisited slots.
        let mut remaining = 0..FEEDBACK_SLOTS;
        std::iter::from_fn(move || {
            let mut slots = self.0.lock().unwrap_or_else(|e| e.into_inner());
            remaining.find_map(|i| slots[i].take())
        })
    }
}

// The worker refreshes serverinfo after the browser created its copy.
// Publish the exact ordered commands and permissions with startup success.
#[derive(Debug)]
struct Ready {
    features: u32,
    server: ServerInfo,
}

pub struct Connection {
    status: Arc<AtomicI32>,
    cancel: Cancellation,
    interrupt: InterruptHandle,
    commands: Option<Sender>,
    events: mpsc::Receiver<Event>,
    feedback: Arc<Feedback>,
    accepted: Arc<AtomicBool>,
    ready: Arc<OnceLock<Ready>>,
    lost: Arc<OnceLock<i32>>,
    /// The host has not been heard from for a while.
    #[cfg_attr(not(target_os = "horizon"), allow(dead_code))]
    silent: Arc<AtomicBool>,
    #[cfg(all(target_os = "horizon", feature = "switch-media"))]
    pub(crate) failed_stage: Arc<OnceLock<(i32, i32)>>,
    owner: Option<JoinHandle<Result<()>>>,
}

impl Connection {
    /// The connected client holds its route for the entire RTSP session.
    pub fn start<T: Transport + Send + 'static>(
        mut client: Connected<T>,
        request: Request,
        video: impl VideoRenderer,
        audio: impl AudioRenderer,
    ) -> Result<Self> {
        let startup = Startup::new();
        let interrupt = startup.interrupt_handle();
        let cancel = Cancellation::default();
        let token = cancel.clone();
        let (tx, commands) = Sender::channel();
        let (report, events) = mpsc::sync_channel(EVENT_CAPACITY);
        let feedback = Arc::new(Feedback::new());
        let pending = feedback.clone();
        // These notifications cannot be lost even if the UI is behind.
        let accepted = Arc::new(AtomicBool::new(false));
        let launched = accepted.clone();
        let ready = Arc::new(OnceLock::new());
        let connected = ready.clone();
        let lost = Arc::new(OnceLock::new());
        let terminated = lost.clone();
        #[cfg(feature = "switch-usb-probe")]
        let usb_closed = lost.clone();
        #[cfg(all(target_os = "horizon", feature = "switch-media"))]
        let failed_stage = Arc::new(OnceLock::new());
        #[cfg(all(target_os = "horizon", feature = "switch-media"))]
        let failed = failed_stage.clone();
        let status = Arc::new(AtomicI32::new(-1));
        let silent = Arc::new(AtomicBool::new(false));
        let silence = silent.clone();
        let quality = status.clone();
        let owner = Builder::new().stack_size(2 * 1024 * 1024).spawn(move || {
            let launch = Launch {
                app: &request.app,
                profile: &request.profile,
                encrypted: request.encrypted,
                screen: request.screen,
                controllers: request.controllers,
            };
            // Both /launch and /resume can succeed before local route setup
            // fails. The running app ID alone cannot prove resume acceptance.
            #[cfg(all(target_os = "horizon", feature = "switch-media"))]
            let report_fec = request.video_wifi.is_some();
            #[cfg(not(all(target_os = "horizon", feature = "switch-media")))]
            let report_fec = false;
            let negotiated = client.negotiate_with(
                &launch,
                artemis_stream::launch_query(),
                &token,
                report_fec,
                || {
                    launched.store(true, Ordering::Release);
                },
            )?;
            // Use the same refreshed /serverinfo that authorized /launch or /resume.
            #[cfg(all(target_os = "horizon", feature = "switch-media"))]
            let startup = startup.with_rubylight(request.video_wifi, client.info().fec_control_v1);
            #[cfg(all(target_os = "horizon", feature = "switch-media"))]
            let (negotiated, _nbx_monitor) = {
                let mut negotiated = negotiated;
                let monitor = if client.route() == artemis_host::Route::Direct {
                    crate::nbx::attach(
                        client.stream_address(),
                        &mut negotiated.stream,
                        request.profile.adaptive_socket_buffer,
                    )
                } else {
                    None
                };
                let buffers = crate::nbx::BufferMode::start(
                    request.profile.adaptive_socket_buffer,
                    monitor.as_ref().is_some_and(|m| m.matched_at_setup),
                );
                (negotiated, (monitor, buffers))
            };
            // SETUP runs synchronously on this thread. Bind the prepared route
            // before connect so the stream always stops before the guard drops.
            #[cfg(any(feature = "switch-remote", feature = "switch-tailscale"))]
            let _ports = client.stream_ports()?;
            #[cfg(all(target_os = "horizon", feature = "switch-media"))]
            if let Ok(mut devices) = DEVICES.try_lock() {
                if devices.is_none() {
                    *devices = artemis_playback::telemetry::DeviceSampler::start(
                        artemis_playback::telemetry::capture_device,
                    )
                    .ok();
                }
            }
            let stream = startup.connect(
                client.stream_server(&negotiated.session),
                negotiated.stream,
                video,
                audio,
                move |event| {
                    #[cfg(all(target_os = "horizon", feature = "switch-media"))]
                    if let Event::StageFailed { stage, code } = event {
                        let _ = failed.set((stage, code));
                    }
                    if let Event::Terminated(code) = event {
                        let _ = terminated.set(code);
                    }
                    if let Event::Status(value) = event {
                        quality.store(value, Ordering::Relaxed);
                    }
                    pending.report(&report, event);
                },
            )?;
            let _ = connected.set(Ready {
                features: stream.host_features(),
                server: client.info().clone(),
            });
            #[cfg(all(target_os = "horizon", feature = "switch-media"))]
            crate::lifecycle::schedule_input();
            let watch = || {
                silence.store(stream.silence() >= SILENCE, Ordering::Relaxed);
                // Report cable loss through the normal host-ended path. No USB
                // I/O or additional polling on the display or input threads.
                #[cfg(feature = "switch-usb-probe")]
                if client.usb_detached() {
                    let _ = usb_closed.set(0);
                }
            };
            commands.run(&token, watch, |command| match command {
                Command::Input(input) => stream.send(*input),
                #[cfg(all(target_os = "horizon", feature = "switch-media"))]
                Command::Keyframe(queued) => {
                    // Never execute a stale request while draining the input FIFO.
                    if queued.elapsed() < Duration::from_millis(500) && !token.cancelled() {
                        stream.request_keyframe();
                    }
                    Ok(())
                }
                #[cfg(all(target_os = "horizon", feature = "switch-media"))]
                Command::Telemetry(probe) => {
                    if let Ok(slot) = DEVICES.try_lock() {
                        if let Some(devices) = slot.as_ref() {
                            devices.request(probe);
                        }
                    }
                    probe.clone().capture_network(&stream);
                    Ok(())
                }
                Command::Text(text) => stream.send_text(text),
                Command::Server(index) => {
                    if !client.info().can_send_commands()
                        || *index as usize >= client.info().server_commands.len()
                    {
                        return Err(StreamError::Invalid("server command permission or index"));
                    }
                    stream.send_server_command(*index)
                }
            })?;
            stream.stop();
            Ok(())
        })?;
        Ok(Self {
            status,
            cancel,
            interrupt,
            commands: Some(tx),
            events,
            feedback,
            accepted,
            ready,
            lost,
            silent,
            #[cfg(all(target_os = "horizon", feature = "switch-media"))]
            failed_stage,
            owner: Some(owner),
        })
    }

    #[cfg(all(target_os = "horizon", feature = "switch-media"))]
    pub(crate) fn stop_request(&self) -> impl Fn() + 'static {
        let cancel = self.cancel.clone();
        let interrupt = self.interrupt.clone();
        move || {
            cancel.cancel();
            interrupt.interrupt();
        }
    }

    /// RTSP may fail or be interrupted after host acceptance.
    pub fn host_accepted(&self) -> bool {
        self.accepted.load(Ordering::Acquire)
    }

    pub fn features(&self) -> Option<u32> {
        self.ready.get().map(|ready| ready.features)
    }

    /// Authenticated metadata from the launch or resume that reached RTSP
    /// startup. The worker uses this same snapshot to authorize commands.
    pub fn server_info(&self) -> Option<&ServerInfo> {
        self.ready.get().map(|ready| &ready.server)
    }

    pub fn status(&self) -> i32 {
        self.status.load(Ordering::Relaxed)
    }

    pub fn terminated(&self) -> Option<i32> {
        self.lost.get().copied()
    }

    pub fn finished(&self) -> bool {
        self.owner.as_ref().is_none_or(JoinHandle::is_finished)
    }

    /// The SETUP result remains available after disconnect. A termination
    /// callback can also precede the owner's return or a full UI event queue.
    pub fn can_present(&self) -> bool {
        self.features().is_some() && !self.finished() && self.terminated().is_none()
    }

    /// A graceful remote stop returns to the app list. A failed one should
    /// surface its code. Both veto a pending decoder restart, even after join.
    pub fn host_ended(&self) -> Result<bool> {
        match self.terminated() {
            None => Ok(false),
            Some(0) => Ok(true),
            Some(code) => Err(format!("Host ended the stream ({code})").into()),
        }
    }

    /// Controller events yield the latest state per motor pair or sensor.
    pub fn events(&self) -> impl Iterator<Item = Event> + '_ {
        self.events
            .try_iter()
            .take(EVENT_CAPACITY)
            .chain(self.feedback.drain())
    }

    #[cfg(all(target_os = "horizon", feature = "switch-media"))]
    pub(crate) fn measure_input(&self, enabled: bool) {
        if let Some(sender) = &self.commands {
            sender.measure_input.store(enabled, Ordering::Relaxed);
        }
    }

    #[cfg(all(target_os = "horizon", feature = "switch-media"))]
    pub(crate) fn take_input_dwell_us(&self) -> Option<u64> {
        self.commands.as_ref()?.stats.take_input_us()
    }

    // Borrow only the FIFO and the disconnect signal. The event receiver
    // stays on the UI thread and stop cannot drop the sender until join.
    #[cfg(all(target_os = "horizon", feature = "switch-media"))]
    pub(crate) fn gameplay_port(
        &self,
    ) -> (
        impl Fn() -> bool + Send + '_,
        impl Fn(Input) -> bool + Send + '_,
    ) {
        let lost = &self.lost;
        let tx = self.commands.as_ref();
        (
            move || lost.get().is_none(),
            move |packet| {
                lost.get().is_none() && tx.is_some_and(|tx| tx.offer(Command::Input(packet)))
            },
        )
    }

    /// Set while the host is unheard, so gameplay input stops queueing.
    #[cfg(all(target_os = "horizon", feature = "switch-media"))]
    pub(crate) fn silent(&self) -> Arc<AtomicBool> {
        self.silent.clone()
    }

    pub fn send(&self, command: Command) -> bool {
        self.features().is_some()
            && self.terminated().is_none()
            && self.commands.as_ref().is_some_and(|tx| tx.offer(command))
    }

    /// Drop the only sender. The owner gives releases one shared retry budget.
    /// Cancelling startup interrupts both the control plane and RTSP handshake.
    pub fn stop(&mut self) -> Result<()> {
        self.stop_with_pump(|| {})
    }

    /// Cancel startup or playback and service the application on the calling
    /// thread until the owner finishes. Keep pumping lightweight. Even on an
    /// applet exit request we must join before releasing session resources.
    pub fn stop_with_pump(&mut self, mut pump: impl FnMut()) -> Result<()> {
        self.cancel.cancel();
        self.interrupt.interrupt();
        self.commands.take();
        while !self.finished() {
            pump();
            std::thread::sleep(Duration::from_millis(4));
        }
        if let Some(owner) = self.owner.take() {
            owner
                .join()
                .map_err(|_| "Stream owner stopped unexpectedly")??;
        }
        Ok(())
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}
