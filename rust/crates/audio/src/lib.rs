//! Streaming audio. Own one renderer per session and call submit serially.
//! All sizes are frames per channel unless explicitly named bytes or samples.
//! Native decoders and devices are optional. See README.md for build flags.
#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]

extern crate alloc;
#[cfg(feature = "stream")]
extern crate std;
use alloc::{vec, vec::Vec};

#[cfg(all(switch, feature = "audren"))]
pub mod audren;
#[cfg(feature = "opus")]
pub mod opus;
#[cfg(any(feature = "sdl2", feature = "sdl3"))]
pub mod sdl;
#[cfg(feature = "stream")]
pub mod stream;

pub const RATE: usize = 48_000;
pub const AUDREN_FRAMES: usize = 600; // 5 * 240 i16 samples / 2 channels
pub const AUDREN_BUFFERS: usize = 5;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpusConfig {
    pub sample_rate: u32,
    pub samples_per_frame: usize,
    pub streams: u8,
    pub coupled_streams: u8,
    /// One index per output channel, in Moonlight order. 255 means silence.
    pub mapping: Vec<u8>,
}

impl OpusConfig {
    pub fn stereo(samples_per_frame: usize) -> Self {
        Self {
            sample_rate: RATE as u32,
            samples_per_frame,
            streams: 1,
            coupled_streams: 1,
            mapping: vec![0, 1],
        }
    }
    pub fn channels(&self) -> usize {
        self.mapping.len()
    }
    pub fn validate(&self) -> Result<()> {
        let coded = usize::from(self.streams) + usize::from(self.coupled_streams);
        if self.sample_rate != RATE as u32
            || !matches!(self.channels(), 2 | 6)
            || !(120..=5760).contains(&self.samples_per_frame)
            || !self.samples_per_frame.is_multiple_of(120)
            || self.streams == 0
            || self.coupled_streams > self.streams
            || coded > self.channels()
            || self
                .mapping
                .iter()
                .any(|&i| i != 255 && usize::from(i) >= coded)
        {
            return Err(Error::InvalidConfig);
        }
        Ok(())
    }
}

pub type Result<T> = core::result::Result<T, Error>;
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    InvalidConfig,
    InvalidFrame,
    Opus(i32),
    Device(&'static str),
    NeedsReset,
}
impl core::fmt::Display for Error {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::InvalidConfig => f.write_str("Invalid streaming audio configuration"),
            Self::InvalidFrame => f.write_str("Invalid decoded frame size"),
            Self::Opus(code) => write!(f, "Opus error {code}"),
            Self::Device(message) => f.write_str(message),
            Self::NeedsReset => f.write_str("Reset the audio renderer after a device failure"),
        }
    }
}
impl core::error::Error for Error {}

