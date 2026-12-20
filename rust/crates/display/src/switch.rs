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
    #[cfg(not(feature = "borealis"))]
    fn ad_open(w: u32, h: u32) -> u32;
    #[cfg(not(feature = "borealis"))]
    fn ad_close();
    fn ad_fonts_open() -> bool;
    fn ad_fonts_close();
    fn ad_font(kind: u32, size: *mut u32) -> *const u8;
    fn ad_touch(x: *mut u32, y: *mut u32, finger: *mut u32) -> i32;
    #[cfg(not(feature = "borealis"))]
    fn ad_present(rgba: *const u8, w: u32, h: u32);
    fn ad_keyboard(
        title: *const c_char,
        initial: *const c_char,
        limit: u32,
        out: *mut u8,
        size: usize,
        accepted: *mut bool,
    ) -> u32;
}

#[cfg(feature = "borealis")]
extern "C" {
    fn ad_enable_touch();
    fn aria_brls_open() -> bool;
    fn aria_brls_present(rgba: *const u8, bytes: usize, w: u32, h: u32) -> bool;
    fn aria_brls_modal(message: *const c_char, cancel: *const c_char) -> bool;
    fn aria_brls_tick() -> bool;
    fn aria_brls_cancel_hit(x: u32, y: u32) -> bool;
    fn aria_brls_close();
    fn aria_brls_shutdown();
}

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    WrongThread,
    InUse,
    Libnx(u32),
    InvalidText,
    FrameSizeChanged,
    #[cfg(feature = "borealis")]
    Borealis,
}

static BUSY: AtomicBool = AtomicBool::new(false);
#[cfg(feature = "borealis")]
static SHUT_DOWN: AtomicBool = AtomicBool::new(false);

pub struct Display {
    frame: Frame,
    renderer: Renderer,
    touch: Touch,
    finger: Option<u32>,
    blocked: bool,
    open: bool,
    #[cfg(feature = "borealis")]
    modal: bool,
    #[cfg(feature = "borealis")]
    cancel_start: Option<(u32, u32)>,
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
        #[cfg(feature = "borealis")]
        if SHUT_DOWN.load(Ordering::Acquire) {
            return Err(Error::Borealis);
        }
        if BUSY.swap(true, Ordering::Acquire) {
            return Err(Error::InUse);
        }
        let mut display = Self {
            frame: Frame::new(mode()),
            renderer: Renderer::default(),
            touch: Touch::default(),
            finger: None,
            blocked: false,
            open: false,
            #[cfg(feature = "borealis")]
            modal: false,
            #[cfg(feature = "borealis")]
            cancel_start: None,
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
        #[cfg(feature = "borealis")]
        {
            self.modal = false;
            unsafe { aria_brls_close() }
        }
        #[cfg(not(feature = "borealis"))]
        unsafe {
            ad_close()
        }
        self.open = false;
    }

    /// After dropping the last display, release process-wide Borealis state
    /// on the main thread. Never run this on a menu-to-stream transition.
    pub fn shutdown() -> Result<(), Error> {
        #[cfg(feature = "borealis")]
        {
            if !unsafe { ad_main_thread() } {
                return Err(Error::WrongThread);
            }
            if BUSY.load(Ordering::Acquire) {
                return Err(Error::InUse);
            }
            if !SHUT_DOWN.swap(true, Ordering::AcqRel) {
                unsafe { aria_brls_shutdown() }
            }
        }
        Ok(())
    }

    /// Redraw the retained texture and native animations without uploading.
    /// Use present instead when needs_resize returns true.
    pub fn tick(&mut self) -> Result<(), Error> {
        #[cfg(feature = "borealis")]
        if !self.open || !unsafe { aria_brls_tick() } {
            self.close();
            return Err(Error::Borealis);
        }
        Ok(())
    }

