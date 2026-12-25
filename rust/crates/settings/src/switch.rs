use crate::Profile;
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, Ordering};

pub const FRAME_RATES: [i32; 5] = [30, 40, 60, 90, 120];
/// (integer FPS, refresh rate ×100, label) in selector order.
pub const FRAME_RATE_PRESETS: [(i32, i32, &str); 7] = [
    (30, 0, "30 FPS"),
    (40, 0, "40 FPS"),
    (60, 5994, "59.94 FPS (NTSC)"),
    (60, 0, "60 FPS"),
    (90, 0, "90 FPS"),
    (120, 11988, "119.88 FPS (NTSC)"),
    (120, 0, "120 FPS"),
];
/// The Switch's presets first, so their positions do not move.
const DESKTOP_FRAME_RATE_PRESETS: [(i32, i32, &str); 10] = {
    let [a, b, c, d, e, f, g] = FRAME_RATE_PRESETS;
    let high = [
        (144, 0, "144 FPS"),
        (165, 0, "165 FPS"),
        (240, 0, "240 FPS"),
    ];
    [a, b, c, d, e, f, g, high[0], high[1], high[2]]
};
pub fn frame_rate_presets() -> &'static [(i32, i32, &'static str)] {
    if limits().desktop {
        &DESKTOP_FRAME_RATE_PRESETS
    } else {
        &FRAME_RATE_PRESETS
    }
}
const PIXELS: i32 = 1920 * 1080;

/// What the decoder and display of this client can use. The defaults are the
/// Switch limits. PC apps call [`use_desktop_limits`] before loading settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    pub desktop: bool,
    /// Longest custom width and height.
    pub custom_axis: (i32, i32),
    /// Custom sizes above this many pixels are scaled down.
    pub custom_pixels: i32,
    pub max_bitrate_kbps: i32,
    pub max_fps: i32,
}

impl Limits {
    pub const SWITCH: Self = Self {
        desktop: false,
        custom_axis: (1920, 1920),
        custom_pixels: PIXELS,
        max_bitrate_kbps: 100_000,
        max_fps: 120,
    };
    pub const DESKTOP: Self = Self {
        desktop: true,
        custom_axis: (7680, 4320),
        custom_pixels: 7680 * 4320,
        max_bitrate_kbps: 500_000,
        max_fps: 240,
    };
    pub fn custom(self, width: i32, height: i32) -> (i32, i32) {
        let mut width = width.clamp(360, self.custom_axis.0);
        let mut height = height.clamp(360, self.custom_axis.1);
        let pixels = i64::from(width) * i64::from(height);
        if pixels > i64::from(self.custom_pixels) {
            let scale = (f64::from(self.custom_pixels) / pixels as f64).sqrt();
            width = ((f64::from(width) * scale) as i32 & !1).max(360);
            height = ((f64::from(height) * scale) as i32 & !1).max(360);
        }
        (width, height)
    }
}

static DESKTOP: AtomicBool = AtomicBool::new(false);

/// Lift the Switch limits for the rest of this process.
pub fn use_desktop_limits() {
    DESKTOP.store(true, Ordering::Relaxed);
}

