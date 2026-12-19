use super::{DisplayTransform, Draw, Error, Geometry, ScaleMode, Size};
use std::ffi::c_void;
use std::ptr::NonNull;

const VERTEX: &[u8] = include_bytes!("../../../../resources/shaders/basic_vsh.dksh");
const FRAGMENT: &[u8] = include_bytes!("../../../../resources/shaders/texture_fsh.dksh");

#[cfg(not(test))]
mod ffi {
    use super::{c_void, Draw};

    unsafe extern "C" {
        pub fn threadGetCurHandle() -> u32;
        pub fn envGetMainThreadHandle() -> u32;
        pub fn artemis_suspend_console() -> bool;
        pub fn artemis_resume_console();
        pub fn ar_video_open(
            w: u32,
            h: u32,
            screen_w: u32,
            screen_h: u32,
            vs: *const u8,
            vs_size: u32,
            fs: *const u8,
            fs_size: u32,
        ) -> *mut c_void;
        pub fn ar_video_close(handle: *mut c_void);
        pub fn ar_video_present(
            handle: *mut c_void,
            y: *const u8,
            uv: *const u8,
            draw: *const Draw,
        ) -> bool;
    }
}

/// Exclusive access to the application's default window. A suspended console
/// cannot be suspended again, including during a partially failed open.
struct Display;

impl Display {
    fn acquire() -> Result<Self, Error> {
        // SAFETY: libnx initializes thread handles before app entry. Only the main
        // thread may read or change the process-wide console in main.c.
        if unsafe {
            ffi::threadGetCurHandle() == ffi::envGetMainThreadHandle()
                && ffi::artemis_suspend_console()
        } {
            Ok(Self)
        } else {
            Err(Error::DisplayBusy)
        }
    }
}

impl Drop for Display {
    fn drop(&mut self) {
        // SAFETY: Only the main thread can acquire this guard. Renderer is !Send.
        unsafe { ffi::artemis_resume_console() }
    }
}

/// The renderer must be opened, used and dropped on the libnx main thread.
/// Drop and reopen when the video resolution or docking state changes.
pub struct Renderer {
    handle: NonNull<c_void>,
    geometry: Geometry,
    failed: bool,
    _display: Display,
}

impl Renderer {
    pub fn open(source: Size, docked: bool) -> Result<Self, Error> {
        let geometry = Geometry::new(source, docked)?;
        let display = Display::acquire()?;
        let screen = geometry.screen();
        // SAFETY: dimensions are positive, bounded by Geometry, and the bundled
        // DKSH blobs are static. Native open cleans up partial allocations on error.
        let ptr = unsafe {
            ffi::ar_video_open(
                source.width as u32,
                source.height as u32,
                screen.width as u32,
                screen.height as u32,
                VERTEX.as_ptr(),
                VERTEX.len() as u32,
                FRAGMENT.as_ptr(),
                FRAGMENT.len() as u32,
            )
        };
        Ok(Self {
            handle: NonNull::new(ptr).ok_or(Error::Device)?,
            geometry,
            failed: false,
            _display: display,
        })
    }

    pub fn geometry(&self) -> Geometry {
        self.geometry
    }

    /// Upload tightly packed NV12. Plane bytes are copied before return. A device
    /// error is terminal for this instance, including a fence wait timeout.
    pub fn present(
        &mut self,
        y: &[u8],
        uv: &[u8],
        matrix: [[f32; 3]; 3],
        offset: [f32; 3],
        mode: ScaleMode,
        transform: DisplayTransform,
    ) -> Result<(), Error> {
        if self.failed {
            return Err(Error::Device);
        }
        self.geometry.validate(y, uv)?;
        let draw = Draw::new(self.geometry.plan(mode, transform), matrix, offset)?;
        // SAFETY: handle is unique and live, plane sizes match the native allocation.
        // C copies both planes and the uniform bytes. No input pointers escape.
        if unsafe { ffi::ar_video_present(self.handle.as_ptr(), y.as_ptr(), uv.as_ptr(), &draw) } {
            Ok(())
        } else {
            self.failed = true;
            Err(Error::Device)
        }
    }
}

