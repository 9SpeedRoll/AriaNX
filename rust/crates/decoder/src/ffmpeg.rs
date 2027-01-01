//! Owned libavcodec decoder. Submit one complete access unit per call.
//! Output frames retain their buffers independently of the decoder.

use crate::{
    frame::pack_rows, Backend, Color, ColorSpace, Config, FrameError, Layout, Nv12Frame,
    PixelFormat, Platform, ThreadMode, ThreadPlan, Transfer, MAX_PACKET_BYTES,
};
use alloc::vec::Vec;
use core::{
    ffi::{c_char, c_int, c_void},
    ptr::{self, NonNull},
    slice,
};

#[cfg(target_os = "horizon")]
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
            diag(format_args!($($arg)*))
        }
    };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    InvalidConfig,
    InvalidPacket,
    DecoderUnavailable,
    Drained,
    UnsupportedPixelFormat,
    HardwareFrame,
    Frame(FrameError),
    /// Original negative AVERROR code. Reopen in software after a hardware
    /// failure and resume from the next keyframe.
    Native(i32),
}

impl From<FrameError> for Error {
    fn from(e: FrameError) -> Self {
        Self::Frame(e)
    }
}

/// The Direct3D 11 device that draws the video. Decoding on it keeps each
/// picture in GPU memory.
#[derive(Clone, Copy, Debug)]
pub struct D3d11Device(NonNull<c_void>);

// SAFETY: ID3D11Device is free-threaded. Opening a decoder enables the lock on
// its immediate context before any second thread uses it.
unsafe impl Send for D3d11Device {}

impl D3d11Device {
    /// # Safety
    /// `device` must be null or an ID3D11Device that outlives every decoder
    /// opened with it.
    pub unsafe fn new(device: *mut c_void) -> Option<Self> {
        NonNull::new(device).map(Self)
    }
}

#[repr(C)]
struct Options {
    width: c_int,
    height: c_int,
    fps: c_int,
    threads: c_int,
    slice: c_int,
    low_delay: c_int,
    skip_grain: c_int,
    extra_frames: c_int,
    full_clock: c_int,
}

#[repr(C)]
#[derive(Default)]
struct Info {
    width: c_int,
    height: c_int,
    format: c_int,
    space: c_int,
    jpeg: c_int,
    nvtegra: c_int,
    depth: c_int,
    transfer: c_int,
    pts: i64,
}

extern "C" {
    fn art_codec(format: c_int, slice: *mut c_int) -> *const c_void;
    #[cfg(target_os = "vita")]
    fn art_vita_h264() -> *const c_void;
    fn art_decoder_open(
        out: *mut *mut c_void,
        codec: *const c_void,
        opts: *const Options,
        device: *const c_char,
        shared: *mut c_void,
    ) -> c_int;
    fn art_d3d11(frame: *const c_void, texture: *mut *mut c_void, slice: *mut c_int) -> c_int;
    fn art_decoder_free(decoder: *mut c_void);
    fn art_send(decoder: *mut c_void, data: *const u8, len: c_int, pts: i64) -> c_int;
    fn art_receive(decoder: *mut c_void, out: *mut *mut c_void) -> c_int;
    fn art_flush(decoder: *mut c_void);
    #[cfg(target_os = "horizon")]
    fn art_nvdec_sample(decoder: *const c_void, out: *mut u32, width: u32);
    fn art_info(frame: *const c_void, out: *mut Info);
    fn art_plane(
        frame: *mut c_void,
        index: c_int,
        bytes: usize,
        rows: usize,
        stride: *mut c_int,
    ) -> *const u8;
    fn art_download(src: *const c_void, ten_bit: c_int, out: *mut *mut c_void) -> c_int;
    fn art_frame_free(frame: *mut *mut c_void);
}

pub struct Decoder {
    raw: NonNull<c_void>,
    backend: Backend,
    plan: ThreadPlan,
    ten_bit: bool,
    shared: bool,
    drained: bool,
}

impl Drop for Decoder {
    fn drop(&mut self) {
        diag!(
            "decoder drop raw={:p} backend={:?}",
            self.raw.as_ptr(),
            self.backend
        );
        // SAFETY: unique owner returned by art_decoder_open.
        unsafe {
            art_decoder_free(self.raw.as_ptr());
        }
    }
}

