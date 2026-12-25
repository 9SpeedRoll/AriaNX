//! Main-thread SDL lifetime and event boundary.
use artemis_client::control::Result;
use artemis_decoder::{
    ffmpeg::{D3d11Device, Frame as Picture},
    ColorSpace, Nv12Frame,
};
use artemis_display::Frame;
use artemis_input::{Button::*, Motors, Pad, MAX_CONTROLLERS};
use artemis_pad::{Backend, Sample};
use artemis_video::presentation::{DisplayTransform, PresentationPlan, ScaleMode, Size};
#[cfg(any(windows, target_os = "linux"))]
use std::time::Duration;
use std::{
    ffi::{c_char, c_void, CStr, CString},
    path::PathBuf,
    ptr::{self, NonNull},
};
use zeroize::Zeroizing;

type Handle = *mut c_void;

#[derive(Default)]
#[repr(C)]
struct Raw {
    code: i32,
    down: i32,
    mods: i32,
    x: f32,
    y: f32,
    text: *const c_char,
    finger: u64,
}

extern "C" {
    fn desktop_open(fixture: i32, title: *const c_char, hidden: i32) -> Handle;
    fn desktop_close(d: Handle);
    fn desktop_closed() -> i32;
    fn desktop_dummy() -> i32;
    fn desktop_raise(d: Handle);
    fn desktop_focused(d: Handle) -> i32;
    fn desktop_error() -> *const c_char;
    fn desktop_home() -> *mut c_char;
    fn desktop_free(s: *mut c_char);
    fn desktop_text(d: Handle, enabled: i32) -> i32;
    fn desktop_mouse(d: Handle, enabled: i32) -> i32;
    fn desktop_web(url: *const c_char) -> i32;
    fn desktop_size(d: Handle, w: *mut i32, h: *mut i32) -> i32;
    fn desktop_d3d11(d: Handle) -> *mut c_void;
    fn desktop_surface(
        d: Handle,
        w: i32,
        h: i32,
        source: *mut c_void,
        slice: u32,
        bt709: i32,
        full: i32,
    ) -> i32;
    fn desktop_upload(
        d: Handle,
        w: i32,
        h: i32,
        pixels: *const u8,
        uv: *const u8,
        bt709: i32,
        full: i32,
    ) -> i32;
    fn desktop_draw(d: Handle, rects: *const f32, degrees: i32, probe: *mut u8) -> i32;
    fn desktop_overlay(d: Handle, pixels: *const u8) -> i32;
    fn desktop_refresh(d: Handle) -> i32;
    fn desktop_fixture_unplug() -> i32;
    #[cfg(any(windows, target_os = "linux"))]
    fn SDL_WaitEventTimeout(event: *mut c_void, timeout_ms: i32) -> bool;
    #[cfg(any(windows, target_os = "linux"))]
    fn desktop_video_event(d: Handle) -> u32;
    #[cfg(any(windows, target_os = "linux"))]
    fn desktop_wake_video(event: u32);
    fn desktop_poll(d: Handle, event: *mut Raw) -> i32;
    fn desktop_pad(d: Handle, index: i32, buttons: *mut u32, axes: *mut f32) -> u32;
    fn desktop_rumble(d: Handle, id: u32, low: u16, high: u16);
}

pub enum Event {
    Quit,
    Redraw,
    Focus(bool),
    InputReset,
    Key {
        code: i32,
        down: bool,
        mods: u8,
        repeat: bool,
    },
    Text(Zeroizing<String>),
    Motion(f32, f32),
    Button(i32, bool),
    Wheel(f32, f32),
    Gamepad(i32),
    PadEdge,
    PadMotion,
    VideoReady,
    Menu(artemis_display::Action),
    Drag(u64, f32, f32),
    Finger(u64, bool, f32, f32),
}

fn failure() -> String {
    // SDL's thread-local string is valid until the next SDL call.
    let cause = unsafe { CStr::from_ptr(desktop_error()) }.to_string_lossy();
    format!("SDL3 failed. {cause}")
}
fn check(ok: i32) -> Result<()> {
    if ok == 0 {
        Err(failure().into())
    } else {
        Ok(())
    }
}

