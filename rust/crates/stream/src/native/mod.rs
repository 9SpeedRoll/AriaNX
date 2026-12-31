use super::*;
use std::{
    ffi::{c_void, CStr, CString},
    marker::PhantomData,
    panic::{catch_unwind, AssertUnwindSafe},
    ptr,
    rc::Rc,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
};

mod ffi;
mod startup;
pub use startup::{InterruptHandle, Startup};
#[cfg(all(test, not(target_os = "horizon")))]
mod tests;

struct Handlers {
    startup: Startup,
    terminated: AtomicBool,
    video: Box<dyn VideoRenderer>,
    audio: Box<dyn AudioRenderer>,
    event: Box<dyn Fn(Event) + Send + Sync>,
}

// Limelight uses process-global state and provides no per-callback context.
// Never hold the lock across user code, destructors or native calls.
static ACTIVE: Mutex<Option<Arc<Handlers>>> = Mutex::new(None);

fn dispatch<T>(fallback: T, call: impl FnOnce(&Handlers) -> T) -> T {
    match catch_unwind(AssertUnwindSafe(|| {
        let active = ACTIVE.lock().unwrap().clone();
        active.as_deref().map(call)
    })) {
        Ok(Some(result)) => result,
        Ok(None) => fallback,
        Err(payload) => {
            // Even a user-defined panic payload destructor can panic.
            if let Err(second) = catch_unwind(AssertUnwindSafe(|| drop(payload))) {
                std::mem::forget(second);
            }
            fallback
        }
    }
}

fn event(value: Event) {
    dispatch((), |h| (h.event)(value));
}

extern "C" fn starting(stage: i32) {
    dispatch((), |h| {
        h.startup.stage_started();
        (h.event)(Event::StageStarting(stage));
    });
}
extern "C" fn complete(stage: i32) {
    event(Event::StageComplete(stage));
}
extern "C" fn failed(stage: i32, code: i32) {
    event(Event::StageFailed { stage, code });
}
extern "C" fn started() {
    event(Event::Started);
}
extern "C" fn terminated(code: i32) {
    dispatch((), |h| {
        if !h.terminated.swap(true, Ordering::Relaxed) {
            (h.event)(Event::Terminated(code));
        }
    });
}
extern "C" fn status(value: i32) {
    event(Event::Status(value));
}
extern "C" fn hdr(value: bool) {
    event(Event::Hdr(value));
}
extern "C" fn rumble(controller: u16, low: u16, high: u16) {
    event(Event::Rumble {
        controller,
        low,
        high,
    });
}
extern "C" fn triggers(controller: u16, left: u16, right: u16) {
    event(Event::TriggerRumble {
        controller,
        left,
        right,
    });
}
extern "C" fn motion(controller: u16, kind: u8, hz: u16) {
    event(Event::MotionRate {
        controller,
        kind,
        hz,
    });
}

extern "C" fn setup(format: i32, width: i32, height: i32, fps: i32, _: *mut c_void, _: i32) -> i32 {
    dispatch(-1, |h| {
        h.video.setup(VideoFormat {
            format: format as u32,
            width,
            height,
            fps,
        })
    })
}
extern "C" fn video_start() {
    dispatch((), |h| h.video.start());
}
extern "C" fn video_stop() {
    dispatch((), |h| h.video.stop());
}
extern "C" fn video_cleanup() {
    dispatch((), |h| h.video.cleanup());
}

unsafe extern "C" fn submit(raw: *const ffi::Frame) -> i32 {
    dispatch(-1, |h| {
        // Limelight owns the chain and keeps it readable only for this call.
        let Some(f) = (unsafe { raw.as_ref() }) else {
            return -1;
        };
        let mut fragments = Vec::new();
        let mut remaining = f.length;
        let mut next = f.buffers;
        while let Some(entry) = unsafe { next.as_ref() } {
            if entry.length <= 0 || entry.length > remaining || entry.data.is_null() {
                return -1;
            }
            remaining -= entry.length;
            fragments.push(Fragment {
                kind: entry.kind,
                bytes: unsafe { std::slice::from_raw_parts(entry.data, entry.length as usize) },
            });
            next = entry.next;
        }
        if fragments.is_empty() || remaining != 0 {
            return -1;
        }
        match h.video.submit(DecodeUnit {
            number: f.number,
            idr: f.kind == 1,
            host_latency_tenths_ms: f.latency,
            receive_us: f.receive_us,
            enqueue_us: f.enqueue_us,
            presentation_us: f.presentation_us,
            rtp_timestamp: f.rtp,
            hdr: f.hdr != 0,
            color_space: f.color,
            fragments: &fragments,
        }) {
            DecodeResult::Ok => 0,
            DecodeResult::NeedIdr => -1,
        }
    })
}