impl Decoder {
    pub fn open(config: Config) -> Result<Self, Error> {
        let platform = Platform::current();
        if !platform.supports_dimensions(config.width, config.height)
            || config.fps > i32::MAX as u32
        {
            return Err(Error::InvalidConfig);
        }
        let mut slice = 0;
        // SAFETY: output points to a live int, codec is a static FFmpeg descriptor.
        let codec = unsafe { art_codec(config.format as i32, &mut slice) };
        let mut last = Error::DecoderUnavailable;
        for &backend in platform.candidates(config.format, config.hardware) {
            let plan = config.threading(platform, backend, slice != 0);
            diag!(
                "decoder open begin backend={:?} format={:?} {}x{} fps={} hw={} threads={} slice={} low_delay={}",
                backend,
                config.format,
                config.width,
                config.height,
                config.fps,
                config.hardware,
                plan.count,
                plan.mode == ThreadMode::Slice,
                plan.low_delay
            );
            // Vita hardware uses a named codec, not an AVHWDeviceContext.
            #[cfg(target_os = "vita")]
            let codec = if backend == Backend::VitaH264 {
                // SAFETY: codec descriptors are static, or null if unavailable.
                unsafe { art_vita_h264() }
            } else {
                codec
            };
            if codec.is_null() {
                continue;
            }
            let device = match backend {
                #[cfg(any(test, target_os = "vita"))]
                Backend::VitaH264 => ptr::null(),
                Backend::Software => ptr::null(),
                Backend::NvTegra => c"nvtegra".as_ptr(),
                Backend::D3d11Va => c"d3d11va".as_ptr(),
                Backend::Vaapi => c"vaapi".as_ptr(),
                Backend::Cuda => c"cuda".as_ptr(),
                Backend::Vdpau => c"vdpau".as_ptr(),
                Backend::VideoToolbox => c"videotoolbox".as_ptr(),
                // MediaCodec requires an Android surface owner.
                Backend::MediaCodec => continue,
            };
            let opts = Options {
                width: config.width as i32,
                height: config.height as i32,
                fps: if config.fps == 0 {
                    60
                } else {
                    config.fps as i32
                },
                threads: plan.count,
                slice: (plan.mode == ThreadMode::Slice).into(),
                low_delay: plan.low_delay.into(),
                skip_grain: plan.disable_film_grain.into(),
                extra_frames: if platform == Platform::Linux {
                    i32::from(config.queue_depth.max(1)) + 7
                } else {
                    0
                },
                full_clock: config.full_clock.into(),
            };
            let mut out = ptr::null_mut();
            // SAFETY: codec is non-null, device is null or a C literal, and
            // the shim copies the options and cleans up on failed opens.
            let err = unsafe { art_decoder_open(&mut out, codec, &opts, device, ptr::null_mut()) };
            if err < 0 {
                diag!("decoder open failed backend={:?} err={}", backend, err);
                last = Error::Native(err);
                continue;
            }
            diag!("decoder opened backend={:?} raw={:p}", backend, out);
            return Ok(Self {
                raw: NonNull::new(out).ok_or(Error::DecoderUnavailable)?,
                backend,
                plan,
                ten_bit: config.format.ten_bit(),
                shared: false,
                drained: false,
            });
        }
        Err(last)
    }

    /// Prefer decoding on the renderer's device. Use a private device if the
    /// driver refuses, which costs a copy through system memory.
    pub fn open_shared(config: Config, device: Option<D3d11Device>) -> Result<Self, Error> {
        if let Some(device) = device.filter(|_| config.hardware) {
            match Self::open_on(config, device) {
                Ok(decoder) => return Ok(decoder),
                Err(_error) => diag!("shared decoder failed err={:?}", _error),
            }
        }
        Self::open(config)
    }