// NonNull keeps this owner (and references borrowed by Pads) on the UI thread.
// The handle lives from open until Drop. SDL copies all pixel data on upload.
pub struct Window(NonNull<c_void>);

impl Drop for Window {
    fn drop(&mut self) {
        unsafe { desktop_close(self.handle()) }
    }
}

impl Window {
    pub fn open(fixture: bool) -> Result<Self> {
        Self::open_titled(fixture, c"Artemis", false)
    }
    pub fn open_titled(fixture: bool, title: &CStr, hidden: bool) -> Result<Self> {
        Ok(Self(
            NonNull::new(unsafe { desktop_open(fixture.into(), title.as_ptr(), hidden.into()) })
                .ok_or_else(failure)?,
        ))
    }
    fn handle(&self) -> Handle {
        self.0.as_ptr()
    }
    pub fn closed() -> bool {
        unsafe { desktop_closed() != 0 }
    }
    pub fn dummy(&self) -> bool {
        unsafe { desktop_dummy() != 0 }
    }
    pub fn has_pad(&self) -> bool {
        let (mut buttons, mut axes) = (0, [0.; 6]);
        // SAFETY: the shim bounds the index and fills six axes.
        unsafe { desktop_pad(self.handle(), 0, &mut buttons, axes.as_mut_ptr()) != 0 }
    }
    pub fn raise(&self) {
        unsafe { desktop_raise(self.handle()) }
    }
    pub fn focused(&self) -> bool {
        unsafe { desktop_focused(self.handle()) != 0 }
    }
    pub fn home(&self) -> Result<PathBuf> {
        let s = unsafe { desktop_home() };
        if s.is_null() {
            return Err(failure().into());
        }
        let home = unsafe { CStr::from_ptr(s) }.to_str().map(PathBuf::from);
        unsafe { desktop_free(s) };
        Ok(home?)
    }
    pub fn text(&self, enabled: bool) -> Result<()> {
        check(unsafe { desktop_text(self.handle(), enabled.into()) })
    }
    pub fn web(&self, url: &str) -> bool {
        // Action::Web supplies the HTTPS authority checked by host-ui.
        url.starts_with("https://")
            && CString::new(url).is_ok_and(|url| unsafe { desktop_web(url.as_ptr()) != 0 })
    }
    pub fn mouse(&self, enabled: bool) -> Result<()> {
        check(unsafe { desktop_mouse(self.handle(), enabled.into()) })
    }
    pub fn size(&self) -> Result<Size> {
        let (mut w, mut h) = (0, 0);
        check(unsafe { desktop_size(self.handle(), &mut w, &mut h) })?;
        Ok(Size::new(w, h))
    }
    fn rgba(&self, size: Size, bytes: &[u8]) -> Result<()> {
        if bytes.len() != size.width as usize * size.height as usize * 4 {
            return Err("Invalid texture size".into());
        }
        check(unsafe {
            desktop_upload(
                self.handle(),
                size.width,
                size.height,
                bytes.as_ptr(),
                ptr::null(),
                0,
                0,
            )
        })
    }
    pub fn menu(&self, frame: &Frame) -> Result<()> {
        let (w, h) = frame.mode().dimensions();
        let size = Size::new(w as i32, h as i32);
        self.rgba(size, frame.rgba())?;
        self.overlay(None)?;
        self.draw(size, ScaleMode::Fit, Default::default(), None)
    }
    pub fn video(
        &self,
        image: &Nv12Frame,
        mode: ScaleMode,
        transform: DisplayTransform,
        scratch: &mut Vec<u8>,
        probe: Option<&mut [u8; 8]>,
    ) -> Result<()> {
        let layout = image.layout();
        let size = Size::new(layout.width.try_into()?, layout.height.try_into()?);
        // Nv12Frame owns tightly packed Y and interleaved UV with rounded chroma width.
        let direct = image.color.space != ColorSpace::Bt2020
            && unsafe {
                desktop_upload(
                    self.handle(),
                    size.width,
                    size.height,
                    image.luma().as_ptr(),
                    image.chroma().as_ptr(),
                    (image.color.space == ColorSpace::Bt709).into(),
                    image.color.full_range.into(),
                ) != 0
            };
        if !direct {
            scratch.resize(
                layout.luma_bytes.checked_mul(4).ok_or("Image too large")?,
                0,
            );
            image
                .write_rgba(scratch)
                .map_err(|_| "Cannot convert video frame")?;
            self.rgba(size, scratch)?;
        }
        self.draw(size, mode, transform, probe)
    }
    /// Device for decoding straight into this window's GPU memory.
    pub fn d3d11(&self) -> Option<D3d11Device> {
        // SAFETY: the renderer owns the device. The stream and player shut
        // down before the window, and each decoder holds its own reference.
        unsafe { D3d11Device::new(desktop_d3d11(self.handle())) }
    }
    /// Draw a picture that is already in GPU memory. False means the caller
    /// must take the system memory path.
    pub fn surface(
        &self,
        picture: &Picture,
        full: bool,
        mode: ScaleMode,
        transform: DisplayTransform,
    ) -> Result<bool> {
        let color = picture.color(full);
        let Some((texture, slice)) = picture
            .d3d11()
            .filter(|_| color.space != ColorSpace::Bt2020)
        else {
            return Ok(false);
        };
        let size = Size::new(picture.width().try_into()?, picture.height().try_into()?);
        // SAFETY: the picture owns the texture for the whole call and came
        // from a decoder opened on this window's device.
        let copied = unsafe {
            desktop_surface(
                self.handle(),
                size.width,
                size.height,
                texture,
                slice,
                (color.space == ColorSpace::Bt709).into(),
                color.full_range.into(),
            )
        } != 0;
        if copied {
            self.draw(size, mode, transform, None)?;
        }
        Ok(copied)
    }
    pub fn refresh(&self) -> u32 {
        unsafe { desktop_refresh(self.handle()) as u32 }
    }
    pub fn overlay(&self, frame: Option<&Frame>) -> Result<()> {
        let mut data = ptr::null();
        if let Some(frame) = frame {
            if frame.mode().dimensions() != (1280, 720) {
                return Err("Invalid overlay size".into());
            }
            data = frame.rgba().as_ptr();
        }
        check(unsafe { desktop_overlay(self.handle(), data) })
    }
    pub fn draw(
        &self,
        size: Size,
        mode: ScaleMode,
        transform: DisplayTransform,
        probe: Option<&mut [u8; 8]>,
    ) -> Result<()> {
        let plan = PresentationPlan::new(size, self.size()?, mode, transform, false);
        if !plan.screen.valid() {
            return Ok(());
        }
        let rects = rectangles(plan, size);
        let probe = probe.map_or(ptr::null_mut(), |p| p.as_mut_ptr());
        check(unsafe { desktop_draw(self.handle(), rects.as_ptr(), plan.rotation as i32, probe) })
    }
    pub fn fixture_unplug(&self) -> Result<()> {
        check(unsafe { desktop_fixture_unplug() })
    }
    pub fn wake_on_video(&self, _player: &mut artemis_playback::Player) {
        #[cfg(any(windows, target_os = "linux"))]
        {
            // SAFETY: only the registered integer crosses threads. SDL_PushEvent
            // is thread-safe. The stream and player shut down before the window.
            let event = unsafe { desktop_video_event(self.handle()) };
            if event != 0 {
                _player.set_event_waker(move || unsafe { desktop_wake_video(event) });
            }
        }
    }

