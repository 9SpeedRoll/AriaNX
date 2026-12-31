use super::timings::{RawTimings, Timings};
use super::{
    effects::FramePlan, DisplayTransform, Error, Filters, Geometry, ScaleMode, Size, Submission,
};
use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicPtr, Ordering};

// Only the main thread reads/writes this slot. It owns a complete renderer
// if a timed-out GPU fence prevented release of its swapchain and mappings.
static QUARANTINE: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());

// Matches effects.rs shader indices. The native side copies these before open returns.
const SHADERS: [&[u8]; 7] = [
    include_bytes!("../../../../resources/shaders/basic_vsh.dksh"),
    include_bytes!("../../../../resources/shaders/texture_fsh.dksh"),
    include_bytes!("../../../../resources/shaders/upscaling_fsh.dksh"),
    include_bytes!("../../../../resources/shaders/sgsr1_fsh.dksh"),
    include_bytes!("../../../../resources/shaders/nis_fsh.dksh"),
    include_bytes!("../../../../resources/shaders/rcas_fsh.dksh"),
    include_bytes!("../../../../resources/shaders/upscaling_pass_fsh.dksh"),
];

#[repr(C)]
struct Shader {
    data: *const u8,
    len: u32,
}

/// Metadata for the block-linear NV12 backing store. These are addresses,
/// never dereferenced by Rust. The decoder's AVFrame owns the storage.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Mapping {
    base: usize,
    y: usize,
    uv: usize,
    size: u32,
    pitch: [i32; 2],
}

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(std::mem::size_of::<Mapping>() == 40);
    assert!(std::mem::offset_of!(Mapping, pitch) == 28);
};

impl Mapping {
    /// deko3d video images have two 64-byte x 8-row GOBs per tile.
    /// Reject cropped, padded-to-a-different-pitch or truncated surfaces.
    fn chroma_offset(self, g: Geometry) -> Option<u32> {
        let Size { width, height } = g.source();
        if width % 2 != 0
            || height % 2 != 0
            || self.base == 0
            || self.y != self.base
            || !self.base.is_multiple_of(4096)
            || !self.size.is_multiple_of(4096)
        {
            return None;
        }
        self.base.checked_add(self.size as usize)?;
        let offset = u32::try_from(self.uv.checked_sub(self.y)?).ok()?;
        let stride = (width as u32).next_multiple_of(64);
        if self
            .pitch
            .iter()
            .any(|&line| line != 0 && !(width..=stride as i32).contains(&line))
        {
            return None;
        }
        let plane_size = |rows: i32| stride * (rows as u32).next_multiple_of(16);
        if !offset.is_multiple_of(512)
            || offset < plane_size(height)
            || self.size.checked_sub(offset)? < plane_size(height / 2)
        {
            return None;
        }
        Some(offset)
    }
}

#[derive(Clone, Copy, Default)]
#[repr(C)]
struct TraceTag {
    frame: i64,
    kind: i64,
}

#[cfg(not(test))]
mod ffi {
    use super::{c_void, FramePlan, Mapping, RawTimings, Shader, TraceTag};

    /// Re-evaluated by the native side after any blocking fence wait and
    /// immediately before submission. True means the picture is obsolete and
    /// nothing may be submitted.
    pub type StaleProbe = unsafe extern "C" fn(*const c_void) -> bool;

    unsafe extern "C" {
        pub fn threadGetCurHandle() -> u32;
        pub fn envGetMainThreadHandle() -> u32;
        pub fn artemis_claim_window() -> bool;
        pub fn artemis_window_available() -> bool;
        pub fn artemis_release_window() -> bool;
        pub fn ar_video_open(
            w: u32,
            h: u32,
            screen_w: u32,
            screen_h: u32,
            shaders: *const Shader,
            count: u32,
            triple: bool,
        ) -> *mut c_void;
        pub fn ar_video_overlay(
            handle: *mut c_void,
            rgba: *const u8,
            stride: u32,
            dst: *const u32,
            w: u32,
            h: u32,
            dashboard: *const [u64; 2],
        ) -> i32;
        pub fn ar_video_mapping(frame: *const c_void, mapping: *mut Mapping) -> bool;
        pub fn ar_video_in_place(handle: *mut c_void, enable: bool) -> u64;
        pub fn ar_video_prepare(handle: *mut c_void, overlap: bool, early_post: bool) -> bool;
        pub fn ar_video_trial_ready(handle: *mut c_void) -> i32;
        pub fn ar_video_reserve_next_image(handle: *mut c_void) -> i32;
        pub fn ar_video_reservation_delay_ns(handle: *const c_void) -> u64;
        pub fn ar_video_pending_post(handle: *const c_void) -> bool;
        pub fn ar_video_retire_post(handle: *mut c_void) -> bool;
        pub fn ar_video_present_nvtegra(
            handle: *mut c_void,
            frame: *const c_void,
            offset: u32,
            draw: *const FramePlan,
            stale: StaleProbe,
            context: *const c_void,
            tag: TraceTag,
        ) -> i32;
        pub fn ar_video_close(handle: *mut c_void, timeout_ns: i64) -> bool;
        pub fn ar_video_timings(handle: *mut c_void, out: *mut RawTimings);
        pub fn ar_video_consumer_running_behind(handle: *const c_void) -> i32;
        pub fn ar_video_last_image(handle: *const c_void) -> i32;
        pub fn ar_video_begin_gpu_trace(handle: *mut c_void);
        pub fn ar_video_take_gpu_trace(handle: *mut c_void, out: *mut [i64; 20]) -> bool;
        pub fn ar_video_present(
            handle: *mut c_void,
            y: *const u8,
            uv: *const u8,
            draw: *const FramePlan,
            stale: StaleProbe,
            context: *const c_void,
            tag: TraceTag,
        ) -> i32;
    }
}

/// The native side calls this synchronously on the calling thread between a
/// blocking fence wait and the GPU submission. The context is the address of
/// the borrowed predicate that present_nvtegra/present keep alive for that
/// same synchronous call.
unsafe extern "C" fn stale_trampoline(context: *const c_void) -> bool {
    // SAFETY: libnx never invokes the probe off-thread or after return. The
    // cast reconstructs the &dyn Fn the caller stored at this address.
    let stale = unsafe { &*(context as *const &dyn Fn() -> bool) };
    stale()
}

/// Holds the default window across partial opens and renderer teardown.
struct Display {
    release: bool,
}

impl Display {
    fn acquire() -> Result<Self, Error> {
        // SAFETY: libnx initializes thread handles before app entry. Only the main
        // thread may read or change the default window owner.
        if Renderer::recover_display() && unsafe { ffi::artemis_claim_window() } {
            Ok(Self { release: true })
        } else {
            Err(Error::DisplayBusy)
        }
    }
}