    fn open_on(config: Config, device: D3d11Device) -> Result<Self, Error> {
        let platform = Platform::current();
        if !platform
            .candidates(config.format, true)
            .contains(&Backend::D3d11Va)
            || !platform.supports_dimensions(config.width, config.height)
            || config.fps > i32::MAX as u32
        {
            return Err(Error::DecoderUnavailable);
        }
        let mut slice = 0;
        // SAFETY: output points to a live int, codec is a static FFmpeg descriptor.
        let codec = unsafe { art_codec(config.format as i32, &mut slice) };
        if codec.is_null() {
            return Err(Error::DecoderUnavailable);
        }
        let plan = config.threading(platform, Backend::D3d11Va, slice != 0);
        let opts = Options {
            width: config.width as i32,
            height: config.height as i32,
            fps: if config.fps == 0 {
                60
            } else {
                config.fps as i32
            },
            threads: plan.count,
            slice: (plan.mode == ThreadMode::Slice).into(),
            low_delay: plan.low_delay.into(),
            skip_grain: plan.disable_film_grain.into(),
            // The surface pool is fixed. Leave room for a full presentation
            // queue, the worker's output and the picture on screen.
            extra_frames: i32::from(config.queue_depth.max(1)) + 12,
            full_clock: 0,
        };
        let mut out = ptr::null_mut();
        // SAFETY: codec is non-null, the name is a C literal, and the caller of
        // D3d11Device::new keeps the device alive. The shim adds its own reference.
        let err = unsafe {
            art_decoder_open(
                &mut out,
                codec,
                &opts,
                c"d3d11va".as_ptr(),
                device.0.as_ptr(),
            )
        };
        if err < 0 {
            return Err(Error::Native(err));
        }
        Ok(Self {
            raw: NonNull::new(out).ok_or(Error::DecoderUnavailable)?,
            backend: Backend::D3d11Va,
            plan,
            ten_bit: config.format.ten_bit(),
            shared: true,
            drained: false,
        })
    }

    pub fn backend(&self) -> Backend {
        self.backend
    }
    pub fn threading(&self) -> ThreadPlan {
        self.plan
    }

    /// No packet data is borrowed after this call. Timestamps are passed
    /// through unchanged. The caller chooses their units.
    pub fn submit(&mut self, packet: &[u8], pts: Option<i64>) -> Result<Vec<Frame>, Error> {
        if packet.is_empty() || packet.len() >= MAX_PACKET_BYTES {
            return Err(Error::InvalidPacket);
        }
        if self.drained {
            return Err(Error::Drained);
        }
        self.send(Some(packet), pts)
    }

    /// Deliver delayed frames once, then reject packets until reset.
    pub fn finish(&mut self) -> Result<Vec<Frame>, Error> {
        if self.drained {
            return Ok(Vec::new());
        }
        self.send(None, None)
    }

    /// Discard buffered output on stream interruption. Resume on a keyframe.
    pub fn reset(&mut self) {
        // SAFETY: exclusive live decoder.
        unsafe {
            art_flush(self.raw.as_ptr());
        }
        self.drained = false;
    }

    fn send(&mut self, packet: Option<&[u8]>, pts: Option<i64>) -> Result<Vec<Frame>, Error> {
        let (data, len) = packet.map_or((ptr::null(), 0), |p| (p.as_ptr(), p.len() as i32));
        let mut frames = Vec::new();
        loop {
            // SAFETY: data is a validated live slice copied during art_send,
            // or the null end-of-stream sentinel.
            let result = unsafe { art_send(self.raw.as_ptr(), data, len, pts.unwrap_or(i64::MIN)) };
            if result < 0 {
                return Err(Error::Native(result));
            }
            if result == 0 && packet.is_none() {
                self.drained = true;
            }
            let previous = frames.len();
            loop {
                let mut raw = ptr::null_mut();
                // SAFETY: exclusive decoder and valid out pointer. Positive
                // status transfers ownership of exactly one AVFrame.
                let status = unsafe { art_receive(self.raw.as_ptr(), &mut raw) };
                if status < 0 {
                    return Err(Error::Native(status));
                }
                if status == 0 {
                    break;
                }
                let mut frame = Frame::owned(raw, self.ten_bit)?;
                frame.shared = self.shared;
                frames.push(frame);
            }
            if result == 0 {
                // A successful EAGAIN retry has already emitted pictures.
                // Exclude retries, flushes, reordered and multi-output batches.
                #[cfg(target_os = "horizon")]
                if self.backend == Backend::NvTegra
                    && previous == 0
                    && packet.is_some()
                    && pts.is_some()
                    && frames.len() == 1
                    && frames[0].pts() == pts
                {
                    let sample = &mut frames[0].nvdec;
                    // SAFETY: private live decoder and exactly width writable u32 slots.
                    unsafe {
                        art_nvdec_sample(
                            self.raw.as_ptr(),
                            sample.as_mut_ptr(),
                            sample.len() as u32,
                        )
                    };
                }
                return Ok(frames);
            }
            // FFmpeg cannot signal EAGAIN on both sides without progress.
            if previous == frames.len() {
                return Err(Error::InvalidPacket);
            }
        }
    }
}

