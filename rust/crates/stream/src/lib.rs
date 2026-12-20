//! Rust streaming client for the fork-pinned moonlight-common-c.
//! See the crate README for build requirements and session ownership.
#![cfg_attr(feature = "native", doc = include_str!("../README.md"))]

// Supply the real C callback to the optional desktop RTSP test archive.
#[cfg(all(feature = "test-switch-rtsp", not(target_os = "horizon")))]
use artemis_remote as _;

#[cfg(feature = "native")]
mod native;
#[cfg(feature = "native")]
pub use native::{launch_query, InterruptHandle, Startup, Stream};

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Invalid(&'static str),
    Busy,
    Interrupted,
    Start(i32),
    Input(i32),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Invalid(field) => write!(f, "invalid {field}"),
            Self::Busy => f.write_str("another Moonlight stream is active"),
            Self::Interrupted => f.write_str("Moonlight startup was interrupted"),
            Self::Start(code) => write!(f, "Moonlight start failed ({code})"),
            Self::Input(code) => write!(f, "Moonlight input failed ({code})"),
        }
    }
}
impl std::error::Error for Error {}

/// Values from /serverinfo and sessionUrl0 from /launch or /resume.
pub struct ServerInfo<'a> {
    pub address: &'a str,
    pub app_version: &'a str,
    pub gfe_version: Option<&'a str>,
    pub session_url: Option<&'a str>,
    /// Server SCM_* mask, distinct from VIDEO_FORMAT_*.
    pub codec_modes: u32,
}

pub const H264: u32 = 1;
pub const HEVC: u32 = 0x100;
pub const HEVC_MAIN10: u32 = 0x200;
pub const AV1: u32 = 0x1000;
pub const AV1_MAIN10: u32 = 0x2000;
pub const STEREO: u32 = 0x302ca;
pub const SURROUND_51: u32 = 0x3f06ca;
pub const SURROUND_71: u32 = 0x63f08ca;

/// Mirrors STREAM_CONFIGURATION. Supply the same key and IV as the launch request.
/// Deliberately excludes Debug to keep keys out of logs.
#[repr(C)]
pub struct StreamOptions {
    pub width: i32,
    pub height: i32,
    pub fps: i32,
    pub bitrate_kbps: i32,
    pub packet_size: i32,
    /// 0 local, 1 remote, 2 auto.
    pub network: i32,
    pub audio_configuration: u32,
    pub video_formats: u32,
    pub refresh_rate_x100: i32,
    /// 0 Rec. 601, 1 Rec. 709, 2 Rec. 2020.
    pub color_space: i32,
    /// 0 limited, 1 full.
    pub color_range: i32,
    /// ENCFLG_* mask.
    pub encryption: u32,
    pub input_key: [u8; 16],
    pub input_iv: [u8; 16],
}

impl StreamOptions {
    pub fn new(input_key: [u8; 16], input_iv: [u8; 16]) -> Self {
        Self {
            width: 1280,
            height: 720,
            fps: 60,
            bitrate_kbps: 10000,
            packet_size: 1024,
            network: 2,
            audio_configuration: STEREO,
            video_formats: H264,
            refresh_rate_x100: 0,
            color_space: 0,
            color_range: 0,
            encryption: u32::MAX,
            input_key,
            input_iv,
        }
    }

    pub fn validate(&self) -> Result<(), Error> {
        if !(1..=65535).contains(&self.width) || !(2..=65535).contains(&self.height) {
            return Err(Error::Invalid("dimensions"));
        }
        if !(1..=1000).contains(&self.fps)
            || self.refresh_rate_x100 < 0
            || !(1..=1_000_000).contains(&self.bitrate_kbps)
        {
            return Err(Error::Invalid("stream rates"));
        }
        if !(256..=65507).contains(&self.packet_size) || !(0..=2).contains(&self.network) {
            return Err(Error::Invalid("network options"));
        }
        if !matches!(self.audio_configuration, STEREO | SURROUND_51 | SURROUND_71) {
            return Err(Error::Invalid("audio configuration"));
        }
        if self.video_formats == 0
            || self.video_formats & !0xff05 != 0
            || !(0..=2).contains(&self.color_space)
            || !(0..=1).contains(&self.color_range)
        {
            return Err(Error::Invalid("video configuration"));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VideoFormat {
    pub format: u32,
    pub width: i32,
    pub height: i32,
    pub fps: i32,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Fragment<'a> {
    /// BUFFER_TYPE_* (picture = 0, SPS = 1, PPS = 2, VPS = 3).
    pub kind: i32,
    pub bytes: &'a [u8],
}

/// The fragment data may only be used during submit.
pub struct DecodeUnit<'a> {
    pub number: i32,
    pub idr: bool,
    pub host_latency_tenths_ms: u16,
    pub receive_us: u64,
    pub enqueue_us: u64,
    pub presentation_us: u64,
    pub rtp_timestamp: u32,
    pub hdr: bool,
    pub color_space: u8,
    pub fragments: &'a [Fragment<'a>],
}

pub enum DecodeResult {
    Ok,
    NeedIdr,
}

/// Callbacks may run concurrently. Return zero on successful setup.
pub trait VideoRenderer: Send + Sync + 'static {
    fn capabilities(&self) -> u32 {
        0
    }
    /// On failure, release partial resources before returning. Limelight
    /// calls cleanup only after successful setup, possibly without start.
    fn setup(&self, format: VideoFormat) -> i32;
    fn start(&self) {}
    fn submit(&self, frame: DecodeUnit<'_>) -> DecodeResult;
    fn stop(&self) {}
    fn cleanup(&self) {}
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(C)]
pub struct OpusConfig {
    pub sample_rate: i32,
    pub channel_count: i32,
    pub streams: i32,
    pub coupled_streams: i32,
    pub samples_per_frame: i32,
    pub mapping: [u8; 8],
}

pub trait AudioRenderer: Send + Sync + 'static {
    fn capabilities(&self) -> u32 {
        0
    }
    /// Return zero on success. On failure, release partial resources before
    /// returning because Limelight skips cleanup for a failed initializer.
    fn init(&self, configuration: u32, opus: OpusConfig) -> i32;
    fn start(&self) {}
    /// None requests packet loss concealment.
    fn play(&self, packet: Option<&[u8]>);
    fn stop(&self) {}
    fn cleanup(&self) {}
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    StageStarting(i32),
    StageComplete(i32),
    StageFailed {
        stage: i32,
        code: i32,
    },
    Started,
    Terminated(i32),
    Status(i32),
    Hdr(bool),
    Rumble {
        controller: u16,
        low: u16,
        high: u16,
    },
    TriggerRumble {
        controller: u16,
        left: u16,
        right: u16,
    },
    MotionRate {
        controller: u16,
        kind: u8,
        hz: u16,
    },
}

