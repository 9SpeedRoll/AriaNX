//! Only the main thread may own the default window. No console or video
//! surface may be registered while Display is alive.
use crate::{text, Action, Frame, Mode, Page, Renderer, Touch};
use ab_glyph::FontRef;
use std::{
    ffi::{c_char, CString},
    marker::PhantomData,
    rc::Rc,
    sync::atomic::{AtomicBool, Ordering},
};

extern "C" {
    fn ad_main_thread() -> bool;
    fn ad_docked() -> bool;
    fn ad_open(w: u32, h: u32) -> u32;
    fn ad_close();
    fn ad_fonts_open() -> bool;
    fn ad_fonts_close();
    fn ad_font(kind: u32, size: *mut u32) -> *const u8;
    fn ad_touch(x: *mut u32, y: *mut u32, finger: *mut u32) -> i32;
    fn ad_present(rgba: *const u8, w: u32, h: u32) -> u32;
    fn ad_keyboard(
        title: *const c_char,
        initial: *const c_char,
        limit: u32,
        out: *mut u8,
        size: usize,
        accepted: *mut bool,
    ) -> u32;
}

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    WrongThread,
    InUse,
    Libnx(u32),
    InvalidText,
    FrameSizeChanged,
}

static BUSY: AtomicBool = AtomicBool::new(false);

pub struct Display {
    frame: Frame,
    renderer: Renderer,
    touch: Touch,
    clock: std::time::Instant,
    finger: Option<u32>,
    blocked: bool,
    open: bool,
    _main_thread: PhantomData<Rc<()>>,
}

fn mode() -> Mode {
    if unsafe { ad_docked() } {
        Mode::Docked
    } else {
        Mode::Handheld
    }
}

/// A non-transferable share of libnx's pl mapping, independent of Display.
pub(crate) struct Fonts(PhantomData<Rc<()>>);

impl Fonts {
    pub(crate) fn open() -> Option<Self> {
        // ad_fonts_open refuses non-main threads and failed service startup.
        if unsafe { ad_fonts_open() } {
            Some(Self(PhantomData))
        } else {
            None
        }
    }

    fn font(&self, kind: u32) -> Option<FontRef<'_>> {
        let mut len = 0;
        let ptr = unsafe { ad_font(kind, &mut len) };
        if ptr.is_null() || len == 0 {
            return None;
        }
        // SAFETY: libnx supplies a read-only slice. The last Fonts drop
        // unmaps it and clears the native cache. No borrow outlives self.
        FontRef::try_from_slice(unsafe { std::slice::from_raw_parts(ptr, len as usize) }).ok()
    }

    pub(crate) fn raster(&self, c: char, size: usize) -> Option<text::Glyph> {
        // Check PlSharedFontType_KO first for Korean. Avoid loading all
        // three Chinese faces on the first Korean menu or keyboard.
        let order = match c as u32 {
            0x1100..=0x11ff | 0x3130..=0x318f | 0xac00..=0xd7af => [4, 0, 1, 2, 3, 5],
            _ => [0, 1, 2, 3, 4, 5],
        };
        order
            .into_iter()
            .find_map(|kind| text::raster(&self.font(kind)?, c, size))
    }
}

impl Drop for Fonts {
    fn drop(&mut self) {
        unsafe { ad_fonts_close() }
    }
}
impl Display {
    /// Call after applet/HID initialization, with no console attached.
    pub fn new() -> Result<Self, Error> {
        if !unsafe { ad_main_thread() } {
            return Err(Error::WrongThread);
        }
        if BUSY.swap(true, Ordering::Acquire) {
            return Err(Error::InUse);
        }
        let mut display = Self {
            frame: Frame::new(mode()),
            renderer: Renderer::default(),
            touch: Touch::default(),
            clock: std::time::Instant::now(),
            finger: None,
            blocked: false,
            open: false,
            _main_thread: PhantomData,
        };
        display.resize()?;
        Ok(display)
    }
    pub fn mode(&self) -> Mode {
        self.frame.mode
    }
    /// Check each applet iteration, even if input is idle.
    pub fn needs_resize(&self) -> bool {
        !self.open || mode() != self.frame.mode
    }

    fn close(&mut self) {
        if !self.open {
            return;
        }
        self.cancel_touch();
        unsafe { ad_close() }
        self.open = false;
    }

    fn resize(&mut self) -> Result<(), Error> {
        let next = mode();
        if self.open {
            if self.frame.mode == next {
                return Ok(());
            }
            self.close();
        }
        let (w, h) = next.dimensions();
        let rc = unsafe { ad_open(w as u32, h as u32) };
        if rc != 0 {
            return Err(Error::Libnx(rc));
        }
        self.open = true;
        if self.frame.mode != next {
            self.frame = Frame::new(next)
        }
        self.cancel_touch();
        Ok(())
    }

    /// Draw on changes. If a resize fails, no old surface remains registered.
    pub fn present(&mut self, page: &Page) -> Result<(), Error> {
        self.present_with(page, 0, |_| {})
    }