pub fn limits() -> Limits {
    if DESKTOP.load(Ordering::Relaxed) {
        Limits::DESKTOP
    } else {
        Limits::SWITCH
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CustomResolution {
    pub custom_resolution_enabled: bool,
    pub width: i32,
    pub height: i32,
}

impl Default for CustomResolution {
    fn default() -> Self {
        Self {
            custom_resolution_enabled: false,
            width: 1920,
            height: 1080,
        }
    }
}

impl CustomResolution {
    pub fn normalized(mut self) -> Self {
        (self.width, self.height) = limits().custom(self.width, self.height);
        self
    }
}

impl Profile {
    pub fn custom_resolution(&self) -> CustomResolution {
        CustomResolution {
            custom_resolution_enabled: self.custom_resolution_enabled,
            width: self.custom_width,
            height: self.custom_height,
        }
        .normalized()
    }

    pub fn set_custom_resolution(&mut self, custom: CustomResolution) {
        let custom = custom.normalized();
        self.custom_resolution_enabled = custom.custom_resolution_enabled;
        self.custom_width = custom.width;
        self.custom_height = custom.height;
    }

    /// Even YUV dimensions before any virtual display override.
    /// The Switch pixel budget applies to custom sizes, not named 1440p presets.
    pub fn dimensions(&self, window_width: i32, window_height: i32) -> (i32, i32) {
        let (w, h) = if self.custom_resolution_enabled {
            let custom = self.custom_resolution();
            (custom.width, custom.height)
        } else if self.resolution_height == -1 {
            let scaled = |n: i32| {
                ((i64::from(n) * i64::from(self.native_resolution_scale) + 50) / 100)
                    .clamp(0, i64::from(i32::MAX - 1)) as i32
            };
            (scaled(window_width), scaled(window_height))
        } else {
            (self.resolution_width(), self.resolution_height)
        };
        let even = |n: i32| n.max(0).saturating_add(1) & !1;
        (even(w), even(h))
    }

    /// Starting point for this profile's size and refresh rate, in kbps.
    /// A display mode set for one Apollo host is not considered.
    /// 20 Mbps at 1080p60. The 0.75 exponent reflects that larger pictures
    /// need fewer bits per pixel. The codec is not considered.
    pub fn recommended_bitrate_kbps(&self, screen: (i32, i32)) -> i32 {
        let (w, h) = self.dimensions(screen.0, screen.1);
        let area = f64::from(w) * f64::from(h) / (1920. * 1080.);
        let rate = f64::from(self.refresh_rate_x100()) / 6000.;
        (20000. * area.powf(0.75) * rate).round() as i32
    }

    pub fn frame_rate_preset_index(&self) -> usize {
        let refresh = self.client_refresh_rate_x100.max(0);
        let matches = |rate: i32| {
            frame_rate_presets()
                .iter()
                .position(|&(fps, x100, _)| fps == self.fps && x100 == rate)
        };
        matches(refresh).or_else(|| matches(0)).unwrap_or_else(|| {
            // Preserve the original selector's tie break in favor of 60 FPS.
            let presets = frame_rate_presets();
            (0..presets.len()).fold(3, |best, i| {
                if self.fps.abs_diff(presets[i].0) < self.fps.abs_diff(presets[best].0) {
                    i
                } else {
                    best
                }
            })
        })
    }

    pub fn refresh_rate_x100(&self) -> i32 {
        if self.client_refresh_rate_x100 > 0 {
            self.client_refresh_rate_x100
        } else if self.fps > 0 {
            self.fps.saturating_mul(100)
        } else {
            6000
        }
    }
}

/// Validation for the custom resolution editor. Named profiles also allow
/// low-bitrate presets and 1440p, so do not apply these limits to them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SwitchStreamProfile {
    pub width: i32,
    pub height: i32,
    pub fps: i32,
    pub bitrate_kbps: i32,
    pub decoder_threads: i32,
    pub codec: String,
}
impl SwitchStreamProfile {
    pub fn validate(&self) -> Vec<&'static str> {
        let mut errors = Vec::new();
        if !(360..=1920).contains(&self.width) {
            errors.push("width must be between 360 and 1920");
        }
        if !(360..=1920).contains(&self.height) {
            errors.push("height must be between 360 and 1920");
        }
        if i64::from(self.width) * i64::from(self.height) > i64::from(PIXELS) {
            errors.push("resolution exceeds the Switch 1080p decode pixel budget");
        }
        if !FRAME_RATES.contains(&self.fps) {
            errors.push("fps must be 30, 40, 60, 90, or 120");
        }
        if !(1000..=100000).contains(&self.bitrate_kbps) {
            errors.push("bitrate must be between 1 and 100 Mbps");
        }
        if !matches!(self.decoder_threads, 0 | 2..=4) {
            errors.push("decoder threads must be 0, 2, 3, or 4");
        }
        if !matches!(self.codec.as_str(), "H264" | "HEVC" | "H265" | "AV1") {
            errors.push("codec must be H264, HEVC, or AV1");
        }
        errors
    }
    pub fn normalized(mut self) -> Self {
        let custom = CustomResolution {
            width: self.width,
            height: self.height,
            custom_resolution_enabled: true,
        }
        .normalized();
        self.width = custom.width;
        self.height = custom.height;
        self.fps = FRAME_RATES
            .into_iter()
            .min_by_key(|&n| n.abs_diff(self.fps))
            .unwrap();
        self.bitrate_kbps = self.bitrate_kbps.clamp(1000, 100000);
        if !matches!(self.decoder_threads, 0 | 2..=4) {
            self.decoder_threads = 2;
        }
        if !matches!(self.codec.as_str(), "H264" | "AV1") {
            self.codec = "HEVC".into();
        }
        self
    }
}

#[test]
fn desktop_limits_keep_sizes_the_switch_cannot_decode() {
    assert_eq!(Limits::SWITCH.custom(1920, 1920), (1440, 1440));
    assert_eq!(Limits::DESKTOP.custom(3440, 1440), (3440, 1440));
    assert_eq!(Limits::DESKTOP.custom(3840, 2160), (3840, 2160));
    assert_eq!(Limits::DESKTOP.custom(10000, 100), (7680, 360));
}
