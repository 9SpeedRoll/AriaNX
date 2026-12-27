//! Bounded handoff from streaming callbacks to an owner-thread video decoder.
#![no_std]
#![deny(unsafe_code)]

extern crate alloc;
#[cfg(feature = "stream")]
extern crate std;

use alloc::{
    collections::VecDeque,
    rc::Rc,
    sync::{Arc, Weak},
    vec::Vec,
};
use artemis_decoder::{Config, Format, Platform, MAX_PACKET_BYTES};
use core::marker::PhantomData;
#[cfg(not(feature = "stream"))]
use spin::Mutex;
// Cargo cannot make a dependency conditional on an absent feature.
#[cfg(feature = "stream")]
use spin as _;

// A higher-priority decoder or UI thread must yield to a preempted lock
// holder. The no_std packet-only build has no worker threads of its own.
#[cfg(feature = "stream")]
struct Mutex<T>(std::sync::Mutex<T>);

#[cfg(feature = "stream")]
impl<T> Mutex<T> {
    fn new(value: T) -> Self {
        Self(std::sync::Mutex::new(value))
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, T> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

#[cfg(target_os = "horizon")]
#[allow(unsafe_code)]
fn diag(args: core::fmt::Arguments<'_>) {
    use core::fmt::Write;
    struct Line {
        buf: [u8; 240],
        len: usize,
    }
    impl Write for Line {
        fn write_str(&mut self, s: &str) -> core::fmt::Result {
            let room = self.buf.len() - self.len;
            let take = room.min(s.len());
            self.buf[self.len..self.len + take].copy_from_slice(&s.as_bytes()[..take]);
            self.len += take;
            if take == s.len() {
                Ok(())
            } else {
                Err(core::fmt::Error)
            }
        }
    }
    extern "C" {
        fn art_diag(msg: *const u8, len: usize);
    }
    let mut line = Line {
        buf: [0; 240],
        len: 0,
    };
    let _ = core::fmt::write(&mut line, args);
    unsafe { art_diag(line.buf.as_ptr(), line.len) };
}

#[cfg(not(target_os = "horizon"))]
fn diag(_args: core::fmt::Arguments<'_>) {}

// Only render-trace builds format or send these. See rust/switch/README.md.
macro_rules! diag {
    ($($arg:tt)*) => {
        if option_env!("ARTEMIS_RENDER_TRACE") == Some("1") {
            crate::diag(format_args!($($arg)*))
        }
    };
}

#[cfg(feature = "ffmpeg")]
mod player;
#[cfg(feature = "stream")]
mod stream;
#[cfg(feature = "stream")]
pub mod telemetry;
#[cfg(feature = "ffmpeg")]
pub use player::*;
mod upload;
pub use upload::*;

/// A complete compressed access unit, independent of the callback's buffers.
pub struct Packet {
    pub config: Config,
    pub number: i32,
    pub idr: bool,
    pub presentation_us: u64,
    pub bytes: Vec<u8>,
    pub generation: u64,
}

struct State {
    #[cfg(all(feature = "stream", feature = "ffmpeg"))]
    wake: Option<std::sync::mpsc::SyncSender<()>>,
    #[cfg(all(
        feature = "stream",
        feature = "ffmpeg",
        any(windows, target_os = "linux")
    ))]
    packet_ready: Option<Arc<dyn Fn() + Send + Sync>>,
    #[cfg(feature = "stream")]
    telemetry: telemetry::Telemetry,
    capacity: usize,
    pending: VecDeque<Packet>,
    config: Option<Config>,
    running: bool,
    copying: bool,
    need_idr: bool,
    software_only: bool,
    generation: u64,
}

impl State {
    fn negotiated_codec(&self) -> Option<&'static str> {
        Some(match self.config.as_ref()?.format {
            Format::H264 => "H.264",
            Format::Hevc => "HEVC (H.265)",
            Format::HevcMain10 => "HEVC (H.265) 10-bit",
            Format::Av1 => "AV1",
            Format::Av1Main10 => "AV1 10-bit",
        })
    }

    fn stop(&mut self) {
        self.reset("stop");
        self.running = false;
        self.config = None;
        #[cfg(feature = "stream")]
        self.telemetry.stop();
    }

    fn reset(&mut self, reason: &str) {
        let old = self.generation;
        let pending = self.pending.len();
        let capacity = self.capacity;
        let copying = self.copying;
        let need_idr = self.need_idr;
        #[cfg(feature = "stream")]
        self.telemetry.discard(pending);
        self.generation = self.generation.wrapping_add(1);
        self.pending.clear();
        self.copying = false;
        self.need_idr = true;
        diag!(
            "gen reset reason={} gen={}->{} pending={}/{} copying={} need_idr={}",
            reason,
            old,
            self.generation,
            pending,
            capacity,
            copying,
            need_idr
        );
    }
}

