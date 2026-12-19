//! Switch-only owner of libnx's process-wide audio renderer.
use crate::{Error, Output, Result, Sink, Write, AUDREN_BUFFERS, AUDREN_FRAMES};
use core::ffi::c_void;
use core::ptr::NonNull;
use core::sync::atomic::{AtomicBool, Ordering};

static OPEN: AtomicBool = AtomicBool::new(false);

extern "C" {
    fn ar_audio_open(frames: usize, buffers: usize) -> *mut c_void;
    fn ar_audio_queued(device: *mut c_void) -> i32;
    fn ar_audio_write(device: *mut c_void, pcm: *const i16) -> i32;
    fn ar_audio_wait();
    fn ar_audio_clear(device: *mut c_void) -> bool;
    fn ar_audio_close(device: *mut c_void);
}

pub struct AudrenSink(NonNull<c_void>);

impl AudrenSink {
    pub fn open() -> Result<Self> {
        if OPEN.swap(true, Ordering::AcqRel) {
            return Err(Error::Device("Audren is already open"));
        }
        // SAFETY: exclusive access acquired, shim validates both buffer constants.
        let handle = unsafe { ar_audio_open(AUDREN_FRAMES, AUDREN_BUFFERS) };
        if let Some(handle) = NonNull::new(handle) {
            Ok(Self(handle))
        } else {
            OPEN.store(false, Ordering::Release);
            Err(Error::Device("Audren initialization failed"))
        }
    }
}

// All calls use the live, uniquely owned context returned by ar_audio_open.
impl Sink for AudrenSink {
    fn output(&self) -> Output {
        Output::Audren
    }
    fn queued_frames(&mut self) -> Result<usize> {
        usize::try_from(unsafe { ar_audio_queued(self.0.as_ptr()) })
            .map_err(|_| Error::Device("Audren update failed"))
    }
    fn write(&mut self, pcm: &[i16]) -> Result<Write> {
        if pcm.len() != AUDREN_FRAMES * 2 {
            return Err(Error::InvalidFrame);
        }
        // SAFETY: the shim copies exactly one complete stereo block to its own pool.
        match unsafe { ar_audio_write(self.0.as_ptr(), pcm.as_ptr()) } {
            0 => Ok(Write::Queued),
            1 => Ok(Write::Restarted),
            2 => Ok(Write::Busy),
            _ => Err(Error::Device("Audren wave buffer submission failed")),
        }
    }
    fn clear(&mut self) -> Result<()> {
        if unsafe { ar_audio_clear(self.0.as_ptr()) } {
            Ok(())
        } else {
            Err(Error::Device("Audren reset failed"))
        }
    }
    fn wait_frame(&mut self) -> Result<()> {
        unsafe { ar_audio_wait() };
        Ok(())
    }
}
impl Drop for AudrenSink {
    fn drop(&mut self) {
        unsafe { ar_audio_close(self.0.as_ptr()) };
        OPEN.store(false, Ordering::Release);
    }
}