#[derive(Debug, Copy, Clone, Default, PartialEq, Eq)]
pub struct Controller {
    pub number: u8,
    pub active_mask: u16,
    pub buttons: u32,
    pub triggers: [u8; 2],
    pub left: [i16; 2],
    pub right: [i16; 2],
}

/// Limelight LI_ERR_UNSUPPORTED, returned in Error::Input.
pub const UNSUPPORTED: i32 = -5501;
pub const PEN_TOUCH_EVENTS: u32 = 1;
pub const CONTROLLER_TOUCH_EVENTS: u32 = 2;

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
#[repr(u8)]
pub enum TouchPhase {
    Hover = 0,
    Down,
    Up,
    Move,
    Cancel,
    ButtonOnly,
    HoverLeave,
    CancelAll,
}

/// Normalized coordinates and contact ellipse. Use zero for unknown pressure or size.
#[derive(Debug, Copy, Clone, Default, PartialEq)]
pub struct Contact {
    pub x: f32,
    pub y: f32,
    pub pressure: f32,
    pub major: f32,
    pub minor: f32,
    pub rotation_degrees: Option<u16>,
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
#[repr(u8)]
pub enum Motion {
    /// m/s², including gravity.
    Accelerometer = 1,
    /// Degrees per second.
    Gyroscope = 2,
}

#[derive(Debug, Copy, Clone, PartialEq)]
pub enum Input {
    Controller(Controller),
    ControllerArrival {
        number: u8,
        active_mask: u16,
        kind: u8,
        buttons: u32,
        capabilities: u16,
    },
    ControllerBattery {
        number: u8,
        state: u8,
        percent: Option<u8>,
    },
    ControllerMotion {
        number: u8,
        kind: Motion,
        axes: [f32; 3],
    },
    ControllerTouch {
        number: u8,
        pad: u8,
        phase: TouchPhase,
        pointer: u32,
        x: f32,
        y: f32,
        pressure: f32,
    },
    Touch {
        phase: TouchPhase,
        pointer: u32,
        contact: Contact,
    },
    Pen {
        phase: TouchPhase,
        tool: u8,
        buttons: u8,
        contact: Contact,
        tilt_degrees: Option<u8>,
    },
    MouseMove(i16, i16),
    MousePosition {
        x: i16,
        y: i16,
        width: i16,
        height: i16,
    },
    MouseMoveAsPosition {
        dx: i16,
        dy: i16,
        width: i16,
        height: i16,
    },
    MouseButton {
        button: u8,
        pressed: bool,
    },
    Scroll(i16),
    HorizontalScroll(i16),
    /// Sunshine non-normalized key code, preserving the client's keyboard layout.
    RawKey {
        code: u16,
        pressed: bool,
        modifiers: u8,
    },
    Key {
        code: u16,
        pressed: bool,
        modifiers: u8,
    },
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn switch_profiles() {
        let mut options = StreamOptions::new([1; 16], [2; 16]);
        assert_eq!(options.validate(), Ok(()));
        options.video_formats |= HEVC | HEVC_MAIN10 | AV1 | AV1_MAIN10;
        options.audio_configuration = SURROUND_51;
        options.refresh_rate_x100 = 5994;
        assert_eq!(options.validate(), Ok(()));
        options.packet_size = -1;
        assert!(options.validate().is_err());
    }
    #[test]
    fn reject_invalid_formats_and_rates() {
        let mut options = StreamOptions::new([1; 16], [2; 16]);
        options.video_formats = 0;
        assert!(options.validate().is_err());
        options.video_formats = H264;
        options.audio_configuration = 0x3_09ca;
        assert!(options.validate().is_err());
        options.audio_configuration = STEREO;
        options.fps = 0;
        assert!(options.validate().is_err());
    }
}