/// Move this handle into Stream::connect. It never owns a native decoder.
pub struct Renderer {
    state: Weak<Mutex<State>>,
    switch_depth: Option<u16>,
    #[cfg(feature = "stream")]
    slice_threads: bool,
}

/// Create and drive this half on the thread that owns the decoder.
pub struct Receiver {
    state: Arc<Mutex<State>>,
    _owner: PhantomData<Rc<()>>,
}

const MAX_CAPACITY: usize = 16;

/// Admit the same burst that the callback-thread C++ decoder could pass
/// to AVFrameQueue between draws. The worker wakes on the first packet.
/// Keep the profile depth separate so spare slots do not delay playout.
#[cfg(feature = "stream")]
pub fn switch_channel(depth: usize) -> Option<(Renderer, Receiver)> {
    if !(1..=MAX_CAPACITY).contains(&depth) {
        return None;
    }
    let capacity = artemis_video::pacing::burst_capacity(depth).min(MAX_CAPACITY);
    let (mut renderer, receiver) = channel(capacity)?;
    renderer.switch_depth = Some(depth as u16);
    Some((renderer, receiver))
}

/// Capacity is measured in complete compressed pictures. At most one additional
/// packet can be under decode when the queue is full.
pub fn channel(capacity: usize) -> Option<(Renderer, Receiver)> {
    if !(1..=MAX_CAPACITY).contains(&capacity) {
        return None;
    }
    let state = Arc::new(Mutex::new(State {
        #[cfg(all(feature = "stream", feature = "ffmpeg"))]
        wake: None,
        #[cfg(all(
            feature = "stream",
            feature = "ffmpeg",
            any(windows, target_os = "linux")
        ))]
        packet_ready: None,
        #[cfg(feature = "stream")]
        telemetry: telemetry::Telemetry::new(),
        capacity,
        pending: VecDeque::with_capacity(capacity),
        config: None,
        running: false,
        copying: false,
        need_idr: true,
        software_only: false,
        generation: 0,
    }));
    Some((
        Renderer {
            state: Arc::downgrade(&state),
            switch_depth: None,
            #[cfg(feature = "stream")]
            slice_threads: false,
        },
        Receiver {
            state,
            _owner: PhantomData,
        },
    ))
}

impl Renderer {
    /// Accept one negotiated VIDEO_FORMAT value. Opening FFmpeg is deferred to
    /// the owner, so native failures are reported by Player::pump.
    pub fn configure(&self, format: u32, width: i32, height: i32, fps: i32) -> bool {
        self.configure_for(Platform::current(), format, width, height, fps)
    }

    fn configure_for(
        &self,
        platform: Platform,
        format: u32,
        width: i32,
        height: i32,
        fps: i32,
    ) -> bool {
        let Some(state) = self.state.upgrade() else {
            return false;
        };
        let mut state = state.lock();
        state.stop();
        let Some(format) = u16::try_from(format).ok().and_then(Format::from_negotiated) else {
            return false;
        };
        // An unknown redraw rate must not drive NVDEC's 10 Hz DFS fallback.
        let fps = if platform == Platform::Switch && fps == 0 {
            60
        } else {
            fps
        };
        if !(1..=65535).contains(&width)
            || !(2..=65535).contains(&height)
            || !platform.supports_dimensions(width as u32, height as u32)
            || !(1..=1000).contains(&fps)
        {
            return false;
        }
        let mut config = Config::new(format, width as u32, height as u32);
        config.fps = fps as u32;
        config.queue_depth = self.switch_depth.unwrap_or(state.capacity as u16);
        #[cfg(feature = "stream")]
        state.telemetry.configure(config.fps);
        // A fresh Switch setup can open NVTEGRA again. Packet loss and
        // IDR resets within the same setup must keep a software fallback.
        if platform == Platform::Switch {
            state.software_only = false;
        }
        state.config = Some(config);
        true
    }

    pub fn begin(&self) {
        if let Some(state) = self.state.upgrade() {
            let mut state = state.lock();
            state.running = state.config.is_some();
        }
    }

