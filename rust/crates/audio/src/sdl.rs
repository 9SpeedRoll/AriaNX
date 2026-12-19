//! SDL queued audio. SDL3 takes precedence when both features are enabled.
//! Construct and drop on the SDL owner thread.
use crate::{Error, Output, Result, Sink, Write, RATE};
use core::ffi::c_void;
use core::ptr;

const INIT_AUDIO: u32 = 0x10;
const S16: u16 = if cfg!(target_endian = "little") {
    0x8010
} else {
    0x9010
};

pub struct SdlSink {
    device: api::Device,
    channels: usize,
}

impl SdlSink {
    pub fn open(channels: usize, samples_per_frame: usize) -> Result<Self> {
        if !matches!(channels, 2 | 6) || !(120..=5760).contains(&samples_per_frame) {
            return Err(Error::InvalidConfig);
        }
        // SAFETY: channel count and buffer size fit both SDL ABIs. The
        // subsystem reference is transferred to the sink only on success.
        unsafe {
            if !api::init() {
                return Err(Error::Device("SDL audio initialization failed"));
            }
            match api::open(channels, samples_per_frame) {
                Ok(device) => Ok(Self { device, channels }),
                Err(error) => {
                    api::SDL_QuitSubSystem(INIT_AUDIO);
                    Err(error)
                }
            }
        }
    }
}

impl Sink for SdlSink {
    fn output(&self) -> Output {
        Output::sdl(self.channels)
    }
    fn queued_frames(&mut self) -> Result<usize> {
        // SAFETY: device is owned until drop.
        Ok(unsafe { api::queued(self.device) }? / (self.channels * 2))
    }
    fn write(&mut self, pcm: &[i16]) -> Result<Write> {
        if !pcm.len().is_multiple_of(self.channels) {
            return Err(Error::InvalidFrame);
        }
        let bytes = i32::try_from(core::mem::size_of_val(pcm)).map_err(|_| Error::InvalidFrame)?;
        // SAFETY: SDL copies exactly bytes before the slice borrow ends.
        if unsafe { api::write(self.device, pcm.as_ptr().cast(), bytes) } {
            Ok(Write::Queued)
        } else {
            Err(Error::Device("SDL audio queue failed"))
        }
    }
    fn clear(&mut self) -> Result<()> {
        // SAFETY: device is owned until drop.
        if unsafe { api::clear(self.device) } {
            Ok(())
        } else {
            Err(Error::Device("SDL audio clear failed"))
        }
    }
}

impl Drop for SdlSink {
    fn drop(&mut self) {
        // SAFETY: uniquely owned device, paired with one successful init.
        unsafe {
            api::close(self.device);
            api::SDL_QuitSubSystem(INIT_AUDIO);
        }
    }
}

#[cfg(feature = "sdl3")]
mod api {
    use super::*;
    pub type Device = *mut c_void;
    #[repr(C)]
    struct Spec {
        format: i32,
        channels: i32,
        freq: i32,
    }
    #[link(name = "SDL3")]
    extern "C" {
        fn SDL_InitSubSystem(flags: u32) -> bool;
        pub fn SDL_QuitSubSystem(flags: u32);
        fn SDL_OpenAudioDeviceStream(
            id: u32,
            spec: *const Spec,
            callback: Option<unsafe extern "C" fn(*mut c_void, Device, i32, i32)>,
            data: *mut c_void,
        ) -> Device;
        fn SDL_ResumeAudioStreamDevice(stream: Device) -> bool;
        fn SDL_GetAudioStreamQueued(stream: Device) -> i32;
        fn SDL_PutAudioStreamData(stream: Device, data: *const c_void, bytes: i32) -> bool;
        fn SDL_ClearAudioStream(stream: Device) -> bool;
        fn SDL_DestroyAudioStream(stream: Device);
    }
    pub unsafe fn init() -> bool {
        unsafe { SDL_InitSubSystem(INIT_AUDIO) }
    }
    pub unsafe fn open(channels: usize, _: usize) -> Result<Device> {
        let spec = Spec {
            format: S16.into(),
            channels: channels as i32,
            freq: RATE as i32,
        };
        // SDL_AUDIO_DEVICE_DEFAULT_PLAYBACK, queue mode (no callback).
        let device = unsafe { SDL_OpenAudioDeviceStream(u32::MAX, &spec, None, ptr::null_mut()) };
        if device.is_null() {
            return Err(Error::Device("SDL3 open failed"));
        }
        if !unsafe { SDL_ResumeAudioStreamDevice(device) } {
            unsafe { close(device) };
            return Err(Error::Device("SDL3 resume failed"));
        }
        Ok(device)
    }
    pub unsafe fn queued(device: Device) -> Result<usize> {
        usize::try_from(unsafe { SDL_GetAudioStreamQueued(device) })
            .map_err(|_| Error::Device("SDL3 queue query failed"))
    }
    pub unsafe fn write(device: Device, data: *const c_void, bytes: i32) -> bool {
        unsafe { SDL_PutAudioStreamData(device, data, bytes) }
    }
    pub unsafe fn clear(device: Device) -> bool {
        unsafe { SDL_ClearAudioStream(device) }
    }
    pub unsafe fn close(device: Device) {
        unsafe { SDL_DestroyAudioStream(device) }
    }
}