impl Drop for Renderer {
    fn drop(&mut self) {
        // SAFETY: wait for the GPU and release the window before Display::drop.
        unsafe { ffi::ar_video_close(self.handle.as_ptr()) }
    }
}

#[cfg(test)]
#[allow(non_snake_case)]
mod ffi {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};

    static CONSOLE: AtomicBool = AtomicBool::new(true);
    static OPEN: AtomicBool = AtomicBool::new(false);
    static FAIL: AtomicBool = AtomicBool::new(true);
    static CALLS: AtomicUsize = AtomicUsize::new(0);

    pub unsafe fn threadGetCurHandle() -> u32 {
        1
    }
    pub unsafe fn envGetMainThreadHandle() -> u32 {
        1
    }
    pub unsafe fn artemis_suspend_console() -> bool {
        CONSOLE.swap(false, SeqCst)
    }
    pub unsafe fn artemis_resume_console() {
        assert!(!OPEN.load(SeqCst));
        assert!(!CONSOLE.swap(true, SeqCst));
    }
    #[allow(clippy::too_many_arguments)]
    pub unsafe fn ar_video_open(
        w: u32,
        h: u32,
        sw: u32,
        sh: u32,
        _: *const u8,
        _: u32,
        _: *const u8,
        _: u32,
    ) -> *mut c_void {
        assert!(!CONSOLE.load(SeqCst));
        assert_eq!((w, h, sw, sh), (2, 2, 1280, 720));
        if FAIL.load(SeqCst) {
            return std::ptr::null_mut();
        }
        assert!(!OPEN.swap(true, SeqCst));
        NonNull::dangling().as_ptr()
    }
    pub unsafe fn ar_video_close(_: *mut c_void) {
        assert!(OPEN.swap(false, SeqCst));
        assert!(!CONSOLE.load(SeqCst));
    }
    pub unsafe fn ar_video_present(
        _: *mut c_void,
        _: *const u8,
        _: *const u8,
        _: *const Draw,
    ) -> bool {
        assert!(OPEN.load(SeqCst));
        CALLS.fetch_add(1, SeqCst);
        !FAIL.load(SeqCst)
    }

    #[test]
    fn display_ownership_and_error_recovery() {
        let open = || Renderer::open(Size::new(2, 2), false);
        assert!(matches!(open(), Err(Error::Device)));
        assert!(CONSOLE.load(SeqCst));
        FAIL.store(false, SeqCst);
        let mut renderer = open().unwrap();
        assert!(matches!(open(), Err(Error::DisplayBusy)));
        let mut present = |uv: &[u8]| {
            renderer.present(
                &[0; 4],
                uv,
                [[0.; 3]; 3],
                [0.; 3],
                ScaleMode::Fit,
                DisplayTransform::default(),
            )
        };
        assert_eq!(present(&[]), Err(Error::InvalidPlanes));
        assert_eq!(present(&[0; 2]), Ok(()));
        FAIL.store(true, SeqCst);
        assert_eq!(present(&[0; 2]), Err(Error::Device));
        assert_eq!(present(&[0; 2]), Err(Error::Device));
        assert_eq!(CALLS.load(SeqCst), 2);
        drop(renderer);
        assert!(CONSOLE.load(SeqCst));
    }

    #[test]
    fn embedded_shader_sizes_include_control_and_code() {
        for shader in [VERTEX, FRAGMENT] {
            assert_eq!(&shader[..4], b"DKSH");
            let control = u32::from_le_bytes(shader[8..12].try_into().unwrap());
            let code = u32::from_le_bytes(shader[12..16].try_into().unwrap());
            assert_eq!(shader.len(), control as usize + code as usize);
            assert_eq!(control % 256, 0);
            assert_eq!(code % 256, 0);
        }
    }
}
