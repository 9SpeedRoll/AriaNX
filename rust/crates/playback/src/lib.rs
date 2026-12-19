//! Bounded handoff from streaming callbacks to an owner-thread video decoder.
#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;
#[cfg(feature = "stream")]
extern crate std;

use alloc::{
    collections::VecDeque,
    rc::Rc,
    sync::{Arc, Weak},
    vec::Vec,
};
use artemis_decoder::{Config, Format, MAX_PACKET_BYTES};
use core::marker::PhantomData;
use spin::Mutex;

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
    #[cfg(feature = "stream")]
    telemetry: telemetry::Telemetry,
    capacity: usize,
    pending: VecDeque<Packet>,
    config: Option<Config>,
    running: bool,
    copying: bool,
    need_idr: bool,
    generation: u64,
}

impl State {
    fn reset(&mut self) {
        #[cfg(feature = "stream")]
        self.telemetry.discard(self.pending.len());
        self.generation = self.generation.wrapping_add(1);
        self.pending.clear();
        self.copying = false;
        self.need_idr = true;
    }
}

/// Move this handle into Stream::connect. It never owns a native decoder.
pub struct Renderer(Weak<Mutex<State>>);

/// Create and drive this half on the thread that owns the decoder.
pub struct Receiver {
    state: Arc<Mutex<State>>,
    _owner: PhantomData<Rc<()>>,
}

/// Capacity is measured in complete compressed pictures. At most one additional
/// packet can be under decode when the queue is full.
pub fn channel(capacity: usize) -> Option<(Renderer, Receiver)> {
    if !(1..=16).contains(&capacity) {
        return None;
    }
    let state = Arc::new(Mutex::new(State {
        #[cfg(feature = "stream")]
        telemetry: telemetry::Telemetry::new(),
        capacity,
        pending: VecDeque::with_capacity(capacity),
        config: None,
        running: false,
        copying: false,
        need_idr: true,
        generation: 0,
    }));
    Some((
        Renderer(Arc::downgrade(&state)),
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
        let Some(state) = self.0.upgrade() else {
            return false;
        };
        let mut state = state.lock();
        state.reset();
        state.running = false;
        state.config = None;
        let Some(format) = u16::try_from(format).ok().and_then(Format::from_negotiated) else {
            return false;
        };
        if !(1..=65535).contains(&width)
            || !(2..=65535).contains(&height)
            || !(1..=1000).contains(&fps)
        {
            return false;
        }
        let mut config = Config::new(format, width as u32, height as u32);
        config.fps = fps as u32;
        config.queue_depth = state.capacity as u16;
        #[cfg(feature = "stream")]
        state.telemetry.configure(config.fps);
        state.config = Some(config);
        true
    }

    pub fn begin(&self) {
        if let Some(state) = self.0.upgrade() {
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
        let Some(state) = self.0.upgrade() else {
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
                state.reset();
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
        let mut bytes = Vec::new();
        for fragment in fragments {
            if fragment.len() >= MAX_PACKET_BYTES - bytes.len()
                || bytes.try_reserve(fragment.len()).is_err()
            {
                bytes.clear();
                break;
            }
            bytes.extend_from_slice(fragment);
        }
        let mut state = state.lock();
        if state.generation != generation {
            return false;
        }
        state.copying = false;
        if bytes.is_empty() || state.pending.len() == state.capacity {
            state.reset();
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
        true
    }

    pub fn halt(&self) {
        if let Some(state) = self.0.upgrade() {
            let mut state = state.lock();
            state.reset();
            state.running = false;
            state.config = None;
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
        state.reset();
        state.running = false;
        state.config = None;
    }
}

impl Receiver {
    pub fn pop(&mut self) -> Option<Packet> {
        self.state.lock().pending.pop_front()
    }

    pub fn is_current(&self, generation: u64) -> bool {
        self.state.lock().generation == generation
    }

    /// Ignore a failure from an old decoder after a concurrent reconfiguration.
    pub fn request_idr(&mut self, generation: u64) {
        self.invalidate(generation);
    }

    fn invalidate(&mut self, generation: u64) -> bool {
        let mut state = self.state.lock();
        if state.generation != generation {
            return false;
        }
        #[cfg(feature = "stream")]
        state.telemetry.failed();
        state.reset();
        true
    }
}