#[cfg(not(feature = "sdl3"))]
mod api {
    use super::*;
    pub type Device = u32;
    #[repr(C)]
    #[derive(Default)]
    struct Spec {
        freq: i32,
        format: u16,
        channels: u8,
        silence: u8,
        samples: u16,
        padding: u16,
        size: u32,
        callback: Option<unsafe extern "C" fn(*mut c_void, *mut u8, i32)>,
        userdata: *mut c_void,
    }
    #[link(name = "SDL2")]
    extern "C" {
        fn SDL_InitSubSystem(flags: u32) -> i32;
        pub fn SDL_QuitSubSystem(flags: u32);
        fn SDL_OpenAudioDevice(
            name: *const i8,
            capture: i32,
            want: *const Spec,
            have: *mut Spec,
            changes: i32,
        ) -> Device;
        fn SDL_PauseAudioDevice(device: Device, pause: i32);
        fn SDL_GetQueuedAudioSize(device: Device) -> u32;
        fn SDL_QueueAudio(device: Device, data: *const c_void, bytes: u32) -> i32;
        fn SDL_ClearQueuedAudio(device: Device);
        fn SDL_CloseAudioDevice(device: Device);
    }
    pub unsafe fn init() -> bool {
        unsafe { SDL_InitSubSystem(INIT_AUDIO) == 0 }
    }
    pub unsafe fn open(channels: usize, samples: usize) -> Result<Device> {
        let want = Spec {
            freq: RATE as i32,
            format: S16,
            channels: channels as u8,
            samples: if cfg!(switch) {
                4096
            } else {
                samples.max(480) as u16
            },
            ..Spec::default()
        };
        let mut have = Spec::default();
        let device = unsafe { SDL_OpenAudioDevice(ptr::null(), 0, &want, &mut have, 0) };
        if device == 0 {
            return Err(Error::Device("SDL2 open failed"));
        }
        if have.freq != want.freq || have.format != want.format || have.channels != want.channels {
            unsafe { close(device) };
            return Err(Error::Device("SDL2 changed the PCM format"));
        }
        unsafe { SDL_PauseAudioDevice(device, 0) };
        Ok(device)
    }
    pub unsafe fn queued(device: Device) -> Result<usize> {
        Ok(unsafe { SDL_GetQueuedAudioSize(device) } as usize)
    }
    pub unsafe fn write(device: Device, data: *const c_void, bytes: i32) -> bool {
        unsafe { SDL_QueueAudio(device, data, bytes as u32) == 0 }
    }
    pub unsafe fn clear(device: Device) -> bool {
        unsafe { SDL_ClearQueuedAudio(device) };
        true
    }
    pub unsafe fn close(device: Device) {
        unsafe { SDL_CloseAudioDevice(device) }
    }
}