    #[cfg(any(windows, target_os = "linux"))]
    pub fn wait_input(&self, budget: Duration) {
        if budget.is_zero() {
            return;
        }
        let ms = budget.as_millis().min(i32::MAX as u128) as i32;
        if ms == 0 {
            // SDL accepts whole milliseconds. Avoid spinning for the final fraction.
            std::thread::sleep(budget);
            return;
        }
        // SAFETY: only the owner pumps SDL. NULL preserves the event for
        // desktop_poll, including any borrowed SDL text.
        unsafe {
            SDL_WaitEventTimeout(ptr::null_mut(), ms);
        }
    }
    pub fn poll(&self) -> Option<Event> {
        // Stream input consumes snapshots. Menus distinguish moves from
        // fresh contacts so a cancelled finger cannot start another tap.
        self.poll_menu().map(|e| match e {
            Event::Drag(id, x, y) => Event::Finger(id, true, x, y),
            _ => e,
        })
    }
    pub fn poll_menu(&self) -> Option<Event> {
        let mut e = Raw::default();
        Some(match unsafe { desktop_poll(self.handle(), &mut e) } {
            1 => Event::Quit,
            2 => Event::Redraw,
            3 => Event::Focus(e.down != 0),
            tag @ (4 | 5) => Event::Key {
                code: e.code,
                down: e.down != 0,
                mods: e.mods as u8,
                repeat: tag == 5,
            },
            6 if !e.text.is_null() => Event::Text(Zeroizing::new(
                unsafe { CStr::from_ptr(e.text) }
                    .to_string_lossy()
                    .into_owned(),
            )),
            7 => Event::Motion(e.x, e.y),
            8 => Event::Button(e.code, e.down != 0),
            9 => Event::Wheel(e.x, e.y),
            10 => Event::Gamepad(e.code),
            12 => Event::Finger(e.finger, e.down != 0, e.x, e.y),
            13 => Event::InputReset,
            14 => Event::Drag(e.finger, e.x, e.y),
            15 => Event::PadEdge,
            16 => Event::PadMotion,
            17 => Event::VideoReady,
            _ => return None,
        })
    }
}

