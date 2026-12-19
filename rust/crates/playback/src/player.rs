use crate::{Packet, Receiver};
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
    receiver: Receiver,
    options: Options,
    active: Option<(u64, Decoder)>,
}

impl Player {
    pub fn new(receiver: Receiver, options: Options) -> Self {
        Self {
            receiver,
            options,
            active: None,
        }
    }

    pub fn backend(&self) -> Option<Backend> {
        self.active.as_ref().map(|(_, decoder)| decoder.backend())
    }

    pub fn is_current(&self, picture: &Picture) -> bool {
        self.receiver.is_current(picture.generation)
    }

    /// Process at most one unit. None indicates an idle queue. A consumed
    /// packet can yield zero pictures while the codec buffers reference frames.
    pub fn pump(&mut self) -> Result<Option<Vec<Picture>>, Error> {
        let Some(packet) = self.receiver.pop() else {
            if self
                .active
                .as_ref()
                .is_some_and(|(generation, _)| !self.receiver.is_current(*generation))
            {
                self.active = None;
            }
            return Ok(None);
        };
        let generation = packet.generation;
        let frames = self.decode(packet);
        self.complete(generation, frames).map(Some)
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
            config.hardware = self.options.hardware;
            config.threads = self.options.threads;
            config.low_delay = self.options.low_delay;
            self.active = Some((packet.generation, Decoder::open(config)?));
        }
        let (_, decoder) = self.active.as_mut().expect("decoder just opened");
        decoder.submit(&packet.bytes, packet.presentation_us.try_into().ok())
    }

    fn complete(
        &mut self,
        generation: u64,
        frames: Result<Vec<Frame>, Error>,
    ) -> Result<Vec<Picture>, Error> {
        let result =
            frames.and_then(|frames| Picture::pack(frames, generation, self.options.force_full));
        if !self.receiver.is_current(generation) {
            self.active = None;
            return Ok(Vec::new());
        }
        if result.is_err() {
            self.receiver.request_idr(generation);
            self.active = None;
            // Hardware can open successfully but lack a CPU download path.
            // Retry in software from the next IDR, never on a dependent frame.
            self.options.hardware = false;
        }
        result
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
                self.active = None;
                return Ok(Vec::new());
            }
            if !state.pending.is_empty() || state.copying {
                return Err(Error::InvalidPacket);
            }
            state.need_idr = true;
        }
        let frames = decoder.finish();
        let result = self.complete(generation, frames);
        self.active = None;
        result
    }
}
