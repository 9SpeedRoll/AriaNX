use crate::{Packet, Receiver};
#[cfg(feature = "stream")]
pub(crate) mod worker;
use alloc::vec::Vec;
pub use artemis_decoder::Nv12Frame;
use artemis_decoder::{
    ffmpeg::{D3d11Device, Decoder, Error, Frame},
    Backend, Config,
};

#[derive(Clone, Copy, Debug)]
pub struct Options {
    pub hardware: bool,
    pub threads: i32,
    pub low_delay: bool,
    pub force_full: bool,
    /// Keep the Switch HEVC decoder at its opening clock.
    pub full_clock: bool,
    /// Direct3D 11 device that draws the video, when it can also decode it.
    pub device: Option<D3d11Device>,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            hardware: false,
            threads: 4,
            low_delay: true,
            force_full: false,
            full_clock: false,
            device: None,
        }
    }
}

/// A CPU-owned upload. No borrowed FFmpeg planes or decoder surfaces escape.
pub struct Picture {
    pub generation: u64,
    pub presentation_us: Option<u64>,
    pub image: Nv12Frame,
}

impl Picture {
    fn pack(frames: Vec<Frame>, generation: u64, force_full: bool) -> Result<Vec<Self>, Error> {
        frames
            .into_iter()
            .map(|frame| {
                Ok(Self {
                    generation,
                    presentation_us: frame.pts().and_then(|pts| pts.try_into().ok()),
                    image: frame.to_nv12(force_full)?,
                })
            })
            .collect()
    }
}

struct ActiveDecoder {
    decoder: Decoder,
    config: Config,
    generation: u64,
}

/// Poll on the owner thread. No callback waits for decoder creation, frame
/// download, rendering, or native teardown.
pub struct Player {
    #[cfg(feature = "stream")]
    pub(crate) worker: Option<worker::Worker>,
    #[cfg(feature = "stream")]
    pub(crate) displayed: Option<(u64, Backend)>,
    pub(crate) receiver: Receiver,
    #[cfg(feature = "stream")]
    pub(crate) owner: crate::telemetry::owner::Owner,
    options: Options,
    active: Option<ActiveDecoder>,
    #[cfg(test)]
    decoder_open_attempts: usize,
    failed: bool,
}

impl Player {
    pub fn new(receiver: Receiver, options: Options) -> Self {
        Self {
            #[cfg(feature = "stream")]
            worker: None,
            #[cfg(feature = "stream")]
            displayed: None,
            #[cfg(feature = "stream")]
            owner: crate::telemetry::owner::Owner::new(&receiver),
            receiver,
            options,
            active: None,
            #[cfg(test)]
            decoder_open_attempts: 0,
            failed: false,
        }
    }