    /// Copy fragments in wire order outside the queue lock. False requests a
    /// fresh IDR. Do not splice a packet across a concurrent stop or reset.
    pub fn enqueue<'a>(
        &self,
        number: i32,
        idr: bool,
        presentation_us: u64,
        fragments: impl Iterator<Item = &'a [u8]>,
    ) -> bool {
        self.enqueue_unit(
            number,
            idr,
            presentation_us,
            fragments,
            #[cfg(feature = "stream")]
            None,
        )
    }

    fn enqueue_unit<'a>(
        &self,
        number: i32,
        idr: bool,
        presentation_us: u64,
        fragments: impl Iterator<Item = &'a [u8]>,
        #[cfg(feature = "stream")] mut metadata: Option<telemetry::Transport>,
    ) -> bool {
        let Some(state) = self.state.upgrade() else {
            return false;
        };
        let (generation, config) = {
            let mut state = state.lock();
            #[cfg(feature = "stream")]
            if state.running {
                if let Some(unit) = metadata.as_mut() {
                    state.telemetry.received(unit);
                }
            }
            // Two overlapping copies could complete in reverse decode order.
            // Abandon the old chain instead of queuing an out-of-order delta.
            if state.copying {
                state.reset("overlap");
            }
            if !state.running || (state.need_idr && !idr) {
                return false;
            }
            let Some(config) = state.config else {
                return false;
            };
            state.copying = true;
            (state.generation, config)
        };
        // The native callback already counted its fragments. Avoid geometric
        // capacity growth on large Switch pictures, including high-bitrate IDRs.
        #[cfg(feature = "stream")]
        let expected = metadata
            .filter(|_| self.switch_depth.is_some())
            .map_or(0, |unit| unit.bytes);
        #[cfg(not(feature = "stream"))]
        let expected = 0;
        let mut bytes = Vec::new();
        if expected < MAX_PACKET_BYTES as u64 && bytes.try_reserve_exact(expected as usize).is_ok()
        {
            for fragment in fragments {
                if fragment.len() >= MAX_PACKET_BYTES - bytes.len()
                    || bytes.try_reserve(fragment.len()).is_err()
                {
                    bytes.clear();
                    break;
                }
                bytes.extend_from_slice(fragment);
            }
        }
        let mut state = state.lock();
        if state.generation != generation {
            return false;
        }
        state.copying = false;
        if bytes.is_empty() || state.pending.len() == state.capacity {
            diag!(
                "enqueue reset number={} idr={} bytes={} expected={} pending={}/{} need_idr={} gen={}",
                number,
                idr,
                bytes.len(),
                expected,
                state.pending.len(),
                state.capacity,
                state.need_idr,
                state.generation
            );
            state.reset(if bytes.is_empty() {
                "empty_bytes"
            } else {
                "queue_full"
            });
            if bytes.is_empty() || !idr {
                return false;
            }
        }
        state.need_idr = false;
        #[cfg(feature = "stream")]
        {
            let unit = metadata.unwrap_or_else(|| {
                let mut unit = telemetry::Transport {
                    number,
                    presentation_us,
                    bytes: bytes.len() as u64,
                    ..Default::default()
                };
                state.telemetry.received(&mut unit);
                unit
            });
            state.telemetry.accept(unit);
        }
        let generation = state.generation;
        state.pending.push_back(Packet {
            config,
            number,
            idr,
            presentation_us,
            bytes,
            generation,
        });
        #[cfg(all(feature = "stream", feature = "ffmpeg"))]
        if let Some(wake) = state.wake.clone() {
            drop(state);
            // Coalesce wakeups, never the packets themselves.
            let _ = wake.try_send(());
        } else {
            #[cfg(any(windows, target_os = "linux"))]
            if state.pending.len() == 1 {
                if let Some(notify) = state.packet_ready.clone() {
                    drop(state);
                    notify();
                }
            }
        }
        true
    }

    pub fn halt(&self) {
        if let Some(state) = self.state.upgrade() {
            let mut state = state.lock();
            state.stop();
        }
    }
}

impl Drop for Renderer {
    fn drop(&mut self) {
        self.halt();
    }
}

impl Drop for Receiver {
    fn drop(&mut self) {
        // An in-progress copy can temporarily hold the last other Arc.
        let mut state = self.state.lock();
        state.stop();
    }
}

impl Receiver {
    pub fn pop(&mut self) -> Option<Packet> {
        self.state.lock().pending.pop_front()
    }