impl Drop for Display {
    fn drop(&mut self) {
        // SAFETY: Only the main thread can acquire this guard. Renderer is !Send.
        if self.release {
            unsafe { ffi::artemis_release_window() };
        }
    }
}

/// The renderer must be opened, used and dropped on the libnx main thread.
/// Drop and reopen when the video resolution or docking state changes.
pub struct Renderer {
    handle: NonNull<c_void>,
    geometry: Geometry,
    filters: Filters,
    trace_tag: TraceTag,
    failed: bool,
    display: Display,
}

impl Renderer {
    /// Call on the main thread after dropping a failed renderer. Returns false
    /// while a GPU timeout still prevents reusing the window.
    /// In that state keep console output suspended and poll again from the
    /// applet loop. Opening another renderer also checks for a late fence.
    pub fn recover_display() -> bool {
        // SAFETY: libnx initializes these handles before application entry.
        if unsafe { ffi::threadGetCurHandle() != ffi::envGetMainThreadHandle() } {
            return false;
        }
        let handle = QUARANTINE.load(Ordering::Relaxed);
        if handle.is_null() {
            // A display may be idle without a console during direct handoff.
            return unsafe { ffi::artemis_window_available() };
        }
        // SAFETY: only this thread uses the quarantine slot. Failed close
        // retains full ownership there. Never wait a second time on a stall.
        if !unsafe { ffi::ar_video_close(handle, 0) } {
            return false;
        }
        QUARANTINE.store(std::ptr::null_mut(), Ordering::Relaxed);
        // SAFETY: the swapchain has released its window and no other renderer
        // can open until this guard releases it.
        unsafe { ffi::artemis_release_window() }
    }

    pub fn open(source: Size, docked: bool) -> Result<Self, Error> {
        Self::open_buffered(source, docked, false)
    }

    /// `triple` selects three swapchain images and swap interval 0, so a newer
    /// picture can replace a queued one. The client uses it unless disabled.
    pub fn open_buffered(source: Size, docked: bool, triple: bool) -> Result<Self, Error> {
        let geometry = Geometry::new(source, docked)?;
        let display = Display::acquire()?;
        let screen = geometry.screen();
        let shaders = SHADERS.map(|shader| Shader {
            data: shader.as_ptr(),
            len: shader.len() as u32,
        });
        // SAFETY: dimensions are positive, bounded by Geometry, and the bundled
        // DKSH blobs are static. Native open cleans up partial allocations on error.
        let ptr = unsafe {
            ffi::ar_video_open(
                source.width as u32,
                source.height as u32,
                screen.width as u32,
                screen.height as u32,
                shaders.as_ptr(),
                shaders.len() as u32,
                triple,
            )
        };
        Ok(Self {
            handle: NonNull::new(ptr).ok_or(Error::Device)?,
            geometry,
            filters: Filters::default(),
            trace_tag: TraceTag::default(),
            failed: false,
            display,
        })
    }

    pub fn geometry(&self) -> Geometry {
        self.geometry
    }

    /// Reserve the next display image before the decoder's final snapshot.
    /// An interrupted draw can reuse the reservation until submit or close.
    pub fn prepare_frame(&mut self, overlap: bool) -> Result<(), Error> {
        self.prepare_for_selection(overlap, false)
    }

    /// Presentation owner only. The ordinary retirement still owns the pin.
    pub fn trial_ready(&mut self) -> Result<bool, Error> {
        if self.failed {
            return Err(Error::Device);
        }
        // SAFETY: live renderer with exclusive access, no borrowed objects escape.
        match unsafe { ffi::ar_video_trial_ready(self.handle.as_ptr()) } {
            0 => Ok(false),
            1 => Ok(true),
            _ => {
                self.failed = true;
                Err(Error::Device)
            }
        }
    }

    /// A diagnostic requires the reservation to actually take place.
    pub fn reserve_next_image(&mut self) -> Result<u8, Error> {
        self.try_reserve_next_image()?
            .map(|(slot, _)| slot)
            .ok_or(Error::Device)
    }

    /// Dequeue after Present without retiring either command slot. None means
    /// the preconditions did not hold. The next draw still prepares normally.
    pub fn try_reserve_next_image(&mut self) -> Result<Option<(u8, u64)>, Error> {
        if self.failed {
            return Err(Error::Device);
        }
        // SAFETY: the live main-thread renderer owns the reservation and
        // its fence until submission or close. Neither command slot changes.
        match unsafe { ffi::ar_video_reserve_next_image(self.handle.as_ptr()) } {
            -2 => Ok(None),
            image @ 0..=2 => {
                // SAFETY: read the two saved timestamps only after a successful dequeue.
                let ns = unsafe { ffi::ar_video_reservation_delay_ns(self.handle.as_ptr()) };
                Ok(Some((image as u8, ns)))
            }
            _ => {
                self.failed = true;
                Err(Error::Device)
            }
        }
    }

    pub fn pending_post(&self) -> bool {
        // SAFETY: only reads main-thread slot metadata. No GPU polling.
        !self.failed && unsafe { ffi::ar_video_pending_post(self.handle.as_ptr()) }
    }

    /// Leave image acquisition after selection for paced holds and mixed rates.
    pub fn retire_post(&mut self) -> Result<(), Error> {
        // SAFETY: same exclusive owner and quarantine rule as prepare_frame.
        if self.failed || !unsafe { ffi::ar_video_retire_post(self.handle.as_ptr()) } {
            self.failed = true;
            return Err(Error::Device);
        }
        Ok(())
    }

    /// Select the experimental target on the presentation owner. The first
    /// hardware submission after enabling still presents a fresh image.
    pub fn set_in_place(&mut self, enable: bool) -> u64 {
        // SAFETY: exclusively borrowed owner. This only changes CPU state.
        unsafe { ffi::ar_video_in_place(self.handle.as_ptr(), enable) }
    }

    /// Wait for the selected command slot before the second decoder poll.
    /// With overlap enabled the other slot can keep rendering filtered video.
    pub fn prepare_for_selection(&mut self, overlap: bool, early_post: bool) -> Result<(), Error> {
        // SAFETY: this is the unique, main-thread handle. No decoder memory
        // crosses this call. A failed wait retains the renderer for quarantine.
        if self.failed
            || !unsafe { ffi::ar_video_prepare(self.handle.as_ptr(), overlap, early_post) }
        {
            self.failed = true;
            return Err(Error::Device);
        }
        Ok(())
    }