    #[cfg(feature = "stream-startup")]
    pub fn present_startup(
        &mut self,
        start: &mut crate::StreamStart,
        ms: u64,
        connected: bool,
    ) -> Result<(), Error> {
        let resized = self.needs_resize();
        if resized {
            self.resize()?;
        }
        if start.draw(&mut self.renderer, &mut self.frame, ms, connected, resized) {
            Self::upload(&self.frame)?;
        }
        Ok(())
    }

    /// Paint a bounded header over the page before the same framebuffer copy.
    /// Reserve logical pixels on the right. The callback must preserve the mode.
    pub fn present_with(
        &mut self,
        page: &Page,
        reserve: usize,
        draw: impl FnOnce(&mut Frame),
    ) -> Result<(), Error> {
        self.resize()?;
        if page.layout == crate::Layout::Overlay {
            self.frame
                .fill(crate::layout::Rect(0, 0, 1280, 720), crate::canvas::BLACK);
        }
        self.renderer
            .draw_with_header(&mut self.frame, page, reserve);
        let mode = self.frame.mode();
        draw(&mut self.frame);
        if self.frame.mode() != mode {
            self.frame = Frame::new(mode);
            return Err(Error::FrameSizeChanged);
        }
        Self::upload(&self.frame)
    }
    /// Present a stream keyboard. Dock changes can race the caller's mode
    /// sample. Request another draw instead of reading past a smaller frame.
    pub fn present_frame(&mut self, frame: &Frame) -> Result<bool, Error> {
        self.resize()?;
        if self.mode() != frame.mode() {
            return Ok(false);
        }
        self.cancel_touch();
        Self::upload(frame)?;
        Ok(true)
    }

    fn upload(frame: &Frame) -> Result<(), Error> {
        let (w, h) = frame.mode().dimensions();
        // Frame owns w*h*4 tightly packed bytes. libnx copies them synchronously.
        match unsafe { ad_present(frame.rgba().as_ptr(), w as u32, h as u32) } {
            0 => Ok(()),
            rc => Err(Error::Libnx(rc)),
        }
    }

    /// Cancel a gesture when replacing the page or accepting gamepad input.
    pub fn cancel_touch(&mut self) {
        self.touch = Touch::default();
        self.finger = None;
        self.blocked = true;
    }

    pub fn restore_scroll(&self, page: &mut Page) {
        self.touch.apply_scroll(page);
    }

    pub fn poll_touch(&mut self, page: &mut Page) -> Option<Action> {
        let (mut x, mut y, mut finger) = (0, 0, 0);
        let now = self.clock.elapsed().as_millis() as u64;
        match unsafe { ad_touch(&mut x, &mut y, &mut finger) } {
            -1 => None,
            0 => {
                self.finger = None;
                self.blocked = false;
                self.touch.sample_at(page, None, now)
            }
            1 if !self.blocked && self.finger.is_none_or(|prev| prev == finger) => {
                self.finger = Some(finger);
                self.touch
                    .sample_at(page, Some((x as usize, y as usize)), now)
            }
            _ => {
                self.cancel_touch();
                page.stop_scroll()
            }
        }
    }
    /// Button edges take priority over any simultaneous gesture.
    pub fn poll(&mut self, page: &mut Page, down: u64) -> Option<Action> {
        if down == 0 {
            self.poll_touch(page)
        } else {
            self.cancel_touch();
            page.buttons(down)
        }
    }

    /// Returns None when libnx reports cancellation or abnormal applet exit.
    /// The initial string and limit are in UTF-16 code units.
    pub fn keyboard(
        &mut self,
        title: &str,
        initial: &str,
        limit: usize,
    ) -> Result<Option<String>, Error> {
        if title.encode_utf16().count() > 64
            || !(1..=249).contains(&limit)
            || initial.encode_utf16().count() > limit
        {
            return Err(Error::InvalidText);
        }
        let title = CString::new(title).map_err(|_| Error::InvalidText)?;
        let initial = CString::new(initial).map_err(|_| Error::InvalidText)?;
        let mut out = [0u8; 1024];
        let mut accepted = false;
        self.cancel_touch();
        // libnx uses the input pointers synchronously and closes the applet.
        let rc = unsafe {
            ad_keyboard(
                title.as_ptr(),
                initial.as_ptr(),
                limit as u32,
                out.as_mut_ptr(),
                out.len(),
                &mut accepted,
            )
        };
        if rc != 0 {
            return Err(Error::Libnx(rc));
        }
        if !accepted {
            return Ok(None);
        }
        let end = out.iter().position(|&c| c == 0).ok_or(Error::InvalidText)?;
        let value = std::str::from_utf8(&out[..end]).map_err(|_| Error::InvalidText)?;
        if value.encode_utf16().count() > limit {
            return Err(Error::InvalidText);
        }
        Ok(Some(value.to_owned()))
    }
}

impl Drop for Display {
    fn drop(&mut self) {
        self.close();
        BUSY.store(false, Ordering::Release);
    }
}