    fn resize(&mut self) -> Result<(), Error> {
        let next = mode();
        if self.open {
            if self.frame.mode == next {
                return Ok(());
            }
            self.close();
        }
        #[cfg(feature = "borealis")]
        {
            if !unsafe { aria_brls_open() } {
                return Err(Error::Borealis);
            }
            unsafe { ad_enable_touch() }
        }
        #[cfg(not(feature = "borealis"))]
        {
            let (w, h) = next.dimensions();
            let rc = unsafe { ad_open(w as u32, h as u32) };
            if rc != 0 {
                return Err(Error::Libnx(rc));
            }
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
        #[cfg(feature = "borealis")]
        self.renderer
            .draw_background(&mut self.frame, page, reserve);
        #[cfg(not(feature = "borealis"))]
        self.renderer
            .draw_with_header(&mut self.frame, page, reserve);
        let mode = self.frame.mode();
        draw(&mut self.frame);
        if self.frame.mode() != mode {
            self.frame = Frame::new(mode);
            return Err(Error::FrameSizeChanged);
        }
        self.upload(None, page.pairing.as_ref())
    }
    /// Present a stream keyboard. Dock changes can race the caller's mode
    /// sample. Request another draw instead of reading past a smaller frame.
    pub fn present_frame(&mut self, frame: &Frame) -> Result<bool, Error> {
        self.resize()?;
        if self.mode() != frame.mode() {
            return Ok(false);
        }
        self.cancel_touch();
        self.upload(Some(frame), None)?;
        Ok(true)
    }

    fn upload(
        &mut self,
        external: Option<&Frame>,
        pairing: Option<&crate::Pairing>,
    ) -> Result<(), Error> {
        let frame = external.unwrap_or(&self.frame);
        let (w, h) = frame.mode().dimensions();
        let rgba = frame.rgba();
        // Frame owns w*h*4 tightly packed bytes. Both backends copy synchronously.
        #[cfg(feature = "borealis")]
        {
            let result = Self::set_modal(pairing).and_then(|()| {
                if unsafe { aria_brls_present(rgba.as_ptr(), rgba.len(), w as u32, h as u32) } {
                    Ok(())
                } else {
                    Err(Error::Borealis)
                }
            });
            if let Err(err) = result {
                // Failed modal updates must not leave an old PIN visible.
                self.close();
                return Err(err);
            }
            if self.modal != pairing.is_some() {
                self.cancel_touch();
                self.modal = pairing.is_some();
            }
        }
        #[cfg(not(feature = "borealis"))]
        {
            let _ = pairing;
            unsafe { ad_present(rgba.as_ptr(), w as u32, h as u32) }
        }
        Ok(())
    }

    #[cfg(feature = "borealis")]
    fn set_modal(pairing: Option<&crate::Pairing>) -> Result<(), Error> {
        let success = if let Some(p) = pairing {
            let mut message = format!("{}\n\n{}", p.host, p.instruction);
            if !p.pin.is_empty() {
                message.push_str("\n\n");
                message.push_str(&p.pin);
            }
            let icon = if p.back == 'A' {
                '\u{e0e0}'
            } else {
                '\u{e0e1}'
            };
            let cancel = format!("{icon}  {}", p.cancel);
            if message.len() > 1024 || cancel.len() > 128 {
                return Err(Error::InvalidText);
            }
            let message = CString::new(message).map_err(|_| Error::InvalidText)?;
            let cancel = CString::new(cancel).map_err(|_| Error::InvalidText)?;
            // Both UTF-8 strings remain live until Borealis has copied them.
            unsafe { aria_brls_modal(message.as_ptr(), cancel.as_ptr()) }
        } else {
            unsafe { aria_brls_modal(std::ptr::null(), std::ptr::null()) }
        };
        if success {
            Ok(())
        } else {
            Err(Error::Borealis)
        }
    }
    /// Cancel a gesture when replacing the page or accepting gamepad input.
    pub fn cancel_touch(&mut self) {
        self.touch = Touch::default();
        self.finger = None;
        self.blocked = true;
        #[cfg(feature = "borealis")]
        {
            self.cancel_start = None;
        }
    }

    pub fn poll_touch(&mut self, page: &mut Page) -> Option<Action> {
        let (mut x, mut y, mut finger) = (0, 0, 0);
        #[cfg(feature = "borealis")]
        if !self.open || self.modal != page.pairing.is_some() {
            self.cancel_touch();
            return None;
        }
        match unsafe { ad_touch(&mut x, &mut y, &mut finger) } {
            #[cfg(feature = "borealis")]
            -1 if self.modal => {
                self.cancel_touch();
                None
            }
            -1 => None,
            0 => {
                self.finger = None;
                self.blocked = false;
                #[cfg(feature = "borealis")]
                if self.modal {
                    return self.cancel_start.take().map(|_| Action::Back);
                }
                self.touch.sample(page, None)
            }
            1 if !self.blocked && self.finger.is_none_or(|prev| prev == finger) => {
                self.finger = Some(finger);
                #[cfg(feature = "borealis")]
                if self.modal {
                    // Never forward native dialog touches to the menu below.
                    let (sx, sy) = *self.cancel_start.get_or_insert((x, y));
                    if sx.abs_diff(x).max(sy.abs_diff(y)) > 16
                        || !unsafe { aria_brls_cancel_hit(x, y) }
                    {
                        self.cancel_touch();
                    }
                    return None;
                }
                self.touch.sample(page, Some((x as usize, y as usize)))
            }
            _ => {
                self.cancel_touch();
                None
            }
        }
    }
    /// Button edges take priority over any simultaneous gesture.
    pub fn poll(&mut self, page: &mut Page, down: u64) -> Option<Action> {
        if down == 0 {
            self.poll_touch(page)
        } else {
            self.cancel_touch();
            #[cfg(feature = "borealis")]
            if self.modal || page.pairing.is_some() {
                return (down & 2 != 0).then_some(Action::Back);
            }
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
