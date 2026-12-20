use crate::{Packet, Receiver};
#[cfg(feature = "stream")]
pub(crate) mod worker;
use alloc::vec::Vec;
use artemis_decoder::{
    ffmpeg::{Decoder, Error, Frame},
    Backend, Nv12Frame,
};

#[derive(Clone, Copy, Debug)]
pub struct Options {
    pub hardware: bool,
    pub threads: i32,
    pub low_delay: bool,
    pub force_full: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            hardware: false,
            threads: 4,
            low_delay: true,
            force_full: false,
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
    active: Option<(u64, Decoder)>,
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
        self.active.as_ref().map(|(_, decoder)| decoder.backend())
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
        self.active
            .as_ref()
            .is_some_and(|(generation, _)| self.receiver.is_current(*generation))
    }

    /// Call if a direct frame also fails CPU download. Drop dependent packets
    /// and retry in software at the next IDR. A newer session is unaffected.
    pub fn recover(&mut self) {
        #[cfg(feature = "stream")]
        if let Some((generation, _)) = self.displayed.take() {
            self.fail(generation);
            return;
        }
        if let Some((generation, _)) = &self.active {
            self.fail(*generation);
        }
    }

    fn fail(&mut self, generation: u64) -> bool {
        // Opening can fail before there is an active decoder.
        let current = self.receiver.invalidate(generation, true);
        #[cfg(feature = "stream")]
        self.owner.clear();
        self.active = None;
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
        let Some(packet) = self.receiver.pop() else {
            #[cfg(feature = "stream")]
            self.owner.batch.clear();
            if !self.is_live() {
                #[cfg(feature = "stream")]
                self.owner.clear();
                self.active = None;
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
        let generation = packet.generation;
        #[cfg(feature = "stream")]
        let start = self.owner.begin(generation, packet.config);
        let result = self.decode(packet).and_then(|frames| {
            #[cfg(feature = "stream")]
            self.owner
                .decoded(&self.receiver, generation, start, &frames);
            output(frames, generation)
        });
        self.complete(generation, result)
    }

    fn decode(&mut self, packet: Packet) -> Result<Vec<Frame>, Error> {
        if self
            .active
            .as_ref()
            .is_none_or(|(generation, _)| *generation != packet.generation)
        {
            // Release old hardware surfaces before trying to open a new device.
            self.active = None;
            let mut config = packet.config;
            let Some(hardware) = self
                .receiver
                .hardware_for(packet.generation, self.options.hardware)
            else {
                return Ok(Vec::new());
            };
            config.hardware = hardware;
            config.threads = self.options.threads;
            config.low_delay = self.options.low_delay;
            self.active = Some((packet.generation, Decoder::open(config)?));
        }
        let (_, decoder) = self.active.as_mut().expect("decoder just opened");
        decoder.submit(&packet.bytes, packet.presentation_us.try_into().ok())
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
            _ => {
                #[cfg(feature = "stream")]
                self.owner.clear();
                self.active = None;
                Ok(Vec::new())
            }
        }
    }

    /// Drain delayed pictures at end of input after pump returns None. A live
    /// stream stop instead invalidates everything, including delayed pictures.
    pub fn finish(&mut self) -> Result<Vec<Picture>, Error> {
        let Some((generation, decoder)) = &mut self.active else {
            return Ok(Vec::new());
        };
        let generation = *generation;
        {
            let mut state = self.receiver.state.lock();
            if generation != state.generation {
                drop(state);
                #[cfg(feature = "stream")]
                self.owner.clear();
                self.active = None;
                return Ok(Vec::new());
            }
            if !state.pending.is_empty() || state.copying {
                return Err(Error::InvalidPacket);
            }
            state.need_idr = true;
        }
        #[cfg(feature = "stream")]
        let start = self.owner.begin_drain();
        let frames = decoder.finish().and_then(|frames| {
            #[cfg(feature = "stream")]
            self.owner
                .decoded(&self.receiver, generation, start, &frames);
            Picture::pack(frames, generation, self.options.force_full)
        });
        let result = self.complete(generation, frames);
        self.active = None;
        result
    }
}