unsafe extern "C" fn init(
    configuration: i32,
    opus: *const OpusConfig,
    _: *mut c_void,
    _: i32,
) -> i32 {
    // Copy the negotiated configuration before returning to Limelight.
    let Some(opus) = (unsafe { opus.as_ref() }) else {
        return -1;
    };
    dispatch(-1, |h| h.audio.init(configuration as u32, *opus))
}
extern "C" fn audio_start() {
    dispatch((), |h| h.audio.start());
}
extern "C" fn audio_stop() {
    dispatch((), |h| h.audio.stop());
}
extern "C" fn audio_cleanup() {
    dispatch((), |h| h.audio.cleanup());
}
unsafe extern "C" fn play(data: *const u8, len: i32) {
    // NULL, 0 is the documented signal for a lost packet.
    if len == 0 {
        dispatch((), |h| h.audio.play(None));
    } else if len > 0 && !data.is_null() {
        dispatch((), |h| {
            h.audio.play(Some(unsafe {
                std::slice::from_raw_parts(data, len as usize)
            }))
        });
    }
}

/// Append this query fragment to /launch and /resume.
pub fn launch_query() -> &'static str {
    // The pinned library returns a static ASCII string literal.
    unsafe { CStr::from_ptr(ffi::LiGetLaunchUrlQueryParameters()) }
        .to_str()
        .unwrap()
}

/// Exclusive owner of the process-wide connection. Keep it on the thread
/// that called connect. Drop or stop after receiving Event::Terminated.
#[must_use = "dropping the stream stops playback"]
pub struct Stream {
    api: &'static ffi::Api,
    _thread: PhantomData<Rc<()>>,
}

impl Stream {
    /// Blocks through RTSP negotiation. Forward events to the owner via a
    /// channel. Callbacks must not wait for the owner to finish shutdown.
    pub fn connect(
        server: ServerInfo<'_>,
        options: StreamOptions,
        video: impl VideoRenderer,
        audio: impl AudioRenderer,
        on_event: impl Fn(Event) + Send + Sync + 'static,
    ) -> Result<Self, Error> {
        Startup::new().connect(server, options, video, audio, on_event)
    }

    fn start(
        api: &'static ffi::Api,
        info: ServerInfo<'_>,
        mut options: StreamOptions,
        handlers: Handlers,
    ) -> Result<Self, Error> {
        options.validate()?;
        if info.address.is_empty() || info.app_version.is_empty() || info.codec_modes == 0 {
            return Err(Error::Invalid("server information"));
        }
        let string = |s: &str| CString::new(s).map_err(|_| Error::Invalid("embedded NUL"));
        let address = string(info.address)?;
        let app = string(info.app_version)?;
        let gfe = info.gfe_version.map(string).transpose()?;
        let url = info.session_url.map(string).transpose()?;
        let mut server = ffi::Server {
            address: address.as_ptr(),
            app_version: app.as_ptr(),
            gfe_version: gfe.as_ref().map_or(ptr::null(), |s| s.as_ptr()),
            session_url: url.as_ref().map_or(ptr::null(), |s| s.as_ptr()),
            codec_modes: info.codec_modes as i32,
        };
        let mut video = ffi::Video {
            setup,
            start: video_start,
            stop: video_stop,
            cleanup: video_cleanup,
            submit,
            capabilities: handlers.video.capabilities(),
        };
        if video.capabilities & 0x20 != 0 {
            return Err(Error::Invalid("pull renderer"));
        }
        let mut audio = ffi::Audio {
            init,
            start: audio_start,
            stop: audio_stop,
            cleanup: audio_cleanup,
            play,
            capabilities: handlers.audio.capabilities(),
        };
        let mut listener = ffi::Listener {
            starting,
            complete,
            failed,
            started,
            terminated,
            log: None,
            rumble,
            status,
            hdr,
            triggers,
            motion,
            led: None,
            adaptive: None,
        };
        let startup = handlers.startup.interrupt_handle();
        {
            let mut active = ACTIVE.lock().unwrap();
            if active.is_some() {
                return Err(Error::Busy);
            }
            handlers.startup.begin(api.interrupt)?;
            #[cfg(target_os = "horizon")]
            {
                unsafe extern "C" {
                    fn ArtemisRubylightSetup(video: bool, wireless: bool, auto_fec: bool);
                }
                let video = handlers.startup.rubylight;
                let (wireless, auto_fec) = video.unwrap_or_default();
                // SAFETY: only the exclusive stream owner can change negotiation
                // state. Every attempt overwrites it, even after a failed RTSP setup.
                unsafe { ArtemisRubylightSetup(video.is_some(), wireless, auto_fec) };
            }
            *active = Some(Arc::new(handlers));
        }
        // Connection.c copies the configuration/tables and duplicates address.
        // The remaining strings are consumed synchronously during the handshake.
        let result = unsafe {
            (api.start)(
                &mut server,
                &mut options,
                &mut listener,
                &mut video,
                &mut audio,
                ptr::null_mut(),
                0,
                ptr::null_mut(),
                0,
            )
        };
        if startup.finish() {
            // If cancellation won the race with a successful start, the
            // connection still needs to be stopped on this owner thread.
            if result == 0 {
                unsafe { (api.stop)() };
            }
            release();
            return Err(Error::Interrupted);
        }
        if result != 0 {
            // LiStartConnection has already called LiStopConnection on failure.
            release();
            return Err(Error::Start(result));
        }
        Ok(Self {
            api,
            _thread: PhantomData,
        })
    }