impl Backend for &Window {
    fn sample(&mut self, out: &mut [Sample; MAX_CONTROLLERS]) -> usize {
        let buttons = [
            A, B, X, Y, Back, Guide, Start, Lsb, Rsb, Lb, Rb, Up, Down, Left, Right,
        ];
        for (i, sample) in out.iter_mut().enumerate() {
            let mut bits = 0;
            let mut axes = [0.; 6];
            let device =
                unsafe { desktop_pad(self.handle(), i as i32, &mut bits, axes.as_mut_ptr()) };
            if device == 0 {
                return i;
            }
            *sample = Sample {
                device,
                pad: Pad {
                    buttons: buttons
                        .iter()
                        .enumerate()
                        .filter_map(|(j, b)| (bits & (1 << j) != 0).then_some(*b))
                        .chain((axes[4] > 0.5).then_some(Lt))
                        .chain((axes[5] > 0.5).then_some(Rt))
                        .collect(),
                    left: [axes[0], axes[1]],
                    right: [axes[2], axes[3]],
                    triggers: [axes[4], axes[5]],
                },
                ..Default::default()
            };
        }
        MAX_CONTROLLERS
    }
    fn rumble(&mut self, device: u32, motors: Motors) -> bool {
        unsafe { desktop_rumble(self.handle(), device, motors.main[0], motors.main[1]) };
        true
    }
    fn suspend(&mut self) -> bool {
        unsafe { desktop_rumble(self.handle(), 0, 0, 0) };
        true
    }
}

// PresentationPlan crops in rotated coordinates. SDL crops the original
// texture first, then rotates the destination rectangle about its center.
fn rectangles(plan: PresentationPlan, size: Size) -> [f32; 8] {
    let src = plan.source;
    let logical = plan.logical_source;
    let map = |x: f32, y: f32| {
        plan.rotation
            .local_to_stream([x / logical.width as f32, y / logical.height as f32])
    };
    let [x, y] = map(src.x, src.y);
    let [u, v] = map(src.x + src.width, src.y + src.height);
    let mut dst = plan.destination;
    if plan.rotation.swaps_dimensions() {
        let offset = (dst.width - dst.height) / 2.;
        dst.x += offset;
        dst.y -= offset;
        std::mem::swap(&mut dst.width, &mut dst.height);
    }
    [
        x.min(u) * size.width as f32,
        y.min(v) * size.height as f32,
        (x - u).abs() * size.width as f32,
        (y - v).abs() * size.height as f32,
        dst.x,
        dst.y,
        dst.width,
        dst.height,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use artemis_video::presentation::Rotation;
    #[test]
    fn rotated_crop_uses_unrotated_texture_coordinates() {
        let source = Size::new(800, 400);
        let plan = PresentationPlan::new(
            source,
            Size::new(400, 800),
            ScaleMode::Fit,
            DisplayTransform {
                rotation: Rotation::Deg90,
                zoom: 2.,
                pan: [1., -1.],
            },
            false,
        );
        assert_eq!(
            rectangles(plan, source),
            [0., 0., 400., 200., -200., 200., 800., 400.]
        );
    }
}