    pub fn negotiated_codec(&self) -> Option<&'static str> {
        self.receiver.negotiated_codec()
    }

    pub fn backend(&self) -> Option<Backend> {
        #[cfg(feature = "stream")]
        if let Some((generation, backend)) = self.displayed {
            return self.receiver.is_current(generation).then_some(backend);
        }
        self.active.as_ref().map(|active| active.decoder.backend())
    }

    pub fn is_current(&self, picture: &Picture) -> bool {
        self.receiver.is_current(picture.generation)
    }

    /// Whether the active decoder still belongs to the current stream. Check
    /// before presenting a raw batch, before calling pump or finish again.
    pub fn is_live(&self) -> bool {
        #[cfg(feature = "stream")]
        if let Some((generation, _)) = self.displayed {
            return self.receiver.is_current(generation);
        }
        !self.failed
            && self
                .active
                .as_ref()
                .is_some_and(|active| self.receiver.is_current(active.generation))
    }

    /// A failed Player is terminal. Reconnecting requires a new Player.
    pub(crate) fn decoder_failed(&self) -> bool {
        self.failed
    }

    #[cfg(feature = "stream")]
    pub(crate) fn worker_failed(&mut self) {
        self.failed = true;
        self.owner.clear();
    }

    /// Request a fresh IDR without replacing the open decoder.
    pub fn request_idr(&mut self) {
        if self.failed {
            return;
        }
        if let Some(generation) = self.current_generation() {
            self.receiver.invalidate(generation, false);
            #[cfg(feature = "stream")]
            self.owner.clear();
        }
    }

    fn current_generation(&self) -> Option<u64> {
        #[cfg(feature = "stream")]
        if let Some((generation, _)) = self.displayed {
            if self.receiver.is_current(generation) {
                return Some(generation);
            }
        }
        self.active
            .as_ref()
            .filter(|active| self.receiver.is_current(active.generation))
            .map(|active| active.generation)
    }

    /// Call if a direct frame also fails CPU download. Stop this Player; only
    /// a new Player, created for an explicit reconnect, may decode again.
    pub fn recover(&mut self) {
        if let Some(generation) = self.current_generation() {
            self.fail(generation);
        }
    }

    fn fail(&mut self, generation: u64) -> bool {
        // Opening can fail before there is an active decoder.
        let current = self.receiver.invalidate(generation, true);
        #[cfg(feature = "stream")]
        self.owner.clear();
        if current {
            self.failed = true;
        }
        current
    }

    /// Process at most one unit. None indicates an idle queue. A consumed
    /// packet can yield zero pictures while the codec buffers reference frames.
    pub fn pump(&mut self) -> Result<Option<Vec<Picture>>, Error> {
        let force_full = self.options.force_full;
        self.pump_with(|frames, generation| Picture::pack(frames, generation, force_full))
    }

    /// Decode one packet without downloading or packing its surfaces. Frames
    /// remain on this thread. The renderer must retain a reference through GPU
    /// completion if it reads the surface asynchronously.
    pub fn pump_frames(&mut self) -> Result<Option<Vec<Frame>>, Error> {
        self.pump_with(|frames, _| Ok(frames))
    }

    fn pump_with<T>(
        &mut self,
        output: impl FnOnce(Vec<Frame>, u64) -> Result<Vec<T>, Error>,
    ) -> Result<Option<Vec<T>>, Error> {
        #[cfg(feature = "stream")]
        if self.worker.is_some() {
            return Err(Error::InvalidConfig);
        }
        if self.failed {
            return Err(Error::DecoderUnavailable);
        }
        let Some(packet) = self.receiver.pop() else {
            #[cfg(feature = "stream")]
            self.owner.batch.clear();
            if !self.is_live() {
                #[cfg(feature = "stream")]
                self.owner.clear();
            }
            return Ok(None);
        };
        self.decode_packet(packet, output).map(Some)
    }

    fn decode_packet<T>(
        &mut self,
        packet: Packet,
        output: impl FnOnce(Vec<Frame>, u64) -> Result<Vec<T>, Error>,
    ) -> Result<Vec<T>, Error> {
        if self.failed {
            return Err(Error::DecoderUnavailable);
        }
        let generation = packet.generation;
        #[cfg(feature = "stream")]
        let start = {
            let start = self.owner.begin(generation, packet.config);
            // Publish the actual input ID under the existing generation check.
            // The worker's early-prepare hint can already have been consumed.
            let mut state = self.receiver.state.lock();
            if state.generation != generation {
                drop(state);
                self.owner.clear();
                return Ok(Vec::new());
            }
            state.telemetry.decoding = Some((packet.number, start));
            start
        };
        #[cfg(not(feature = "stream"))]
        if !self.receiver.is_current(generation) {
            return Ok(Vec::new());
        }
        let result = self.decode(packet).and_then(|frames| {
            #[cfg(feature = "stream")]
            self.owner
                .decoded(&self.receiver, generation, start, &frames);
            output(frames, generation)
        });
        self.complete(generation, result)
    }

    fn decode(&mut self, packet: Packet) -> Result<Vec<Frame>, Error> {
        if self.active.is_none() {
            let config = packet.config;
            let mut open_config = config;
            let Some(hardware) = self
                .receiver
                .hardware_for(packet.generation, self.options.hardware)
            else {
                return Ok(Vec::new());
            };
            open_config.hardware = hardware;
            open_config.threads = self.options.threads;
            open_config.low_delay = self.options.low_delay;
            open_config.full_clock = self.options.full_clock;
            diag!(
                "decoder open gen={} hw={} threads={} low_delay={}",
                packet.generation,
                hardware,
                self.options.threads,
                self.options.low_delay
            );
            #[cfg(test)]
            {
                self.decoder_open_attempts += 1;
            }
            self.active = Some(ActiveDecoder {
                decoder: Decoder::open_shared(open_config, self.options.device)?,
                config,
                generation: packet.generation,
            });
        }
        let active = self.active.as_mut().expect("decoder just opened");
        if !same_stream(&active.config, &packet.config) {
            diag!(
                "decoder config changed gen={}->{}; reconnect required",
                active.generation,
                packet.generation
            );
            return Err(Error::InvalidConfig);
        }
        if active.generation != packet.generation {
            diag!(
                "decoder flush gen={}->{}",
                active.generation,
                packet.generation
            );
            active.decoder.reset();
            active.generation = packet.generation;
        }
        active
            .decoder
            .submit(&packet.bytes, packet.presentation_us.try_into().ok())
    }

    fn complete<T>(
        &mut self,
        generation: u64,
        result: Result<Vec<T>, Error>,
    ) -> Result<Vec<T>, Error> {
        match result {
            Ok(batch) if self.receiver.is_current(generation) => Ok(batch),
            Err(error) if self.fail(generation) => Err(error),
            // A concurrent stop or reset supersedes both frames and errors.
            // Keep the decoder: only a new Player may open another one.
            _ => {
                #[cfg(feature = "stream")]
                self.owner.clear();
                Ok(Vec::new())
            }
        }
    }

    /// Drain delayed pictures at end of input after pump returns None. A live
    /// stream stop instead invalidates everything, including delayed pictures.
    pub fn finish(&mut self) -> Result<Vec<Picture>, Error> {
        if self.failed {
            return Err(Error::DecoderUnavailable);
        }
        let Some(active) = &mut self.active else {
            return Ok(Vec::new());
        };
        let generation = active.generation;
        {
            let mut state = self.receiver.state.lock();
            if generation != state.generation {
                drop(state);
                #[cfg(feature = "stream")]
                self.owner.clear();
                return Ok(Vec::new());
            }
            if !state.pending.is_empty() || state.copying {
                return Err(Error::InvalidPacket);
            }
            state.need_idr = true;
        }
        #[cfg(feature = "stream")]
        let start = self.owner.begin_drain();
        let frames = active.decoder.finish().and_then(|frames| {
            #[cfg(feature = "stream")]
            self.owner
                .decoded(&self.receiver, generation, start, &frames);
            Picture::pack(frames, generation, self.options.force_full)
        });
        self.complete(generation, frames)
    }
}