    /// Redraw local UI on black without sampling a retired decoder surface.
    pub fn present_overlay(&mut self, stale: &dyn Fn() -> bool) -> Result<Submission, Error> {
        let tag = std::mem::take(&mut self.trace_tag);
        self.prepare_frame(false)?;
        let context: &dyn Fn() -> bool = stale;
        // SAFETY: a null plan selects clear + composite. Native code will
        // never read either plane or retain this synchronous callback.
        match unsafe {
            ffi::ar_video_present(
                self.handle.as_ptr(),
                core::ptr::null(),
                core::ptr::null(),
                core::ptr::null(),
                stale_trampoline,
                core::ptr::addr_of!(context) as *const c_void,
                tag,
            )
        } {
            1 => Ok(Submission::Drawn),
            2 => Ok(Submission::Stale),
            _ => {
                self.failed = true;
                Err(Error::Device)
            }
        }
    }

    /// Read once immediately after a successful present. This never waits
    /// for a fence. GPU times come from the most recently retired sample.
    pub fn timings(&self) -> Timings {
        let mut raw = RawTimings::default();
        // SAFETY: the main-thread renderer owns this live handle. The shim
        // synchronously copies only CPU-side data to the repr(C) output.
        unsafe { ffi::ar_video_timings(self.handle.as_ptr(), &mut raw) };
        raw.into()
    }

    /// Read immediately after Submission::Drawn. The last queue response
    /// reported more than one pending buffer. This is a cached hint, not a
    /// live queue depth or evidence of scanout. Unavailable breaks the sample.
    pub fn consumer_running_behind(&self) -> Option<bool> {
        if self.failed {
            return None;
        }
        // SAFETY: this renderer exclusively owns the main-thread window.
        // The shim reads CPU fields only, without any IPC or fence polling.
        match unsafe { ffi::ar_video_consumer_running_behind(self.handle.as_ptr()) } {
            0 => Some(false),
            1 => Some(true),
            _ => None,
        }
    }

    /// Swapchain image used by the last submission. Reads CPU state only.
    pub fn last_image(&self) -> Option<u8> {
        if self.failed {
            return None;
        }
        // SAFETY: this live handle belongs to the main-thread renderer. The
        // shim returns one cached integer without querying the display.
        u8::try_from(unsafe { ffi::ar_video_last_image(self.handle.as_ptr()) }).ok()
    }

    /// Start a new capture with submission IDs beginning at one. Previous
    /// draws can still retire normally, but cannot contribute trace rows.
    pub fn begin_gpu_trace(&mut self) {
        self.trace_tag = TraceTag::default();
        // SAFETY: the live main-thread renderer owns all trace metadata.
        // No GPU commands, waits or changes to reserved images are involved.
        unsafe { ffi::ar_video_begin_gpu_trace(self.handle.as_ptr()) };
    }

    /// Attach one diagnostic marker to the next draw, including a software
    /// fallback for the same picture. Zero disables the tag. Other kinds
    /// identify fresh (1), retained (2), refill (3), overlay (4) and restore (5).
    pub fn trace_submission(&mut self, frame: i64, kind: i64) {
        self.trace_tag = TraceTag { frame, kind };
    }

    /// Pop an already retired submission. No additional GPU waits or reports.
    /// At most once a second this also brackets a GPU clock read with CPU ticks.
    pub fn take_gpu_trace(&self) -> Option<[i64; 20]> {
        let mut row = [0; crate::GPU_TRACE_COLUMNS.len()];
        // SAFETY: The live main-thread renderer owns the small completed FIFO.
        // The native function fills exactly one row and keeps no pointer to it.
        unsafe { ffi::ar_video_take_gpu_trace(self.handle.as_ptr(), &mut row) }.then_some(row)
    }

    /// Applies to the next frame on both packed and direct NVTEGRA paths.
    /// Changing filters never changes the active stream profile.
    pub fn set_filters(&mut self, filters: Filters) {
        self.filters = filters;
    }

    /// Set a tightly packed straight-alpha RGBA8 overlay for subsequent
    /// frames. The full canvas is scaled to the screen after all video effects,
    /// independently of video cropping and rotation. Call only when it changes.
    /// The buffer may be reused immediately after return. None clears the layer.
    pub fn set_overlay(
        &mut self,
        rgba: Option<&[u8]>,
        width: u32,
        height: u32,
    ) -> Result<(), Error> {
        self.upload_layer(rgba, width, height, [0, 0, width, height], None)
    }

    /// Upload a full, native-resolution dashboard canvas. The two nonzero
    /// revisions name the menu and live panel. Reuse one only while its
    /// pixels are unchanged. Everything outside them must never change.
    pub fn set_dashboard(
        &mut self,
        pixels: &[u8],
        width: u32,
        height: u32,
        revisions: [u64; 2],
    ) -> Result<(), Error> {
        let full = [0, 0, width, height];
        self.upload_layer(Some(pixels), width, height, full, Some(revisions))
    }

    /// Replace the layer with one badge from a full RGBA8 canvas.
    /// Bounds are [x, y, width, height]. Everything outside is transparent.
    pub fn set_badge(
        &mut self,
        pixels: &[u8],
        w: u32,
        h: u32,
        bounds: [u32; 4],
    ) -> Result<(), Error> {
        self.upload_layer(Some(pixels), w, h, bounds, None)
    }

    fn upload_layer(
        &mut self,
        rgba: Option<&[u8]>,
        width: u32,
        height: u32,
        [x, y, w, h]: [u32; 4],
        dashboard: Option<[u64; 2]>,
    ) -> Result<(), Error> {
        if self.failed {
            return Err(Error::Device);
        }
        let screen = self.geometry.screen();
        let sw = screen.width as u32;
        let sh = screen.height as u32;
        if dashboard.is_some_and(|revisions| {
            revisions.contains(&0)
                || rgba.is_none()
                || (width, height) != (sw, sh)
                || [x, y, w, h] != [0, 0, sw, sh]
        }) {
            return Err(Error::InvalidOverlay);
        }
        let mut dst = [0; 4];
        let mut stride = 0;
        let ptr = if let Some(bytes) = rgba {
            if !(1..=1920).contains(&width)
                || !(1..=1080).contains(&height)
                || bytes.len() != (width * height * 4) as usize
                || !(1..=width).contains(&w)
                || !(1..=height).contains(&h)
                || x > width - w
                || y > height - h
            {
                return Err(Error::InvalidOverlay);
            }
            let left = x * sw / width;
            let top = y * sh / height;
            dst = [
                left,
                top,
                ((x + w) * sw).div_ceil(width) - left,
                ((y + h) * sh).div_ceil(height) - top,
            ];
            stride = width * 4;
            bytes[((y * width + x) * 4) as usize..].as_ptr()
        } else {
            std::ptr::null()
        };
        // SAFETY: checked canvas and crop bound every strided read. Native copies
        // the destination rectangle, revisions and pixels before returning.
        match unsafe {
            ffi::ar_video_overlay(
                self.handle.as_ptr(),
                ptr,
                stride,
                dst.as_ptr(),
                w,
                h,
                dashboard
                    .as_ref()
                    .map_or(std::ptr::null(), std::ptr::from_ref),
            )
        } {
            1 => Ok(()),
            0 => Err(Error::OverlayUnavailable),
            _ => {
                self.failed = true;
                Err(Error::Device)
            }
        }
    }