pub struct Frame {
    raw: NonNull<c_void>,
    info: Info,
    #[cfg(target_os = "horizon")]
    nvdec: [u32; 8],
    ten_bit: bool,
    shared: bool,
}

/// Exclusive handoff of a decoded software, Switch NVTEGRA or shared D3D11 picture.
/// Keep the decoder, frame borrows and GPU mappings on their owner threads.
pub struct TransferFrame(Frame);

// SAFETY: art_receive allocates an independent AVFrame with refcounted
// AVBuffers. Ref/unref is thread-safe, including the NVTEGRA map held by
// buf[0]. The move consumes the only owner. No decoder context or borrowed
// plane crosses the channel and this wrapper is deliberately not Sync.
unsafe impl Send for TransferFrame {}

impl TransferFrame {
    pub fn new(frame: Frame) -> Result<Self, Error> {
        if frame.hardware()
            && frame.d3d11().is_none()
            && !(cfg!(target_os = "horizon") && frame.info.nvtegra != 0)
        {
            return Err(Error::HardwareFrame);
        }
        Ok(Self(frame))
    }

    pub fn into_frame(self) -> Frame {
        self.0
    }
}

impl Drop for Frame {
    fn drop(&mut self) {
        let mut ptr = self.raw.as_ptr();
        // SAFETY: a Frame owns one AVFrame allocation and is never cloned.
        unsafe {
            art_frame_free(&mut ptr);
        }
    }
}

impl Frame {
    fn owned(ptr: *mut c_void, ten_bit: bool) -> Result<Self, Error> {
        let raw = NonNull::new(ptr).ok_or(Error::InvalidPacket)?;
        let mut info = Info::default();
        // SAFETY: only called with newly received or downloaded AVFrames.
        unsafe {
            art_info(raw.as_ptr(), &mut info);
        }
        let f = Self {
            raw,
            info,
            #[cfg(target_os = "horizon")]
            nvdec: [0; 8],
            ten_bit,
            shared: false,
        };
        if !Platform::current().supports_dimensions(f.info.width as u32, f.info.height as u32) {
            return Err(FrameError::InvalidSize.into());
        }
        Ok(f)
    }

    /// Switch benchmark fields from nvdec.h. Zero mode denotes no sample.
    pub fn nvdec_sample(&self) -> [u32; 8] {
        #[cfg(target_os = "horizon")]
        return self.nvdec;
        #[cfg(not(target_os = "horizon"))]
        [0; 8]
    }

    pub fn width(&self) -> usize {
        self.info.width as usize
    }
    pub fn height(&self) -> usize {
        self.info.height as usize
    }
    pub fn pts(&self) -> Option<i64> {
        (self.info.pts != i64::MIN).then_some(self.info.pts)
    }
    pub fn hardware(&self) -> bool {
        self.info.format == 0
    }

    /// Actual frame component depth, including the backing hardware surface
    /// when FFmpeg reports its layout. Never infer HDR from depth alone.
    pub fn bit_depth(&self) -> Option<u8> {
        u8::try_from(self.info.depth).ok().filter(|&d| d != 0)
    }

    pub fn transfer(&self) -> Transfer {
        match self.info.transfer {
            709 => Transfer::Bt709,
            2084 => Transfer::Pq,
            67 => Transfer::Hlg,
            _ => Transfer::Other,
        }
    }

    /// Borrow the native AVFrame for GPU interop. Never free or mutate the
    /// pointer. Keep this Frame alive until the GPU has finished reading it.
    pub fn as_ptr(&self) -> *const c_void {
        self.raw.as_ptr()
    }