fn same_stream(a: &Config, b: &Config) -> bool {
    a.format == b.format
        && a.width == b.width
        && a.height == b.height
        && a.fps == b.fps
        && a.queue_depth == b.queue_depth
}

#[cfg(all(test, not(target_os = "horizon")))]
mod tests {
    use super::*;
    use artemis_decoder::{Format, Platform};

    const H264: u32 = Format::H264 as u32;
    const VIDEO: &[u8] = include_bytes!("../../decoder/tests/data/test.h264");

    #[test]
    fn compatible_resyncs_reuse_one_decoder_and_changed_setup_is_terminal() {
        for (codec, width, height, fps) in [
            (Format::Hevc as u32, 32, 24, 60),
            (H264, 64, 24, 60),
            (H264, 32, 48, 60),
            (H264, 32, 24, 30),
        ] {
            let (tx, rx) = crate::channel(2).unwrap();
            let mut player = Player::new(
                rx,
                Options {
                    threads: 1,
                    low_delay: false,
                    ..Default::default()
                },
            );
            let setup = |codec, width, height, fps| {
                assert!(tx.configure_for(Platform::Switch, codec, width, height, fps));
                tx.begin();
            };
            // A missing Switch frame rate normalizes to 60 fps. Exercise both
            // IDR recovery and a compatible setup with an explicit frame rate.
            setup(H264, 32, 24, 0);
            for n in 0..5 {
                if n == 3 {
                    tx.halt();
                    setup(H264, 32, 24, 60);
                } else if n != 0 {
                    player.request_idr();
                }
                assert!(!player.is_live());
                let pts = n as u64 * 100;
                assert!(tx.enqueue(2 * n, true, pts, [&VIDEO[..486]].into_iter()));
                assert!(tx.enqueue(2 * n + 1, false, pts + 2, [&VIDEO[486..575]].into_iter()));
                // The second picture remains buffered until the next reset.
                let mut frames = player.pump_frames().unwrap().unwrap();
                frames.extend(player.pump_frames().unwrap().unwrap());
                assert_eq!(frames.len(), 1);
                assert_eq!(frames[0].pts(), Some(pts as i64));
                assert!(player.is_live());
                assert_eq!(player.decoder_open_attempts, 1);
            }

            // The setup must be rejected before decoding any packet bytes.
            setup(codec, width, height, fps);
            assert!(tx.enqueue(10, true, 500, [&VIDEO[..486]].into_iter()));
            assert!(matches!(player.pump_frames(), Err(Error::InvalidConfig)));
            assert!(!player.is_live());
            setup(H264, 32, 24, 60);
            assert!(tx.enqueue(11, true, 600, [&VIDEO[..486]].into_iter()));
            assert!(matches!(
                player.pump_frames(),
                Err(Error::DecoderUnavailable)
            ));
            assert!(player.backend().is_some());
            assert_eq!(player.decoder_open_attempts, 1);
        }
    }
}