    /// Sample a block-linear NVTEGRA frame directly. Submission::Fallback asks
    /// the caller to fall back to Frame::to_nv12. The native renderer keeps a
    /// decoded surface pinned until its GPU work has completed. The stale
    /// probe is re-evaluated by C after every blocking fence wait and returns
    /// Submission::Stale without submitting an obsolete picture.
    #[cfg(not(test))]
    pub fn present_nvtegra(
        &mut self,
        frame: &artemis_decoder::ffmpeg::Frame,
        force_full: bool,
        mode: ScaleMode,
        transform: DisplayTransform,
        stale: &dyn Fn() -> bool,
    ) -> Result<Submission, Error> {
        let tag = std::mem::take(&mut self.trace_tag);
        if self.failed {
            return Err(Error::Device);
        }
        let size = self.geometry.source();
        if frame.width() != size.width as usize || frame.height() != size.height as usize {
            return Err(Error::InvalidDimensions);
        }
        let mut mapping = Mapping::default();
        // SAFETY: frame owns the AVFrame for both calls. The native query checks
        // the hardware format and backing references before filling metadata.
        if !frame.hardware() || !unsafe { ffi::ar_video_mapping(frame.as_ptr(), &mut mapping) } {
            self.trace_tag = tag;
            return Ok(Submission::Fallback);
        }
        let Some(offset) = mapping.chroma_offset(self.geometry) else {
            self.trace_tag = tag;
            return Ok(Submission::Fallback);
        };
        let color = frame.color(force_full).transform();
        let draw = FramePlan::new(
            self.geometry,
            self.filters,
            mode,
            transform,
            color.matrix,
            color.offset,
        )?;
        // SAFETY: the checked offset and dimensions describe this same frame.
        // C additionally checks both DK image extents before binding any storage.
        // The probe context outlives this synchronous call.
        let context: &dyn Fn() -> bool = stale;
        match unsafe {
            ffi::ar_video_present_nvtegra(
                self.handle.as_ptr(),
                frame.as_ptr(),
                offset,
                &draw,
                stale_trampoline,
                core::ptr::addr_of!(context) as *const c_void,
                tag,
            )
        } {
            1 => Ok(Submission::Drawn),
            0 => {
                self.trace_tag = tag;
                Ok(Submission::Fallback)
            }
            2 => Ok(Submission::Stale),
            _ => {
                self.failed = true;
                Err(Error::Device)
            }
        }
    }

    /// Upload tightly packed NV12. Plane bytes are copied before return. A device
    /// error is terminal for this instance, including a fence wait timeout. C
    /// re-evaluates the stale probe after every blocking fence wait and returns
    /// Submission::Stale without uploading or submitting an obsolete picture.
    #[allow(clippy::too_many_arguments)]
    pub fn present(
        &mut self,
        y: &[u8],
        uv: &[u8],
        matrix: [[f32; 3]; 3],
        offset: [f32; 3],
        mode: ScaleMode,
        transform: DisplayTransform,
        stale: &dyn Fn() -> bool,
    ) -> Result<Submission, Error> {
        let tag = std::mem::take(&mut self.trace_tag);
        if self.failed {
            return Err(Error::Device);
        }
        self.geometry.validate(y, uv)?;
        let draw = FramePlan::new(self.geometry, self.filters, mode, transform, matrix, offset)?;
        // SAFETY: handle is unique and live, plane sizes match the native allocation.
        // C copies both planes and the uniform bytes. No input pointers escape.
        // The probe context outlives this synchronous call.
        let context: &dyn Fn() -> bool = stale;
        match unsafe {
            ffi::ar_video_present(
                self.handle.as_ptr(),
                y.as_ptr(),
                uv.as_ptr(),
                &draw,
                stale_trampoline,
                core::ptr::addr_of!(context) as *const c_void,
                tag,
            )
        } {
            1 => Ok(Submission::Drawn),
            2 => Ok(Submission::Stale),
            _ => {
                self.failed = true;
                Err(Error::Device)
            }
        }
    }
}

impl Drop for Renderer {
    fn drop(&mut self) {
        // SAFETY: this is the unique live handle. If the GPU hasn't retired
        // its commands, keep every allocation and the window together.
        let timeout = if self.failed { 0 } else { 1_000_000_000 };
        let handle = self.handle.as_ptr();
        if !unsafe { ffi::ar_video_close(handle, timeout) } {
            self.display.release = false;
            QUARANTINE.store(handle, Ordering::Relaxed);
        }
    }
}