    pub fn pixel_format(&self) -> Result<PixelFormat, Error> {
        match self.info.format {
            0 => Err(Error::HardwareFrame),
            1 => Ok(PixelFormat::Yuv420p),
            2 => Ok(PixelFormat::Yuvj420p),
            3 => Ok(PixelFormat::Nv12),
            4 => Ok(PixelFormat::Yuv420p10le),
            5 => Ok(PixelFormat::P010le),
            _ => Err(Error::UnsupportedPixelFormat),
        }
    }

    pub fn color(&self, force_full: bool) -> Color {
        let space = match self.info.space {
            709 => ColorSpace::Bt709,
            2020 => ColorSpace::Bt2020,
            _ => ColorSpace::Bt601,
        };
        Color::effective(
            space,
            self.info.jpeg != 0,
            self.info.nvtegra != 0,
            force_full,
        )
    }

    /// Texture and array slice on the renderer's own device. The texture is
    /// valid while this Frame lives.
    pub fn d3d11(&self) -> Option<(*mut c_void, u32)> {
        let (mut texture, mut slice) = (ptr::null_mut(), 0);
        // SAFETY: a live AVFrame and valid out pointers. Nothing is retained.
        (self.shared && unsafe { art_d3d11(self.as_ptr(), &mut texture, &mut slice) } != 0)
            .then_some((texture, slice as u32))
    }

    /// Copy a GPU picture into system memory.
    pub fn download(&self) -> Result<Self, Error> {
        let mut ptr = ptr::null_mut();
        // A Main10 session can produce 8-bit surfaces. Only fall back to
        // the negotiated profile when the device format is unknown.
        let ten_bit = self.bit_depth().map_or(self.ten_bit, |depth| depth > 8);
        // SAFETY: source remains alive, success returns an owned software frame.
        let err = unsafe { art_download(self.as_ptr(), ten_bit.into(), &mut ptr) };
        if err < 0 {
            return Err(Error::Native(err));
        }
        Self::owned(ptr, self.ten_bit)
    }

    /// Pack a CPU frame directly into a reusable upload buffer.
    pub fn pack_into(&self, dst: &mut [u8], alignment: usize) -> Result<Layout, Error> {
        let fmt = self.pixel_format()?;
        let layout = Layout::new(self.width(), self.height(), alignment)?;
        let dims = layout.planes(fmt);
        let mut planes = [(ptr::null(), 0i32); 3];
        for (i, (bytes, rows)) in dims.into_iter().enumerate() {
            if rows == 0 {
                continue;
            }
            // SAFETY: i is a valid plane for fmt. art_plane checks the whole
            // signed-stride extent against the refcounted FFmpeg allocation.
            let data =
                unsafe { art_plane(self.raw.as_ptr(), i as i32, bytes, rows, &mut planes[i].1) };
            if data.is_null() {
                return Err(FrameError::InvalidPlane(i).into());
            }
            planes[i].0 = data;
        }
        pack_rows(layout, fmt, dst, |i, y| {
            let (bytes, rows) = dims[i];
            assert!(y < rows);
            let (ptr, stride) = planes[i];
            // SAFETY: the checked frame is live for this synchronous copy.
            // Only visible bytes within the validated row are read.
            unsafe { slice::from_raw_parts(ptr.offset(stride as isize * y as isize), bytes) }
        })?;
        Ok(layout)
    }

    /// Download if needed, retaining the original frame's effective range.
    pub fn to_nv12(&self, force_full: bool) -> Result<Nv12Frame, Error> {
        self.to_nv12_reusing(force_full, None)
    }

    pub fn to_nv12_reusing(
        &self,
        force_full: bool,
        previous: Option<Nv12Frame>,
    ) -> Result<Nv12Frame, Error> {
        let downloaded;
        let src = if self.hardware() {
            downloaded = self.download()?;
            &downloaded
        } else {
            self
        };
        let mut out =
            Nv12Frame::recycled(previous, src.width(), src.height(), self.color(force_full))?;
        src.pack_into(&mut out.data, 256)?;
        Ok(out)
    }
}
