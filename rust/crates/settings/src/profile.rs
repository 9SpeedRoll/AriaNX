use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AspectRatio {
    #[serde(rename = "16:9")]
    Wide,
    #[serde(rename = "4:3")]
    Standard,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum VideoCodec {
    H264,
    H265,
    #[serde(rename = "AV1")]
    Av1,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AudioBackend {
    Sdl,
    Audren,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ScaleMode {
    Fit,
    Fill,
    Stretch,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PointerMode {
    Multitouch,
    Absolute,
    AbsoluteSwapped,
    NaturalTrackpad,
    GamingTrackpad,
    Disabled,
}

impl PointerMode {
    /// Four user-facing choices share the six existing profile encodings.
    pub fn choice(self) -> usize {
        match self {
            Self::NaturalTrackpad | Self::GamingTrackpad => 0,
            Self::Multitouch => 1,
            Self::Absolute | Self::AbsoluteSwapped => 2,
            Self::Disabled => 3,
        }
    }

    /// Selecting the current family must not discard an advanced setting.
    pub fn with_choice(self, index: usize) -> Self {
        if self.choice() == index {
            return self;
        }
        match index {
            0 => Self::NaturalTrackpad,
            1 => Self::Multitouch,
            2 => Self::Absolute,
            3 => Self::Disabled,
            _ => self,
        }
    }

    pub fn with_gaming(self, enabled: bool) -> Self {
        match (self, enabled) {
            (Self::NaturalTrackpad, true) => Self::GamingTrackpad,
            (Self::GamingTrackpad, false) => Self::NaturalTrackpad,
            _ => self,
        }
    }

    pub fn with_swapped(self, enabled: bool) -> Self {
        match (self, enabled) {
            (Self::Absolute, true) => Self::AbsoluteSwapped,
            (Self::AbsoluteSwapped, false) => Self::Absolute,
            _ => self,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PacingPreset {
    Extreme,
    LowLatency,
    Balanced,
    Smooth,
}

impl PacingPreset {
    /// Switch simulation replay at 12.5 Mbps favors alignment for Balanced
    /// (fewer hitches, but older pictures and slower stall recovery). Low
    /// Latency and Smooth showed younger pictures but more hitches with it.
    /// Extreme stays immediate by design. These are not scanout measurements.
    pub fn vsync_default(self) -> bool {
        matches!(self, Self::Balanced)
    }

    pub const ALL: [Self; 4] = [
        Self::Extreme,
        Self::LowLatency,
        Self::Balanced,
        Self::Smooth,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Extreme => "Extreme",
            Self::LowLatency => "Low Latency",
            Self::Balanced => "Balanced",
            Self::Smooth => "Smooth",
        }
    }
}

/// Named profile values. Use from_json and to_json for legacy compatibility.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Profile {
    /// Session-only association with the legacy per-host launch sidecar.
    /// Neither saved profiles nor imported JSON can set this field.
    #[serde(skip)]
    pub apollo: crate::ApolloLaunch,
    pub id: String,
    pub name: String,
    pub resolution_height: i32,
    pub aspect_ratio: AspectRatio,
    pub fps: i32,
    pub client_refresh_rate_x100: i32,
    pub bitrate_kbps: i32,
    pub video_codec: VideoCodec,
    pub request_hdr: bool,
    pub decoder_threads: i32,
    pub native_resolution_scale: i32,
    pub use_hw_decoding: bool,
    pub force_full_range_video: bool,
    pub prevent_packet_loss: bool,
    pub low_latency_pacing: bool,
    // Keep the old on/off value readable by older clients.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub balanced_pacing: bool,
    /// Never infer the unpaced mode from a legacy low-latency toggle.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub extreme_pacing: bool,
    pub frames_queue_size: i32,
    pub packet_size: i32,
    // Older builds wrote true even when the user never touched the toggle.
    #[serde(rename = "adaptive_socket_buffer_opt_in")]
    pub adaptive_socket_buffer: bool,
    pub custom_resolution_enabled: bool,
    pub custom_width: i32,
    pub custom_height: i32,
    pub scale_mode: ScaleMode,
    pub remember_zoom_pan: bool,
    pub upscaling_mode: i32,
    pub dithering: bool,
    pub dithering_strength: f32,
    pub rcas: bool,
    pub rcas_strength: f32,
    pub fsr_preset: i32,
    pub playstation_controller: bool,
    pub forward_motion: bool,
    pub console_motion_fallback: bool,
    pub hidden: bool,
    pub stream_audio_configuration: i32,
    pub play_audio_on_pc: bool,
    pub audio_backend: AudioBackend,
    pub volume_amplification: bool,
    pub volume: i32,
    pub sops: bool,
    pub terminate_app_on_disconnect: bool,
    pub keyboard_type: i32,
    pub keyboard_type_override: bool,
    pub keyboard_locale: i32,
    pub keyboard_fingers: i32,
    pub pointer_mode: PointerMode,
    pub swap_mouse_keys: bool,
    pub swap_mouse_scroll: bool,
    pub swap_mouse_sticks: bool,
    pub mouse_speed_multiplier: i32,
    pub mouse_wheel_percent: i32,
    pub swap_ui_ab: bool,
    pub swap_ui_xy: bool,
    pub deadzone_left: f32,
    pub deadzone_right: f32,
    pub rumble_force: f32,
    pub swap_stick_to_dpad: bool,
    pub mapping_layout_title: String,
}
impl Default for Profile {
    fn default() -> Self {
        Self {
            apollo: Default::default(),
            id: String::new(),
            name: "Profile".into(),
            resolution_height: 720,
            aspect_ratio: AspectRatio::Wide,
            fps: 60,
            client_refresh_rate_x100: 0,
            bitrate_kbps: 10000,
            video_codec: VideoCodec::H264,
            request_hdr: false,
            decoder_threads: 4,
            native_resolution_scale: 100,
            use_hw_decoding: true,
            force_full_range_video: false,
            prevent_packet_loss: false,
            low_latency_pacing: false,
            balanced_pacing: false,
            extreme_pacing: false,
            frames_queue_size: 3,
            packet_size: 0,
            adaptive_socket_buffer: false,
            custom_resolution_enabled: false,
            custom_width: 1920,
            custom_height: 1080,
            scale_mode: ScaleMode::Fill,
            remember_zoom_pan: false,
            upscaling_mode: 0,
            dithering: false,
            dithering_strength: 3.0,
            rcas: false,
            rcas_strength: 0.2,
            fsr_preset: 0,
            playstation_controller: false,
            forward_motion: true,
            console_motion_fallback: false,
            hidden: false,
            stream_audio_configuration: 0,
            play_audio_on_pc: false,
            audio_backend: AudioBackend::Audren,
            volume_amplification: false,
            volume: 100,
            sops: false,
            terminate_app_on_disconnect: false,
            keyboard_type: 0,
            keyboard_type_override: false,
            keyboard_locale: 0,
            keyboard_fingers: 3,
            pointer_mode: PointerMode::NaturalTrackpad,
            swap_mouse_keys: false,
            swap_mouse_scroll: false,
            swap_mouse_sticks: false,
            mouse_speed_multiplier: 47,
            mouse_wheel_percent: 100,
            swap_ui_ab: false,
            swap_ui_xy: false,
            deadzone_left: 0.0,
            deadzone_right: 0.0,
            rumble_force: 1.0,
            swap_stick_to_dpad: false,
            mapping_layout_title: String::new(),
        }
    }
}

/// Ties prefer 720p, then the lowest equally close preset.
pub fn normalize_height(height: i32) -> i32 {
    if height == -1 {
        return -1;
    }
    let presets: &[i32] = if crate::limits().desktop {
        &[720, 360, 480, 540, 1080, 1440, 2160]
    } else {
        &[720, 360, 480, 540, 1080, 1440]
    };
    presets
        .iter()
        .copied()
        .min_by_key(|&v| height.abs_diff(v))
        .unwrap()
}

pub(crate) fn bounded(v: f32, min: f32, max: f32, default: f32) -> f32 {
    if v.is_finite() {
        v.clamp(min, max)
    } else {
        default
    }
}

fn custom_dimension(n: i32, fallback: i32) -> i32 {
    if n < 160 {
        fallback
    } else {
        n.min(7680)
    }
}

fn fsr_strength(preset: i32) -> Option<f32> {
    match preset {
        1 => Some(0.50),
        2 => Some(0.35),
        3 => Some(0.20),
        _ => None,
    }
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Scope {
    Global,
    Named,
}

impl Profile {
    /// SDP is sent before FFmpeg opens the decoder. AV1 uses its own thread
    /// plan, and hardware decoding does not use FFmpeg slice workers.
    pub fn request_slice_threads(&self) -> bool {
        !self.use_hw_decoding && self.decoder_threads > 1 && self.video_codec != VideoCodec::Av1
    }

    pub fn pacing_preset(&self) -> PacingPreset {
        if !self.low_latency_pacing {
            PacingPreset::Smooth
        } else if self.balanced_pacing {
            PacingPreset::Balanced
        } else if self.extreme_pacing {
            PacingPreset::Extreme
        } else {
            PacingPreset::LowLatency
        }
    }

    pub fn set_pacing_preset(&mut self, preset: PacingPreset) {
        self.low_latency_pacing = preset != PacingPreset::Smooth;
        self.balanced_pacing = preset == PacingPreset::Balanced;
        self.extreme_pacing = preset == PacingPreset::Extreme;
    }

    pub fn normalize(&mut self) {
        self.normalize_for(Scope::Named);
    }

    pub(crate) fn normalize_for(&mut self, scope: Scope) {
        let global = scope == Scope::Global;
        if self.name.is_empty() {
            self.name = "Profile".into();
        }
        self.resolution_height = if global {
            self.global_resolution_height()
        } else {
            normalize_height(self.resolution_height)
        };
        if self.fps <= 0 {
            self.fps = 60;
        }
        self.client_refresh_rate_x100 = self.client_refresh_rate_x100.max(0);
        if self.bitrate_kbps <= 0 {
            self.bitrate_kbps = 10000;
        }
        if self.decoder_threads < 0 {
            self.decoder_threads = 4;
        }
        if !matches!(self.native_resolution_scale, 50 | 75 | 100 | 200) {
            self.native_resolution_scale = 100;
        }
        // The global stream uses switch_channel's full depth. Imported
        // StreamConfigProfile values are always capped at five.
        self.frames_queue_size = self.frames_queue_size.clamp(1, if global { 16 } else { 5 });
        self.packet_size = clamp_packet_size(self.packet_size);
        self.custom_width = custom_dimension(self.custom_width, 1920);
        self.custom_height = custom_dimension(self.custom_height, 1080);
        self.dithering_strength = bounded(self.dithering_strength, 1., 10., 3.);
        self.rcas_strength = bounded(self.rcas_strength, 0., 1., 0.2);
        self.clear_mismatched_fsr_preset();
        self.deadzone_left = bounded(self.deadzone_left, 0., 1., 0.);
        self.deadzone_right = bounded(self.deadzone_right, 0., 1., 0.);
        self.rumble_force = bounded(self.rumble_force, 0., 1., 1.);
        self.mouse_speed_multiplier = self.mouse_speed_multiplier.clamp(0, 100);
        self.mouse_wheel_percent = self.mouse_wheel_percent.clamp(1, 100);
        self.volume = self.volume.clamp(
            0,
            if global && self.volume_amplification {
                500
            } else {
                100
            },
        );
        if !(0..=3).contains(&self.keyboard_type) {
            self.keyboard_type = 0;
        }
        if !global || self.keyboard_fingers != -1 {
            self.keyboard_fingers = self.keyboard_fingers.clamp(0, 10);
        }
        self.keyboard_locale = self.keyboard_locale.max(0);
    }

    /// Keep imported heights between presets only while their aspect ratio
    /// fits the Switch decoder. This is also the editor's post-edit value.
    pub fn global_resolution_height(&self) -> i32 {
        let widest = if crate::limits().desktop { 7680 } else { 4096 };
        if self.resolution_height <= 0 || self.resolution_width() > widest {
            normalize_height(self.resolution_height)
        } else {
            self.resolution_height
        }
    }

    pub fn resolution_width(&self) -> i32 {
        let h = i64::from(self.resolution_height.max(0));
        let width = match self.aspect_ratio {
            AspectRatio::Wide => h * 16 / 9,
            AspectRatio::Standard => h * 4 / 3,
        };
        width.min(i32::MAX as i64) as i32
    }

    pub fn high_resolution_may_lag(&self) -> bool {
        // Use the launch dimensions, including custom-size normalization and
        // YUV rounding. Of the supported native scales, only 2x reaches 1440
        // on either a handheld (720p) or a docked (1080p) Switch.
        self.dimensions(1280, 720).1 >= 1440
    }

    pub fn resolved_packet_size(&self) -> i32 {
        match clamp_packet_size(self.packet_size) {
            0 | 1392 if self.prevent_packet_loss => 1024,
            0 => 1392,
            size => size,
        }
    }

    /// Off clears the preset, retaining manual upscaler and sharpening values.
    pub fn set_fsr_preset(&mut self, preset: i32) {
        self.fsr_preset = 0;
        if let Some(strength) = fsr_strength(preset) {
            self.fsr_preset = preset;
            self.upscaling_mode = 2;
            self.rcas = true;
            self.rcas_strength = strength;
        }
    }

    /// The preset describes the selected controls. Manual edits take priority.
    /// Match ProfileEditorDialog's tolerance for rounding the RCAS slider.
    pub fn clear_mismatched_fsr_preset(&mut self) {
        if !fsr_strength(self.fsr_preset).is_some_and(|strength| {
            self.upscaling_mode == 2 && self.rcas && (self.rcas_strength - strength).abs() < 0.001
        }) {
            self.fsr_preset = 0;
        }
    }

    pub fn from_json(value: Value) -> serde_json::Result<Self> {
        Self::from_json_for(value, Scope::Named)
    }

    pub(crate) fn from_json_for(mut value: Value, scope: Scope) -> serde_json::Result<Self> {
        if let Some(row) = value.as_object_mut() {
            // Some imports specify only a preset. Expand it once, without
            // overwriting explicit controls or reviving a disabled upscaler.
            if let Some(strength) = row
                .get("fsr_preset")
                .and_then(Value::as_i64)
                .and_then(|n| i32::try_from(n).ok())
                .and_then(fsr_strength)
            {
                if row.entry("upscaling_mode").or_insert(json!(2)).as_i64() == Some(2) {
                    row.entry("rcas").or_insert(json!(true));
                    row.entry("rcas_strength").or_insert(json!(strength));
                }
            }
            if let Some(swap) = row.get("swap_ui_keys").and_then(Value::as_bool) {
                row.entry("swap_ui_ab").or_insert(json!(swap));
                row.entry("swap_ui_xy").or_insert(json!(swap));
            }
            if let Some(v) = row.get_mut("aspect_ratio") {
                *v = if *v == 1 || *v == "4x3" || *v == "4:3" {
                    json!("4:3")
                } else {
                    json!("16:9")
                };
            }
            if let Some(v) = row.get_mut("audio_backend") {
                *v = if *v == 1 || *v == "audren" {
                    json!("audren")
                } else {
                    json!("sdl")
                };
            }
            if let Some(v) = row.get_mut("video_codec") {
                *v = match v.as_str() {
                    Some("H264" | "h264") => json!("H264"),
                    Some("AV1" | "av1") => json!("AV1"),
                    _ => json!("H265"),
                };
            }
            if let Some(v) = row.get_mut("scale_mode") {
                if *v != "fit" && *v != "stretch" {
                    *v = json!("fill");
                }
            }
            if row
                .get("pointer_mode")
                .and_then(|v| serde_json::from_value::<PointerMode>(v.clone()).ok())
                .is_none()
            {
                if row.get("touchscreen_mouse_mode") == Some(&Value::Bool(true)) {
                    row.insert("pointer_mode".into(), json!("multitouch"));
                } else {
                    row.remove("pointer_mode");
                }
            }
        }
        let mut profile: Self = serde_json::from_value(value)?;
        profile.normalize_for(scope);
        Ok(profile)
    }

    pub fn to_json(&self) -> Value {
        let mut profile = self.clone();
        profile.normalize();
        profile.fields()
    }

    /// Serialize already normalized settings without imposing named preset limits.
    pub(crate) fn fields(&self) -> Value {
        let mut value = json!(self);
        value["touchscreen_mouse_mode"] = json!(self.pointer_mode == PointerMode::Multitouch);
        value["swap_ui_keys"] = json!(self.swap_ui_ab || self.swap_ui_xy);
        value
    }
}

fn clamp_packet_size(size: i32) -> i32 {
    if size <= 0 {
        0
    } else {
        size.clamp(200, 65535)
    }
}