    /// Signal the native control worker without resetting the local video pipeline.
    #[cfg(target_os = "horizon")]
    pub fn request_keyframe(&self) {
        // SAFETY: the connection owner holds the live Stream until stop.
        unsafe { ffi::LiRequestIdrFrame() }
    }

    pub fn host_features(&self) -> u32 {
        unsafe { (self.api.features)() }
    }

    /// How long the host has been unheard. Queued input waits out a dropout
    /// and is all delivered afterwards.
    pub fn silence(&self) -> std::time::Duration {
        std::time::Duration::from_millis(unsafe { (self.api.silence)() }.into())
    }

    /// Queue UTF-8 text as bytes, including any embedded U+0000.
    pub fn send_text(&self, text: &str) -> Result<(), Error> {
        if text.is_empty() {
            return Ok(());
        }
        // C passes length on to allocatePacketHolder(int).
        let length = i32::try_from(text.len()).map_err(|_| Error::Invalid("text length"))?;
        input_result(unsafe { (self.api.text)(text.as_ptr().cast(), length as u32) })
    }

    /// Execute a zero-based index from the current host's advertised Apollo commands.
    pub fn send_server_command(&self, index: u8) -> Result<(), Error> {
        let send = self.api.command.ok_or(Error::Input(UNSUPPORTED))?;
        input_result(unsafe { send(index) })
    }

