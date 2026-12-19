//! Hand-audited subset of Limelight.h at 206c79c. fixture.c exercises these
//! layouts and signatures through the C header, including the nullable slots.
use super::*;
use std::ffi::{c_char, c_void};

#[repr(C)]
pub(super) struct Server {
    pub address: *const c_char,
    pub app_version: *const c_char,
    pub gfe_version: *const c_char,
    pub session_url: *const c_char,
    pub codec_modes: i32,
}

#[repr(C)]
pub(super) struct Entry {
    pub next: *const Entry,
    pub data: *const u8,
    pub length: i32,
    pub kind: i32,
}

#[repr(C)]
pub(super) struct Frame {
    pub number: i32,
    pub kind: i32,
    pub latency: u16,
    pub receive_us: u64,
    pub enqueue_us: u64,
    pub presentation_us: u64,
    pub rtp: u32,
    pub length: i32,
    pub buffers: *const Entry,
    pub hdr: u8,
    pub color: u8,
}

// fixupMissingCallbacks fills all null slots in place.
#[repr(C)]
pub(super) struct Listener {
    pub starting: extern "C" fn(i32),
    pub complete: extern "C" fn(i32),
    pub failed: extern "C" fn(i32, i32),
    pub started: extern "C" fn(),
    pub terminated: extern "C" fn(i32),
    pub log: Option<unsafe extern "C" fn(*const c_char, ...)>,
    pub rumble: extern "C" fn(u16, u16, u16),
    pub status: extern "C" fn(i32),
    pub hdr: extern "C" fn(bool),
    pub triggers: extern "C" fn(u16, u16, u16),
    pub motion: extern "C" fn(u16, u8, u16),
    pub led: Option<extern "C" fn(u16, u8, u8, u8)>,
    pub adaptive: Option<unsafe extern "C" fn(u16, u8, u8, u8, *mut u8, *mut u8)>,
}

#[repr(C)]
pub(super) struct Video {
    pub setup: extern "C" fn(i32, i32, i32, i32, *mut c_void, i32) -> i32,
    pub start: extern "C" fn(),
    pub stop: extern "C" fn(),
    pub cleanup: extern "C" fn(),
    pub submit: unsafe extern "C" fn(*const Frame) -> i32,
    pub capabilities: u32,
}

#[repr(C)]
pub(super) struct Audio {
    pub init: unsafe extern "C" fn(i32, *const OpusConfig, *mut c_void, i32) -> i32,
    pub start: extern "C" fn(),
    pub stop: extern "C" fn(),
    pub cleanup: extern "C" fn(),
    pub play: unsafe extern "C" fn(*const u8, i32),
    pub capabilities: u32,
}

pub(super) struct Api {
    pub start: unsafe extern "C" fn(
        *mut Server,
        *mut StreamOptions,
        *mut Listener,
        *mut Video,
        *mut Audio,
        *mut c_void,
        i32,
        *mut c_void,
        i32,
    ) -> i32,
    pub stop: unsafe extern "C" fn(),
    pub controller: unsafe extern "C" fn(i16, i16, i32, u8, u8, i16, i16, i16, i16) -> i32,
}

extern "C" {
    fn LiStartConnection(
        server: *mut Server,
        options: *mut StreamOptions,
        listener: *mut Listener,
        video: *mut Video,
        audio: *mut Audio,
        vctx: *mut c_void,
        vf: i32,
        actx: *mut c_void,
        af: i32,
    ) -> i32;
    fn LiStopConnection();
    fn LiSendMultiControllerEvent(
        n: i16,
        mask: i16,
        buttons: i32,
        lt: u8,
        rt: u8,
        lx: i16,
        ly: i16,
        rx: i16,
        ry: i16,
    ) -> i32;
    pub(super) fn LiSendMouseMoveEvent(x: i16, y: i16) -> i32;
    pub(super) fn LiSendMouseButtonEvent(action: c_char, button: i32) -> i32;
    pub(super) fn LiSendHighResScrollEvent(amount: i16) -> i32;
    pub(super) fn LiSendKeyboardEvent(key: i16, action: c_char, modifiers: c_char) -> i32;
    pub(super) fn LiGetLaunchUrlQueryParameters() -> *const c_char;
}

pub(super) static NATIVE: Api = Api {
    start: LiStartConnection,
    stop: LiStopConnection,
    controller: LiSendMultiControllerEvent,
};