    /// The active stream setup, independent of the requested profile.
    pub fn negotiated_codec(&self) -> Option<&'static str> {
        self.state.lock().negotiated_codec()
    }

    pub fn is_current(&self, generation: u64) -> bool {
        self.state.lock().generation == generation
    }

    /// Snapshot fallback state only for the packet being opened. A stop or
    /// reconfiguration may have invalidated it since pop().
    #[cfg(any(test, feature = "ffmpeg"))]
    fn hardware_for(&self, generation: u64, requested: bool) -> Option<bool> {
        let state = self.state.lock();
        (state.generation == generation).then_some(requested && !state.software_only)
    }

    /// Ignore a failure from an old decoder after a concurrent reconfiguration.
    pub fn request_idr(&mut self, generation: u64) {
        self.invalidate(generation, false);
    }

    fn invalidate(&mut self, generation: u64, software_fallback: bool) -> bool {
        let mut state = self.state.lock();
        if state.generation != generation {
            return false;
        }
        diag!(
            "invalidate gen={} pending={}/{} fail={} software_only={}",
            state.generation,
            state.pending.len(),
            state.capacity,
            software_fallback,
            state.software_only
        );
        #[cfg(feature = "stream")]
        if software_fallback {
            state.telemetry.failed();
        }
        state.software_only |= software_fallback;
        state.reset(if software_fallback {
            "fail"
        } else {
            "request_idr"
        });
        true
    }
}

#[cfg(test)]
mod switch_tests {
    use super::*;

    fn idr(tx: &Renderer, rx: &mut Receiver) -> Packet {
        tx.begin();
        assert!(tx.enqueue(1, true, 0, [b"key".as_slice()].into_iter()));
        rx.pop().unwrap()
    }

    #[test]
    fn codec_follows_stream_setup_and_clears_on_stop() {
        let (tx, rx) = channel(2).unwrap();
        assert_eq!(rx.negotiated_codec(), None);
        for (format, expected) in [
            (1, "H.264"),
            (0x100, "HEVC (H.265)"),
            (0x200, "HEVC (H.265) 10-bit"),
            (0x1000, "AV1"),
            (0x2000, "AV1 10-bit"),
        ] {
            assert!(tx.configure_for(Platform::Switch, format, 1280, 720, 60));
            assert_eq!(rx.negotiated_codec(), Some(expected));
        }
        tx.halt();
        assert_eq!(rx.negotiated_codec(), None);
    }

    #[test]
    fn switch_limits_apply_before_decoding_and_unknown_fps_uses_sixty() {
        let (tx, mut rx) = channel(2).unwrap();
        for (fps, expected) in [(0, 60), (30, 30), (40, 40), (90, 90), (120, 120)] {
            assert!(tx.configure_for(Platform::Switch, 0x100, 3840, 2160, fps));
            assert_eq!(idr(&tx, &mut rx).config.fps, expected);
        }
        for (width, height, fps) in [(4097, 720, 60), (720, 4097, 60), (1280, 720, -1)] {
            assert!(tx.configure_for(Platform::Switch, 1, 4096, 2160, 60));
            let old = idr(&tx, &mut rx);
            assert!(!tx.configure_for(Platform::Switch, 1, width, height, fps));
            assert!(!rx.is_current(old.generation));
            tx.begin();
            assert!(!tx.enqueue(2, true, 0, [b"late".as_slice()].into_iter()));
        }
    }

    #[test]
    fn nvtegra_fallback_lasts_through_idr_resets_but_not_a_new_setup() {
        let (tx, mut rx) = channel(1).unwrap();
        let setup = || tx.configure_for(Platform::Switch, 1, 1280, 720, 60);
        assert!(setup());
        let failed = idr(&tx, &mut rx);
        assert!(rx.invalidate(failed.generation, true));
        assert!(!tx.enqueue(2, false, 0, [b"delta".as_slice()].into_iter()));
        let retry = idr(&tx, &mut rx);
        assert_eq!(rx.hardware_for(failed.generation, true), None);
        assert_eq!(rx.hardware_for(retry.generation, true), Some(false));
        rx.request_idr(retry.generation);
        let old = idr(&tx, &mut rx);
        assert_eq!(rx.hardware_for(old.generation, true), Some(false));
        tx.halt();
        assert!(setup());
        let fresh = idr(&tx, &mut rx);
        assert!(!rx.invalidate(old.generation, true));
        assert_eq!(rx.hardware_for(old.generation, true), None);
        assert_eq!(rx.hardware_for(fresh.generation, true), Some(true));
        assert_eq!(rx.hardware_for(fresh.generation, false), Some(false));
        rx.request_idr(fresh.generation);
        let resync = idr(&tx, &mut rx);
        assert_eq!(rx.hardware_for(resync.generation, true), Some(true));
    }
}