pub trait Decoder {
    fn config(&self) -> &OpusConfig;
    /// Decode into interleaved signed PCM. Empty input requests loss concealment.
    fn decode(&mut self, packet: &[u8], pcm: &mut [i16]) -> Result<usize>;
    fn reset(&mut self) -> Result<()>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Output {
    Sdl {
        channels: usize,
        overflow_bytes: usize,
    },
    Audren,
}

impl Output {
    pub fn sdl(channels: usize) -> Self {
        let overflow_bytes = if cfg!(switch) {
            24_000
        } else if cfg!(target_vendor = "apple") {
            48_000.max((RATE / 2).saturating_mul(channels))
        } else {
            16_000
        };
        Self::Sdl {
            channels,
            overflow_bytes,
        }
    }
    pub fn direct_submit(self) -> bool {
        matches!(self, Self::Sdl { .. }) && !cfg!(switch)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Write {
    Queued,
    Restarted,
    Busy,
}

pub trait Sink {
    fn output(&self) -> Output;
    fn queued_frames(&mut self) -> Result<usize>;
    /// Consume all samples or return Busy without consuming any.
    fn write(&mut self, pcm: &[i16]) -> Result<Write>;
    fn clear(&mut self) -> Result<()>;
    fn wait_frame(&mut self) -> Result<()> {
        Ok(())
    }
}

#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
pub struct Diagnostics {
    pub packets: u64,
    pub bytes: u64,
    pub missing: u64,
    pub gap_max_ms: u64,
    pub pending_max_ms: u32,
    pub queue_max_ms: usize,
    pub empty_checks: u64,
    pub waits: u64,
    pub drops: u64,
    pub restarts: u64,
    pub clears: u64,
    pub decode_errors: u64,
    pub driver_errors: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Accepted,
    Missing,
    Dropped,
}

pub struct Renderer<D, S> {
    decoder: D,
    sink: S,
    output: Output,
    channels: usize,
    pcm: Vec<i16>,
    partial: Vec<i16>,
    volume: u16,
    last_ms: Option<u64>,
    stats: Diagnostics,
    failed: bool,
    started: bool,
}

impl<D: Decoder, S: Sink> Renderer<D, S> {
    pub fn new(decoder: D, sink: S) -> Result<Self> {
        let config = decoder.config();
        config.validate()?;
        let channels = config.channels();
        let output = sink.output();
        if let Output::Sdl {
            channels: expected,
            overflow_bytes,
        } = output
        {
            if channels != expected || overflow_bytes == 0 {
                return Err(Error::InvalidConfig);
            }
        }
        let pcm = vec![0; channels * config.samples_per_frame];
        let partial = if output == Output::Audren {
            Vec::with_capacity(AUDREN_FRAMES * 2)
        } else {
            Vec::new()
        };
        Ok(Self {
            decoder,
            sink,
            output,
            channels,
            pcm,
            partial,
            volume: 100,
            last_ms: None,
            stats: Diagnostics::default(),
            failed: false,
            started: false,
        })
    }

    pub fn set_volume(&mut self, percent: u16) {
        self.volume = percent.min(500);
    }
    pub fn take_diagnostics(&mut self) -> Diagnostics {
        core::mem::take(&mut self.stats)
    }
    pub fn sink(&self) -> &S {
        &self.sink
    }

    /// now_ms is a monotonic callback timestamp. pending_ms is the upstream
    /// audio backlog, separate from the number of frames queued on the device.
    pub fn submit(&mut self, packet: &[u8], now_ms: u64, pending_ms: u32) -> Result<Outcome> {
        self.submit_inner(packet, now_ms, pending_ms, false)
    }

    fn submit_inner(
        &mut self,
        packet: &[u8],
        now_ms: u64,
        pending_ms: u32,
        conceal_loss: bool,
    ) -> Result<Outcome> {
        if self.failed {
            return Err(Error::NeedsReset);
        }
        let stats = &mut self.stats;
        if let Some(last) = self.last_ms.replace(now_ms) {
            stats.gap_max_ms = stats.gap_max_ms.max(now_ms.saturating_sub(last));
        }
        stats.pending_max_ms = stats.pending_max_ms.max(pending_ms);
        if packet.is_empty() {
            stats.missing += 1;
            if self.output == Output::Audren && !conceal_loss {
                return Ok(Outcome::Missing);
            }
        } else {
            stats.packets += 1;
            stats.bytes += packet.len() as u64;
        }
        let frames = match self.decoder.decode(packet, &mut self.pcm) {
            Ok(n) if n > 0 && n <= self.pcm.len() / self.channels => n,
            result => {
                stats.decode_errors += 1;
                return Err(result.err().unwrap_or(Error::InvalidFrame));
            }
        };
        // Decode late packets first so dropping playback preserves Opus state.
        if matches!(self.output, Output::Sdl { .. }) && pending_ms > 30 {
            stats.drops += 1;
            return Ok(Outcome::Dropped);
        }
        let mut samples = frames * self.channels;
        if self.output == Output::Audren && self.channels == 6 {
            downmix(&mut self.pcm[..samples]);
            samples = frames * 2;
        }
        for value in &mut self.pcm[..samples] {
            let amplified = i32::from(*value) * i32::from(self.volume) / 100;
            *value = amplified.clamp(i16::MIN as i32, i16::MAX as i32) as i16;
        }
        match self.enqueue(samples) {
            Err(e) => {
                self.failed = true;
                self.stats.driver_errors += 1;
                Err(e)
            }
            Ok(dropped) if dropped => {
                self.stats.drops += 1;
                Ok(Outcome::Dropped)
            }
            Ok(_) => Ok(Outcome::Accepted),
        }
    }

    fn enqueue(&mut self, samples: usize) -> Result<bool> {
        let queued = self
            .sink
            .queued_frames()?
            .saturating_add(self.partial.len() / 2);
        self.stats.queue_max_ms = self
            .stats
            .queue_max_ms
            .max(queued.saturating_mul(1000) / RATE);
        match self.output {
            Output::Sdl {
                channels,
                overflow_bytes,
            } => {
                if queued > overflow_bytes / (channels * 2) {
                    self.sink.clear()?;
                    self.stats.clears += 1;
                }
                Ok(self.sink.write(&self.pcm[..samples])? == Write::Busy)
            }
            Output::Audren => {
                if queued == 0 && self.started {
                    self.stats.empty_checks += 1;
                }
                if queued > RATE / 2 {
                    return Ok(true);
                }
                let mut remaining = &self.pcm[..samples];
                while !remaining.is_empty() {
                    let take = remaining.len().min(AUDREN_FRAMES * 2 - self.partial.len());
                    self.partial.extend_from_slice(&remaining[..take]);
                    remaining = &remaining[take..];
                    if self.partial.len() != AUDREN_FRAMES * 2 {
                        break;
                    }
                    let mut waits = 0;
                    loop {
                        match self.sink.write(&self.partial)? {
                            Write::Queued => break,
                            Write::Restarted => {
                                self.stats.restarts += 1;
                                break;
                            }
                            Write::Busy if waits < AUDREN_BUFFERS => {
                                self.sink.wait_frame()?;
                                self.stats.waits += 1;
                                waits += 1;
                            }
                            Write::Busy => {
                                self.partial.clear();
                                return Ok(true);
                            }
                        }
                    }
                    self.started = true;
                    self.partial.clear();
                }
                Ok(false)
            }
        }
    }

    /// Flush the device and discard decoder history and incomplete wave buffers.
    /// A failed reset leaves submission disabled until a reset succeeds.
    pub fn reset(&mut self) -> Result<()> {
        self.failed = true;
        self.started = false;
        self.partial.clear();
        self.last_ms = None;
        self.sink.clear()?;
        self.decoder.reset()?;
        self.failed = false;
        Ok(())
    }
}

// FL FR C LFE BL BR -> stereo. Match Audren's truncation and clipping
// before applying volume. Reading a complete frame first allows in-place mixing.
fn downmix(pcm: &mut [i16]) {
    const MIX: f32 = 7071.0 / 10000.0;
    for frame in 0..pcm.len() / 6 {
        let input = &pcm[frame * 6..][..6];
        let center = MIX * f32::from(input[2]);
        let left = f32::from(input[0]) + center + MIX * f32::from(input[4]);
        let right = f32::from(input[1]) + center + MIX * f32::from(input[5]);
        pcm[frame * 2] = left as i16;
        pcm[frame * 2 + 1] = right as i16;
    }
}