    /// Input is serialized with stop by the owning thread.
    pub fn send(&self, input: Input) -> Result<(), Error> {
        let code = unsafe {
            match input {
                Input::Controller(c) => {
                    controller_number(c.number)?;
                    (self.api.controller)(
                        c.number.into(),
                        c.active_mask as i16,
                        c.buttons as i32,
                        c.triggers[0],
                        c.triggers[1],
                        c.left[0],
                        c.left[1],
                        c.right[0],
                        c.right[1],
                    )
                }
                Input::ControllerArrival {
                    number,
                    active_mask,
                    kind,
                    buttons,
                    capabilities,
                } => {
                    controller_number(number)?;
                    if kind > 3 || active_mask & (1 << number) == 0 {
                        return Err(Error::Invalid("controller arrival"));
                    }
                    (self.api.arrival)(number, active_mask, kind, buttons, capabilities)
                }
                Input::ControllerBattery {
                    number,
                    state,
                    percent,
                } => {
                    controller_number(number)?;
                    if state > 5 || percent.is_some_and(|p| p > 100) {
                        return Err(Error::Invalid("battery"));
                    }
                    (self.api.battery)(number, state, percent.unwrap_or(255))
                }
                Input::ControllerMotion {
                    number,
                    kind,
                    axes: [x, y, z],
                } => {
                    controller_number(number)?;
                    if ![x, y, z].into_iter().all(f32::is_finite) {
                        return Err(Error::Invalid("motion"));
                    }
                    (self.api.motion)(number, kind as u8, x, y, z)
                }
                Input::ControllerTouch {
                    number,
                    pad,
                    phase,
                    pointer,
                    x,
                    y,
                    pressure,
                } => {
                    controller_number(number)?;
                    if pad > 1 || ![x, y, pressure].into_iter().all(normalized) {
                        return Err(Error::Invalid("touchpad"));
                    }
                    (self.api.pad_touch)(number, phase as u8, pad, pointer, x, y, pressure)
                }
                Input::Touch {
                    phase,
                    pointer,
                    contact: c,
                } => {
                    validate_contact(c)?;
                    (self.api.touch)(
                        phase as u8,
                        pointer,
                        c.x,
                        c.y,
                        c.pressure,
                        c.major,
                        c.minor,
                        c.rotation_degrees.unwrap_or(u16::MAX),
                    )
                }
                Input::Pen {
                    phase,
                    tool,
                    buttons,
                    contact: c,
                    tilt_degrees,
                } => {
                    validate_contact(c)?;
                    if tool > 2 || buttons > 7 || tilt_degrees.is_some_and(|t| t > 90) {
                        return Err(Error::Invalid("pen"));
                    }
                    (self.api.pen)(
                        phase as u8,
                        tool,
                        buttons,
                        c.x,
                        c.y,
                        c.pressure,
                        c.major,
                        c.minor,
                        c.rotation_degrees.unwrap_or(u16::MAX),
                        tilt_degrees.unwrap_or(255),
                    )
                }
                Input::MouseMove(x, y) => ffi::LiSendMouseMoveEvent(x, y),
                Input::MousePosition {
                    x,
                    y,
                    width,
                    height,
                } => {
                    if width <= 0
                        || height <= 0
                        || !(0..=width).contains(&x)
                        || !(0..=height).contains(&y)
                    {
                        return Err(Error::Invalid("mouse position"));
                    }
                    (self.api.position)(x, y, width, height)
                }
                Input::MouseMoveAsPosition {
                    dx,
                    dy,
                    width,
                    height,
                } => {
                    if width <= 0 || height <= 0 {
                        return Err(Error::Invalid("reference dimensions"));
                    }
                    (self.api.move_as_position)(dx, dy, width, height)
                }
                Input::MouseButton { button, pressed } => {
                    if !(1..=5).contains(&button) {
                        return Err(Error::Invalid("mouse button"));
                    }
                    ffi::LiSendMouseButtonEvent(if pressed { 7 } else { 8 }, button.into())
                }
                Input::Scroll(amount) => ffi::LiSendHighResScrollEvent(amount),
                Input::HorizontalScroll(amount) => (self.api.horizontal_scroll)(amount),
                Input::RawKey {
                    code,
                    pressed,
                    modifiers,
                }
                | Input::Key {
                    code,
                    pressed,
                    modifiers,
                } => (self.api.key)(
                    code as i16,
                    if pressed { 3 } else { 4 },
                    modifiers as _,
                    matches!(input, Input::RawKey { .. }) as _,
                ),
            }
        };
        input_result(code)
    }

    pub fn stop(self) {
        drop(self);
    }
}

fn controller_number(number: u8) -> Result<(), Error> {
    if number < 16 {
        Ok(())
    } else {
        Err(Error::Invalid("controller number"))
    }
}

fn normalized(value: f32) -> bool {
    (0.0..=1.0).contains(&value)
}

fn validate_contact(c: Contact) -> Result<(), Error> {
    if ![c.x, c.y, c.pressure, c.major, c.minor]
        .into_iter()
        .all(normalized)
        || c.rotation_degrees.is_some_and(|r| r > 360)
    {
        return Err(Error::Invalid("contact"));
    }
    Ok(())
}

fn input_result(code: i32) -> Result<(), Error> {
    if code == 0 {
        Ok(())
    } else {
        Err(Error::Input(code))
    }
}

fn release() {
    let previous = ACTIVE.lock().unwrap().take();
    drop(previous);
}

impl Drop for Stream {
    fn drop(&mut self) {
        // Keep handlers installed through renderer stop and cleanup callbacks.
        unsafe { (self.api.stop)() };
        release();
    }
}
