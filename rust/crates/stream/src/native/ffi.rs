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
    pub interrupt: unsafe extern "C" fn(),
    pub controller: unsafe extern "C" fn(i16, i16, i32, u8, u8, i16, i16, i16, i16) -> i32,
    pub command: Option<unsafe extern "C" fn(u8) -> i32>,
    pub text: unsafe extern "C" fn(*const c_char, u32) -> i32,
    pub arrival: unsafe extern "C" fn(u8, u16, u8, u32, u16) -> i32,
    pub battery: unsafe extern "C" fn(u8, u8, u8) -> i32,
    pub motion: unsafe extern "C" fn(u8, u8, f32, f32, f32) -> i32,
    pub pad_touch: unsafe extern "C" fn(u8, u8, u8, u32, f32, f32, f32) -> i32,
    pub touch: unsafe extern "C" fn(u8, u32, f32, f32, f32, f32, f32, u16) -> i32,
    pub pen: unsafe extern "C" fn(u8, u8, u8, f32, f32, f32, f32, f32, u16, u8) -> i32,
    pub position: unsafe extern "C" fn(i16, i16, i16, i16) -> i32,
    pub move_as_position: unsafe extern "C" fn(i16, i16, i16, i16) -> i32,
    pub horizontal_scroll: unsafe extern "C" fn(i16) -> i32,
    pub key: unsafe extern "C" fn(i16, c_char, c_char, c_char) -> i32,
    pub features: unsafe extern "C" fn() -> u32,
    pub silence: unsafe extern "C" fn() -> u32,
}

extern "C" {
    fn ArtemisStartConnection(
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
    fn LiInterruptConnection();
    #[cfg(artemis_apollo_commands)]
    fn LiSendExecServerCmd(id: u8) -> i32;
    fn LiSendUtf8TextEvent(text: *const c_char, length: u32) -> i32;
    fn LiSendControllerArrivalEvent(
        number: u8,
        mask: u16,
        kind: u8,
        buttons: u32,
        capabilities: u16,
    ) -> i32;
    fn LiSendControllerBatteryEvent(number: u8, state: u8, percent: u8) -> i32;
    fn LiSendControllerMotionEvent(number: u8, kind: u8, x: f32, y: f32, z: f32) -> i32;
    fn LiSendControllerTouchEvent2(
        number: u8,
        phase: u8,
        pad: u8,
        id: u32,
        x: f32,
        y: f32,
        pressure: f32,
    ) -> i32;
    fn LiSendTouchEvent(
        phase: u8,
        id: u32,
        x: f32,
        y: f32,
        pressure: f32,
        major: f32,
        minor: f32,
        rotation: u16,
    ) -> i32;
    fn LiSendPenEvent(
        phase: u8,
        tool: u8,
        buttons: u8,
        x: f32,
        y: f32,
        pressure: f32,
        major: f32,
        minor: f32,
        rotation: u16,
        tilt: u8,
    ) -> i32;
    fn LiSendMousePositionEvent(x: i16, y: i16, width: i16, height: i16) -> i32;
    fn LiSendMouseMoveAsMousePositionEvent(dx: i16, dy: i16, width: i16, height: i16) -> i32;
    fn LiSendHighResHScrollEvent(amount: i16) -> i32;
    fn LiSendKeyboardEvent2(key: i16, action: c_char, modifiers: c_char, flags: c_char) -> i32;
    #[cfg(target_os = "horizon")]
    pub(super) fn LiRequestIdrFrame();
    fn LiGetHostFeatureFlags() -> u32;
    fn ArtemisControlSilenceMs() -> u32;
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
    pub(super) fn LiGetLaunchUrlQueryParameters() -> *const c_char;
}

pub(super) static NATIVE: Api = Api {
    start: ArtemisStartConnection,
    stop: LiStopConnection,
    interrupt: LiInterruptConnection,
    controller: LiSendMultiControllerEvent,
    #[cfg(artemis_apollo_commands)]
    command: Some(LiSendExecServerCmd),
    #[cfg(not(artemis_apollo_commands))]
    command: None,
    text: LiSendUtf8TextEvent,
    arrival: LiSendControllerArrivalEvent,
    battery: LiSendControllerBatteryEvent,
    motion: LiSendControllerMotionEvent,
    pad_touch: LiSendControllerTouchEvent2,
    touch: LiSendTouchEvent,
    pen: LiSendPenEvent,
    position: LiSendMousePositionEvent,
    move_as_position: LiSendMouseMoveAsMousePositionEvent,
    horizontal_scroll: LiSendHighResHScrollEvent,
    key: LiSendKeyboardEvent2,
    features: LiGetHostFeatureFlags,
    silence: ArtemisControlSilenceMs,
};
