//! Stream format negotiation, hardware preference and decoder worker limits.
#![forbid(unsafe_code)]

/// GameStream's individual VIDEO_FORMAT values.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u16)]
pub enum Format {
    H264 = 0x0001,
    Hevc = 0x0100,
    HevcMain10 = 0x0200,
    Av1 = 0x1000,
    Av1Main10 = 0x2000,
}

impl Format {
    pub fn from_negotiated(value: u16) -> Option<Self> {
        match value {
            1 => Some(Self::H264),
            0x100 => Some(Self::Hevc),
            0x200 => Some(Self::HevcMain10),
            0x1000 => Some(Self::Av1),
            0x2000 => Some(Self::Av1Main10),
            _ => None,
        }
    }

    pub fn supported_mask(self, hdr: bool) -> u16 {
        match self {
            Self::H264 => 1,
            Self::Hevc | Self::HevcMain10 => {
                if hdr {
                    0x300
                } else {
                    0x100
                }
            }
            Self::Av1 | Self::Av1Main10 => {
                if hdr {
                    0x3000
                } else {
                    0x1000
                }
            }
        }
    }

    pub fn av1(self) -> bool {
        matches!(self, Self::Av1 | Self::Av1Main10)
    }
    pub fn ten_bit(self) -> bool {
        matches!(self, Self::HevcMain10 | Self::Av1Main10)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Platform {
    Switch,
    Windows,
    Linux,
    Apple,
    Android,
    #[cfg(any(test, target_os = "vita"))]
    Vita,
    Other,
}

impl Platform {
    pub const fn current() -> Self {
        #[cfg(target_os = "vita")]
        {
            Self::Vita
        }
        #[cfg(not(target_os = "vita"))]
        if cfg!(all(target_os = "horizon", target_arch = "aarch64")) {
            Self::Switch
        } else if cfg!(target_os = "windows") {
            Self::Windows
        } else if cfg!(target_os = "linux") {
            Self::Linux
        } else if cfg!(target_vendor = "apple") {
            Self::Apple
        } else if cfg!(target_os = "android") {
            Self::Android
        } else {
            Self::Other
        }
    }

    /// Reject unsupported sizes before opening a decoder and again when a
    /// new sequence header changes the frame size. Switch must fit the
    /// deko3d renderer's per-axis allocation limit, including rotated video.
    pub fn supports_dimensions(self, width: u32, height: u32) -> bool {
        let limit = if self == Self::Switch {
            4096
        } else {
            i32::MAX as u32
        };
        (1..=limit).contains(&width) && (1..=limit).contains(&height)
    }

    pub fn direct_submit(self) -> bool {
        self != Self::Switch
    }

    /// Switch requires a working NVTEGRA device if hardware is requested.
    /// Other platforms can retry in software. Vita has no AV1 decoder.
    pub fn candidates(self, format: Format, hardware: bool) -> &'static [Backend] {
        use Backend::*;
        #[cfg(any(test, target_os = "vita"))]
        if self == Self::Vita && format.av1() {
            return &[];
        }
        if !hardware || format.av1() {
            return &[Software];
        }
        match self {
            Self::Switch => &[NvTegra],
            Self::Linux => &[Vaapi, Cuda, Vdpau, Software],
            Self::Windows => &[D3d11Va, Software],
            Self::Apple => &[VideoToolbox, Software],
            Self::Android => &[MediaCodec, Software],
            #[cfg(any(test, target_os = "vita"))]
            Self::Vita if format == Format::H264 => &[VitaH264, Software],
            #[cfg(any(test, target_os = "vita"))]
            Self::Vita => &[Software],
            Self::Other => &[Software],
        }
    }
}

pub const SLICES_PER_FRAME: u8 = 4;
pub const MAX_PACKET_BYTES: usize = 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Backend {
    Software,
    NvTegra,
    D3d11Va,
    Vaapi,
    Cuda,
    Vdpau,
    VideoToolbox,
    MediaCodec,
    #[cfg(any(test, target_os = "vita"))]
    VitaH264,
}

impl Backend {
    pub fn direct_frames(self, d3d_shared_device: bool) -> bool {
        matches!(self, Self::NvTegra | Self::VideoToolbox | Self::MediaCodec)
            || (self == Self::D3d11Va && d3d_shared_device)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThreadMode {
    Single,
    Slice,
    Av1Bounded,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ThreadPlan {
    pub mode: ThreadMode,
    pub count: i32,
    pub low_delay: bool,
    pub disable_film_grain: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct Config {
    pub format: Format,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub threads: i32,
    pub low_delay: bool,
    pub hardware: bool,
    /// Switch HEVC only. Keep the clock FFmpeg requests when NVDEC opens
    /// instead of scaling it to the load: faster pictures, more power.
    pub full_clock: bool,
    pub queue_depth: u16,
}

impl Config {
    pub fn new(format: Format, width: u32, height: u32) -> Self {
        Self {
            format,
            width,
            height,
            fps: 60,
            threads: 4,
            low_delay: true,
            hardware: false,
            full_clock: false,
            queue_depth: 1,
        }
    }

    pub fn threading(
        self,
        platform: Platform,
        backend: Backend,
        slice_support: bool,
    ) -> ThreadPlan {
        let switch = platform == Platform::Switch;
        let single = ThreadPlan {
            mode: ThreadMode::Single,
            count: 1,
            low_delay: self.low_delay,
            disable_film_grain: false,
        };
        if backend != Backend::Software {
            return single;
        }
        if self.format.av1() {
            let count = if switch {
                if self.threads <= 0 {
                    3
                } else {
                    self.threads.min(3)
                }
            } else {
                self.threads.clamp(0, 8)
            };
            return ThreadPlan {
                mode: ThreadMode::Av1Bounded,
                count,
                disable_film_grain: switch,
                ..single
            };
        }
        if slice_support && self.threads > 1 {
            return ThreadPlan {
                mode: ThreadMode::Slice,
                count: if switch {
                    self.threads.min(3)
                } else {
                    self.threads
                },
                low_delay: false,
                ..single
            };
        }
        single
    }
}

#[test]
fn vita_only_offers_hardware_h264_and_never_spawns_hardware_slice_workers() {
    use Backend::{Software, VitaH264};
    let vita = Platform::Vita;
    assert_eq!(vita.candidates(Format::H264, true), [VitaH264, Software]);
    assert_eq!(vita.candidates(Format::H264, false), [Software]);
    assert_eq!(vita.candidates(Format::HevcMain10, true), [Software]);
    assert!(vita.candidates(Format::Av1, true).is_empty());
    assert!(vita.candidates(Format::Av1Main10, false).is_empty());
    let cfg = Config::new(Format::H264, 960, 544);
    assert_eq!(cfg.threading(vita, VitaH264, true).mode, ThreadMode::Single);
    assert_eq!(
        cfg.threading(vita, Software, false).mode,
        ThreadMode::Single
    );
    assert_eq!(cfg.threading(vita, Software, true).mode, ThreadMode::Slice);
}
