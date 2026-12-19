//! Owned libopus multistream decoder for negotiated Moonlight channel maps.
use crate::{Decoder, Error, OpusConfig, Result};
use core::{
    ffi::c_void,
    ptr::{self, NonNull},
};

#[cfg_attr(not(switch), link(name = "opus"))]
extern "C" {
    fn opus_multistream_decoder_create(
        rate: i32,
        channels: i32,
        streams: i32,
        coupled: i32,
        mapping: *const u8,
        error: *mut i32,
    ) -> *mut c_void;
    fn opus_multistream_decode(
        decoder: *mut c_void,
        packet: *const u8,
        len: i32,
        pcm: *mut i16,
        frames: i32,
        fec: i32,
    ) -> i32;
    fn opus_multistream_decoder_destroy(decoder: *mut c_void);
}

pub struct OpusDecoder {
    handle: NonNull<c_void>,
    config: OpusConfig,
}

// A decoder owns its state and all access to the handle is exclusive.
unsafe impl Send for OpusDecoder {}

impl OpusDecoder {
    pub fn new(config: OpusConfig) -> Result<Self> {
        config.validate()?;
        let mut error = 0;
        // SAFETY: the validated map contains exactly channels indices and is copied on creation.
        let handle = unsafe {
            opus_multistream_decoder_create(
                config.sample_rate as i32,
                config.channels() as i32,
                config.streams.into(),
                config.coupled_streams.into(),
                config.mapping.as_ptr(),
                &mut error,
            )
        };
        let handle = NonNull::new(handle).ok_or(Error::Opus(error))?;
        Ok(Self { handle, config })
    }
}

impl Decoder for OpusDecoder {
    fn config(&self) -> &OpusConfig {
        &self.config
    }
    fn decode(&mut self, packet: &[u8], pcm: &mut [i16]) -> Result<usize> {
        let frames = self.config.samples_per_frame;
        if pcm.len() < frames * self.config.channels() {
            return Err(Error::InvalidFrame);
        }
        let len = i32::try_from(packet.len()).map_err(|_| Error::InvalidFrame)?;
        let data = if packet.is_empty() {
            ptr::null()
        } else {
            packet.as_ptr()
        };
        // SAFETY: lengths fit the C ABI, output has frames * channels elements,
        // and the handle is live and exclusively borrowed for this call.
        let result = unsafe {
            opus_multistream_decode(
                self.handle.as_ptr(),
                data,
                len,
                pcm.as_mut_ptr(),
                frames as i32,
                0,
            )
        };
        if result <= 0 {
            Err(Error::Opus(result))
        } else {
            Ok(result as usize)
        }
    }
    fn reset(&mut self) -> Result<()> {
        *self = Self::new(self.config.clone())?;
        Ok(())
    }
}

impl Drop for OpusDecoder {
    fn drop(&mut self) {
        // SAFETY: the only owner is being destroyed.
        unsafe { opus_multistream_decoder_destroy(self.handle.as_ptr()) }
    }
}