#[cfg(test)]
#[allow(non_snake_case)]
mod ffi {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, AtomicUsize, Ordering::SeqCst};

    use std::sync::Mutex;
    static SESSION: Mutex<()> = Mutex::new(());
    static OVERLAY: Mutex<Vec<u8>> = Mutex::new(Vec::new());
    static DASHBOARD: Mutex<Option<[u64; 2]>> = Mutex::new(None);
    static WINDOW_FREE: AtomicBool = AtomicBool::new(true);
    static RELEASE_FAIL: AtomicBool = AtomicBool::new(false);
    static OPEN: AtomicBool = AtomicBool::new(false);
    static SIGNALED: AtomicBool = AtomicBool::new(true);
    static EXPECTED_WAIT: AtomicI64 = AtomicI64::new(0);
    static FRAME_HELD: AtomicBool = AtomicBool::new(false);
    static FAIL: AtomicBool = AtomicBool::new(true);
    static CALLS: AtomicUsize = AtomicUsize::new(0);
    static CONSUMER_BEHIND: AtomicBool = AtomicBool::new(false);
    // Simulated retire fence delay for the next present. One-shot so a stale
    // test never leaks its wait into the following assertions.
    static PRESENT_DELAY_MS: AtomicU64 = AtomicU64::new(0);
    static TRACE: Mutex<Option<[i64; 20]>> = Mutex::new(None);

    pub unsafe fn threadGetCurHandle() -> u32 {
        1
    }
    pub unsafe fn envGetMainThreadHandle() -> u32 {
        1
    }
    pub unsafe fn artemis_claim_window() -> bool {
        WINDOW_FREE.swap(false, SeqCst)
    }
    pub unsafe fn artemis_window_available() -> bool {
        WINDOW_FREE.load(SeqCst)
    }
    pub unsafe fn artemis_release_window() -> bool {
        assert!(!OPEN.load(SeqCst));
        if RELEASE_FAIL.load(SeqCst) {
            return false;
        }
        assert!(!WINDOW_FREE.swap(true, SeqCst));
        true
    }
    pub unsafe fn ar_video_open(
        w: u32,
        h: u32,
        sw: u32,
        sh: u32,
        _: *const Shader,
        count: u32,
        _: bool,
    ) -> *mut c_void {
        assert_eq!(count, 7);
        assert!(!WINDOW_FREE.load(SeqCst));
        assert_eq!((w, h, sw, sh), (2, 2, 1280, 720));
        if FAIL.load(SeqCst) {
            return std::ptr::null_mut();
        }
        assert!(!OPEN.swap(true, SeqCst));
        NonNull::dangling().as_ptr()
    }
    pub unsafe fn ar_video_close(_: *mut c_void, timeout_ns: i64) -> bool {
        assert!(OPEN.load(SeqCst));
        assert!(!WINDOW_FREE.load(SeqCst));
        if !SIGNALED.load(SeqCst) {
            assert_eq!(timeout_ns, EXPECTED_WAIT.swap(0, SeqCst));
            return false;
        }
        OVERLAY.lock().unwrap().clear();
        FRAME_HELD.store(false, SeqCst);
        OPEN.store(false, SeqCst);
        true
    }
    pub unsafe fn ar_video_overlay(
        _: *mut c_void,
        ptr: *const u8,
        stride: u32,
        dst: *const u32,
        w: u32,
        h: u32,
        dashboard: *const [u64; 2],
    ) -> i32 {
        assert!(OPEN.load(SeqCst));
        // SAFETY: null or the caller's live pair of revisions.
        *DASHBOARD.lock().unwrap() = unsafe { dashboard.as_ref() }.copied();
        let mut image = OVERLAY.lock().unwrap();
        image.clear();
        if !ptr.is_null() {
            if FAIL.load(SeqCst) {
                return 0;
            }
            // SAFETY: the renderer checks the rectangle and every row.
            unsafe {
                assert!(*dst.add(2) > 0 && *dst.add(3) > 0);
                for row in 0..h {
                    image.extend_from_slice(std::slice::from_raw_parts(
                        ptr.add((row * stride) as usize),
                        (w * 4) as usize,
                    ));
                }
            }
        }
        1
    }
    pub unsafe fn ar_video_in_place(_: *mut c_void, _: bool) -> u64 {
        0
    }
    pub unsafe fn ar_video_prepare(_: *mut c_void, _: bool, _: bool) -> bool {
        assert!(OPEN.load(SeqCst));
        !FAIL.load(SeqCst)
    }

    pub unsafe fn ar_video_trial_ready(_: *mut c_void) -> i32 {
        if FAIL.load(SeqCst) {
            -1
        } else {
            1
        }
    }

    pub unsafe fn ar_video_reserve_next_image(_: *mut c_void) -> i32 {
        assert!(OPEN.load(SeqCst));
        if FAIL.load(SeqCst) {
            -1
        } else {
            2
        }
    }

    pub unsafe fn ar_video_reservation_delay_ns(_: *const c_void) -> u64 {
        8_000
    }

    pub unsafe fn ar_video_pending_post(_: *const c_void) -> bool {
        OPEN.load(SeqCst)
    }

    pub unsafe fn ar_video_retire_post(_: *mut c_void) -> bool {
        assert!(OPEN.load(SeqCst));
        !FAIL.load(SeqCst)
    }

    pub unsafe fn ar_video_present(
        _: *mut c_void,
        _: *const u8,
        _: *const u8,
        plan: *const FramePlan,
        stale: unsafe extern "C" fn(*const c_void) -> bool,
        context: *const c_void,
        tag: TraceTag,
    ) -> i32 {
        assert!(OPEN.load(SeqCst));
        // Simulate a retire fence that outlives the caller's last check. The
        // probe runs only after this wait, exactly as native code does.
        let delay = PRESENT_DELAY_MS.swap(0, SeqCst);
        if delay > 0 {
            std::thread::sleep(std::time::Duration::from_millis(delay));
        }
        // SAFETY: the caller always passes a live probe and keeps the
        // predicate alive for this synchronous call.
        if unsafe { stale(context) } {
            return 2;
        }
        FRAME_HELD.store(!plan.is_null(), SeqCst);
        CALLS.fetch_add(1, SeqCst);
        if FAIL.load(SeqCst) {
            0
        } else {
            if tag.kind != 0 {
                let mut row = [0; 20];
                row[..3].copy_from_slice(&[1, tag.frame, tag.kind]);
                *TRACE.lock().unwrap() = Some(row);
            }
            1
        }
    }

    pub unsafe fn ar_video_begin_gpu_trace(_: *mut c_void) {
        assert!(OPEN.load(SeqCst));
        *TRACE.lock().unwrap() = None;
    }

    pub unsafe fn ar_video_take_gpu_trace(_: *mut c_void, out: *mut [i64; 20]) -> bool {
        assert!(OPEN.load(SeqCst));
        let Some(row) = TRACE.lock().unwrap().take() else {
            return false;
        };
        // SAFETY: synchronous write to the caller's full trace row.
        unsafe { *out = row };
        true
    }

    #[test]
    fn trace_restart_discards_completed_rows_and_unsubmitted_tags() {
        let _session = SESSION.lock().unwrap();
        FAIL.store(false, SeqCst);
        let mut renderer = Renderer::open(Size::new(2, 2), false).unwrap();
        renderer.trace_submission(71, 1);
        assert_eq!(renderer.present_overlay(&|| false), Ok(Submission::Drawn));
        renderer.trace_submission(72, 2);
        let calls = CALLS.load(SeqCst);
        renderer.begin_gpu_trace();
        assert_eq!(CALLS.load(SeqCst), calls);
        assert!(renderer.take_gpu_trace().is_none());
        assert_eq!(renderer.present_overlay(&|| false), Ok(Submission::Drawn));
        assert!(renderer.take_gpu_trace().is_none());
        renderer.trace_submission(73, 1);
        assert_eq!(renderer.present_overlay(&|| false), Ok(Submission::Drawn));
        assert_eq!(&renderer.take_gpu_trace().unwrap()[..3], &[1, 73, 1]);
    }

    #[test]
    fn trace_tags_are_one_shot_even_on_stale_submissions() {
        let _session = SESSION.lock().unwrap();
        FAIL.store(false, SeqCst);
        let mut renderer = Renderer::open(Size::new(2, 2), false).unwrap();
        renderer.trace_submission(71, 3);
        assert_eq!(renderer.present_overlay(&|| false), Ok(Submission::Drawn));
        assert_eq!(&renderer.take_gpu_trace().unwrap()[..3], &[1, 71, 3]);
        assert!(renderer.take_gpu_trace().is_none());
        renderer.trace_submission(72, 2);
        assert_eq!(renderer.present_overlay(&|| true), Ok(Submission::Stale));
        assert_eq!(renderer.present_overlay(&|| false), Ok(Submission::Drawn));
        assert!(renderer.take_gpu_trace().is_none());
        renderer.trace_submission(73, 1);
        renderer.trace_submission(0, 0);
        assert_eq!(renderer.present_overlay(&|| false), Ok(Submission::Drawn));
        assert!(renderer.take_gpu_trace().is_none());
    }

    pub unsafe fn ar_video_timings(_: *mut c_void, out: *mut RawTimings) {
        assert!(OPEN.load(SeqCst));
        // SAFETY: the caller supplies a writable RawTimings value.
        unsafe {
            (*out).direct = 1;
            (*out).submit_ns = 31_000;
        }
    }

    pub unsafe fn ar_video_last_image(_: *const c_void) -> i32 {
        0
    }

    pub unsafe fn ar_video_consumer_running_behind(_: *const c_void) -> i32 {
        assert!(OPEN.load(SeqCst));
        i32::from(CONSUMER_BEHIND.load(SeqCst))
    }

    #[test]
    fn consumer_hint_reads_cached_response_and_ignores_failed_renderer() {
        let _session = SESSION.lock().unwrap();
        FAIL.store(false, SeqCst);
        let mut renderer = Renderer::open(Size::new(2, 2), false).unwrap();
        let calls = CALLS.load(SeqCst);
        assert_eq!(renderer.present_overlay(&|| false), Ok(Submission::Drawn));
        assert_eq!(renderer.consumer_running_behind(), Some(false));
        CONSUMER_BEHIND.store(true, SeqCst);
        assert_eq!(renderer.present_overlay(&|| false), Ok(Submission::Drawn));
        assert_eq!(renderer.consumer_running_behind(), Some(true));
        assert_eq!(CALLS.load(SeqCst), calls + 2);
        FAIL.store(true, SeqCst);
        assert_eq!(renderer.prepare_frame(true), Err(Error::Device));
        assert_eq!(renderer.consumer_running_behind(), None);
        CONSUMER_BEHIND.store(false, SeqCst);
        FAIL.store(false, SeqCst);
    }

    #[test]
    fn early_reservation_does_not_submit_and_failure_stops_the_renderer() {
        let _session = SESSION.lock().unwrap();
        FAIL.store(false, SeqCst);
        let mut renderer = Renderer::open_buffered(Size::new(2, 2), false, true).unwrap();
        assert_eq!(renderer.present_overlay(&|| false), Ok(Submission::Drawn));
        let calls = CALLS.load(SeqCst);
        assert_eq!(renderer.trial_ready(), Ok(true));
        assert_eq!(renderer.reserve_next_image(), Ok(2));
        assert_eq!(renderer.last_image(), Some(0));
        renderer.prepare_frame(true).unwrap();
        assert_eq!(CALLS.load(SeqCst), calls);
        assert_eq!(renderer.present_overlay(&|| false), Ok(Submission::Drawn));
        FAIL.store(true, SeqCst);
        assert_eq!(renderer.reserve_next_image(), Err(Error::Device));
        FAIL.store(false, SeqCst);
        assert_eq!(renderer.reserve_next_image(), Err(Error::Device));
        assert_eq!(renderer.prepare_frame(true), Err(Error::Device));
        assert_eq!(CALLS.load(SeqCst), calls + 1);
    }

    #[test]
    fn failed_shared_wait_also_stops_future_preparation() {
        let _session = SESSION.lock().unwrap();
        FAIL.store(false, SeqCst);
        let mut renderer = Renderer::open(Size::new(2, 2), false).unwrap();
        assert!(renderer.pending_post());
        FAIL.store(true, SeqCst);
        assert_eq!(renderer.retire_post(), Err(Error::Device));
        FAIL.store(false, SeqCst);
        assert!(!renderer.pending_post());
        assert_eq!(renderer.prepare_frame(true), Err(Error::Device));
    }

    #[test]
    fn failed_preparation_is_terminal_and_does_not_submit() {
        let _session = SESSION.lock().unwrap();
        FAIL.store(false, SeqCst);
        let mut renderer = Renderer::open(Size::new(2, 2), false).unwrap();
        let calls = CALLS.load(SeqCst);
        renderer.prepare_frame(false).unwrap();
        FAIL.store(true, SeqCst);
        assert_eq!(
            renderer.prepare_for_selection(true, true),
            Err(Error::Device)
        );
        FAIL.store(false, SeqCst);
        assert_eq!(renderer.prepare_frame(false), Err(Error::Device));
        assert_eq!(CALLS.load(SeqCst), calls);
    }

    #[test]
    fn cpu_upload_can_still_use_the_direct_shader() {
        let _session = SESSION.lock().unwrap();
        FAIL.store(false, SeqCst);
        let mut renderer = Renderer::open(Size::new(2, 2), false).unwrap();
        renderer
            .present(
                &[0; 4],
                &[0; 2],
                [[0.; 3]; 3],
                [0.; 3],
                ScaleMode::Fit,
                DisplayTransform::default(),
                &|| false,
            )
            .unwrap();
        let timing = renderer.timings();
        assert!(timing.direct);
        assert_eq!(timing.gpu_submit_us, Some(31));
        assert_eq!(timing.passes.gpu_us, None);
    }

    #[test]
    fn display_ownership_and_error_recovery() {
        let _session = SESSION.lock().unwrap();
        CALLS.store(0, SeqCst);
        FAIL.store(true, SeqCst);
        let open = || Renderer::open(Size::new(2, 2), false);
        assert!(matches!(open(), Err(Error::Device)));
        assert!(WINDOW_FREE.load(SeqCst));
        FAIL.store(false, SeqCst);
        let mut renderer = open().unwrap();
        assert!(matches!(open(), Err(Error::DisplayBusy)));
        renderer.set_filters(crate::profile_filters(2, true, 0.35, true, 4.));
        let mut present = |uv: &[u8]| {
            renderer.present(
                &[0; 4],
                uv,
                [[0.; 3]; 3],
                [0.; 3],
                ScaleMode::Fit,
                DisplayTransform::default(),
                &|| false,
            )
        };
        assert_eq!(present(&[]), Err(Error::InvalidPlanes));
        assert_eq!(present(&[0; 2]), Ok(Submission::Drawn));
        FAIL.store(true, SeqCst);
        assert_eq!(present(&[0; 2]), Err(Error::Device));
        assert_eq!(present(&[0; 2]), Err(Error::Device));
        assert_eq!(CALLS.load(SeqCst), 2);
        SIGNALED.store(false, SeqCst);
        drop(renderer);
        assert!(!Renderer::recover_display());
        assert!(matches!(open(), Err(Error::DisplayBusy)));
        assert!(OPEN.load(SeqCst));
        assert!(FRAME_HELD.load(SeqCst));
        assert!(!WINDOW_FREE.load(SeqCst));

        SIGNALED.store(true, SeqCst);
        assert!(Renderer::recover_display());
        assert!(Renderer::recover_display());
        assert!(!OPEN.load(SeqCst));
        assert!(!FRAME_HELD.load(SeqCst));
        assert!(WINDOW_FREE.load(SeqCst));
        FAIL.store(false, SeqCst);
        drop(open().unwrap());
        assert!(WINDOW_FREE.load(SeqCst));
    }

    #[test]
    fn search_reopens_triple_buffered_display_without_overlapping_images() {
        let _session = SESSION.lock().unwrap();
        FAIL.store(false, SeqCst);
        SIGNALED.store(true, SeqCst);
        for _ in 0..14 {
            let mut renderer = Renderer::open_buffered(Size::new(2, 2), false, true).unwrap();
            renderer
                .present(
                    &[0; 4],
                    &[0; 2],
                    [[0.; 3]; 3],
                    [0.; 3],
                    ScaleMode::Fit,
                    DisplayTransform::default(),
                    &|| false,
                )
                .unwrap();
            drop(renderer);
            assert!(Renderer::recover_display());
            assert!(!OPEN.load(SeqCst));
            assert!(!FRAME_HELD.load(SeqCst));
        }
    }

    #[test]
    fn reconnect_waits_for_the_last_successfully_submitted_frame() {
        let _session = SESSION.lock().unwrap();
        let open = || Renderer::open(Size::new(2, 2), false);
        FAIL.store(false, SeqCst);
        let mut renderer = open().unwrap();
        renderer
            .present(
                &[0; 4],
                &[0; 2],
                [[0.; 3]; 3],
                [0.; 3],
                ScaleMode::Fit,
                DisplayTransform::default(),
                &|| false,
            )
            .unwrap();
        // A normal disconnect waits once. Reconnect must only poll the fence.
        EXPECTED_WAIT.store(1_000_000_000, SeqCst);
        SIGNALED.store(false, SeqCst);
        drop(renderer);
        assert!(matches!(open(), Err(Error::DisplayBusy)));
        assert!(FRAME_HELD.load(SeqCst));
        assert!(!WINDOW_FREE.load(SeqCst));

        SIGNALED.store(true, SeqCst);
        let next = open().unwrap();
        assert!(!FRAME_HELD.load(SeqCst));
        assert!(!WINDOW_FREE.load(SeqCst));
        drop(next);
        assert!(WINDOW_FREE.load(SeqCst));
    }

    #[test]
    fn a_disconnect_during_the_fence_wait_prevents_a_stale_submission() {
        let _session = SESSION.lock().unwrap();
        FAIL.store(false, SeqCst);
        let mut renderer = Renderer::open(Size::new(2, 2), false).unwrap();
        let calls = CALLS.load(SeqCst);
        FRAME_HELD.store(false, SeqCst);
        // The generation is invalidated while a delayed retire still blocks.
        // The probe is only re-evaluated after the wait, so an obsolete
        // picture must never reach the GPU.
        let stale = AtomicBool::new(false);
        PRESENT_DELAY_MS.store(150, SeqCst);
        let flag = &stale;
        std::thread::scope(|scope| {
            scope.spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(25));
                flag.store(true, SeqCst);
            });
            assert_eq!(
                renderer.present(
                    &[0; 4],
                    &[0; 2],
                    [[0.; 3]; 3],
                    [0.; 3],
                    ScaleMode::Fit,
                    DisplayTransform::default(),
                    &|| flag.load(SeqCst),
                ),
                Ok(Submission::Stale)
            );
        });
        // Zero stale presentations: nothing was submitted or held.
        assert_eq!(CALLS.load(SeqCst), calls);
        assert!(!FRAME_HELD.load(SeqCst));
        // The renderer stays usable: a current picture still submits.
        assert_eq!(
            renderer.present(
                &[0; 4],
                &[0; 2],
                [[0.; 3]; 3],
                [0.; 3],
                ScaleMode::Fit,
                DisplayTransform::default(),
                &|| false,
            ),
            Ok(Submission::Drawn)
        );
        assert_eq!(CALLS.load(SeqCst), calls + 1);
    }

    #[test]
    fn failed_window_release_prevents_reopening_the_display() {
        let _session = SESSION.lock().unwrap();
        FAIL.store(false, SeqCst);
        for delayed in [false, true] {
            let mut renderer = Renderer::open(Size::new(2, 2), false).unwrap();
            renderer.failed = delayed;
            RELEASE_FAIL.store(true, SeqCst);
            SIGNALED.store(!delayed, SeqCst);
            drop(renderer);
            SIGNALED.store(true, SeqCst);
            assert!(!Renderer::recover_display());
            assert!(!Renderer::recover_display());
            assert!(!OPEN.load(SeqCst));
            RELEASE_FAIL.store(false, SeqCst);
            assert!(unsafe { artemis_release_window() });
        }
    }

    #[test]
    fn dashboard_revision_requires_a_complete_native_canvas() {
        let _session = SESSION.lock().unwrap();
        FAIL.store(false, SeqCst);
        let mut r = Renderer::open(Size::new(2, 2), false).unwrap();
        let pixels = vec![42; 1280 * 720 * 4];
        let revision = [u64::from(u32::MAX) + 19, 7];
        r.set_dashboard(&pixels, 1280, 720, revision).unwrap();
        assert_eq!(*DASHBOARD.lock().unwrap(), Some(revision));
        assert_eq!(*OVERLAY.lock().unwrap(), pixels);

        let full = [0, 0, 1280, 720];
        let crop = [0, 0, 640, 720];
        for result in [
            r.upload_layer(None, 1280, 720, full, Some([1, 1])),
            r.upload_layer(Some(&pixels), 1280, 720, crop, Some([1, 1])),
            r.set_dashboard(&pixels[..4], 1, 1, [1, 1]),
            r.set_dashboard(&pixels[..4], 1280, 720, [1, 1]),
            r.set_dashboard(&pixels, u32::MAX, u32::MAX, [1, 1]),
            r.set_dashboard(&pixels, 1280, 720, [1, 0]),
            r.set_dashboard(&pixels, 1280, 720, [0, 1]),
        ] {
            assert_eq!(result, Err(Error::InvalidOverlay));
        }
        assert_eq!(*DASHBOARD.lock().unwrap(), Some(revision));
        assert_eq!(*OVERLAY.lock().unwrap(), pixels);

        r.set_badge(&pixels, 1280, 720, crop).unwrap();
        assert_eq!(*DASHBOARD.lock().unwrap(), None);
        r.set_dashboard(&pixels, 1280, 720, [revision[0], 8])
            .unwrap();
        assert_eq!(*DASHBOARD.lock().unwrap(), Some([revision[0], 8]));
        r.set_overlay(None, 0, 0).unwrap();
        assert_eq!(*DASHBOARD.lock().unwrap(), None);
        assert!(OVERLAY.lock().unwrap().is_empty());
        r.set_overlay(Some(&pixels), 1280, 720).unwrap();
        assert_eq!(*DASHBOARD.lock().unwrap(), None);
    }

    #[test]
    fn overlay_upload_owns_pixels_and_fails_safely() {
        let _session = SESSION.lock().unwrap();
        FAIL.store(false, SeqCst);
        let mut r = Renderer::open(Size::new(2, 2), false).unwrap();
        let mut src = [11, 22, 33, 0, 255, 0, 0, 128, 3, 2, 1, 255];
        let expected = src;
        r.set_overlay(Some(&src), 3, 1).unwrap();
        assert_eq!(r.present_overlay(&|| true), Ok(Submission::Stale));
        assert_eq!(r.present_overlay(&|| false), Ok(Submission::Drawn));
        assert!(!FRAME_HELD.load(SeqCst));
        src.fill(0);
        assert_eq!(*OVERLAY.lock().unwrap(), expected);
        for (width, height) in [
            (0, 1),
            (1, 0),
            (1, 1),
            (4, 1),
            (1921, 1),
            (1, 1081),
            (u32::MAX, u32::MAX),
        ] {
            assert_eq!(
                r.set_overlay(Some(&src), width, height),
                Err(Error::InvalidOverlay)
            );
        }
        assert_eq!(*OVERLAY.lock().unwrap(), expected);
        r.set_overlay(None, 0, 0).unwrap();
        assert!(OVERLAY.lock().unwrap().is_empty());

        FAIL.store(true, SeqCst);
        assert_eq!(
            r.set_overlay(Some(&src), 3, 1),
            Err(Error::OverlayUnavailable)
        );
        FAIL.store(false, SeqCst);
        r.set_overlay(Some(&expected), 3, 1).unwrap();
        SIGNALED.store(false, SeqCst);
        let canvas = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16];
        for bounds in [
            [0, 0, 0, 1],
            [1, 0, 2, 1],
            [0, u32::MAX, 1, 1],
            [0, 0, 1, u32::MAX],
        ] {
            assert_eq!(
                r.set_badge(&canvas, 2, 2, bounds),
                Err(Error::InvalidOverlay)
            );
        }
        assert_eq!(*OVERLAY.lock().unwrap(), expected);
        r.set_badge(&canvas, 2, 2, [1, 0, 1, 2]).unwrap();
        let expected = [5, 6, 7, 8, 13, 14, 15, 16];
        EXPECTED_WAIT.store(1_000_000_000, SeqCst);
        drop(r);
        assert_eq!(*OVERLAY.lock().unwrap(), expected);
        assert!(!Renderer::recover_display());
        SIGNALED.store(true, SeqCst);
        assert!(Renderer::recover_display());
        assert!(OVERLAY.lock().unwrap().is_empty());
    }

    #[test]
    fn validates_nvtegra_video_tile_extents() {
        let width = 1920;
        let g = Geometry::new(Size::new(width, 1080), true).unwrap();
        let base = 4096;
        let offset = 1920 * 1088;
        let map = Mapping {
            base,
            y: base,
            uv: base + offset,
            size: (offset + 1920 * 544).next_multiple_of(4096) as u32,
            pitch: [1920; 2],
        };
        assert_eq!(map.chroma_offset(g), Some(offset as u32));
        for bad in [
            Mapping {
                size: map.size - 4096,
                ..map
            },
            Mapping {
                size: map.size - 1,
                ..map
            },
            Mapping {
                base: base + 1,
                y: base + 1,
                ..map
            },
            Mapping {
                y: base + 64,
                ..map
            },
            Mapping {
                uv: map.uv + 1,
                ..map
            },
            Mapping {
                uv: map.uv - 512,
                ..map
            },
            Mapping {
                uv: base - 512,
                ..map
            },
            Mapping {
                uv: usize::MAX,
                ..map
            },
            Mapping {
                pitch: [3840; 2],
                ..map
            },
        ] {
            assert_eq!(bad.chroma_offset(g), None);
        }
        let handheld = Geometry::new(Size::new(1280, 720), false).unwrap();
        let padded = 1280 * 736;
        let map = Mapping {
            base,
            y: base,
            uv: base + padded,
            size: (padded + 1280 * 368).next_multiple_of(4096) as u32,
            pitch: [1280; 2],
        };
        assert_eq!(map.chroma_offset(handheld), Some(padded as u32));
        let odd = Geometry::new(Size::new(1919, 1080), false).unwrap();
        assert_eq!(map.chroma_offset(odd), None);
    }

    #[test]
    fn embedded_shader_sizes_include_control_and_code() {
        for (index, shader) in SHADERS.iter().copied().enumerate() {
            let stage = u32::from_le_bytes(shader[24..28].try_into().unwrap());
            assert_eq!(stage, u32::from(index != 0));
            assert_eq!(&shader[..4], b"DKSH");
            let control = u32::from_le_bytes(shader[8..12].try_into().unwrap());
            let code = u32::from_le_bytes(shader[12..16].try_into().unwrap());
            assert_eq!(shader.len(), control as usize + code as usize);
            assert_eq!(control % 256, 0);
            assert_eq!(code % 256, 0);
        }
    }
}
