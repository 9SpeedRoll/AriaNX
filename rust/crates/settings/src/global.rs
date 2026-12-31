use crate::{AudioBackend, Profile, VideoCodec};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

/// Zero leaves gameplay sampling uncapped.
pub const INPUT_RATES: [u16; 5] = [125, 250, 500, 1000, 0];

const TAILSCALE_HOSTNAME: &str = "arianx-rust";

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HostDeviceOs {
    Windows,
    MacOs,
    Linux,
}

/// Device-wide menu palette. Stream profiles cannot override this choice.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Theme {
    #[default]
    AriaDark,
    AriaLight,
    Pink,
    /// Switch Light in the picker. Keep the original saved name.
    BorealisGrey,
    SwitchDark,
}

/// Global-only options. Contains the NetBird setup key, so it intentionally
/// does not implement Debug.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GlobalSettings {
    #[serde(
        rename = "rust_performance_profile",
        skip_serializing_if = "String::is_empty"
    )]
    pub performance_profile: String,
    pub jitter_buffer: bool,
    pub spike_buffer: bool,
    pub gradual_release: bool,
    pub preallocate_frames: bool,
    /// Opt in to display timing feedback for compatible Rubylight hosts on Switch.
    #[serde(rename = "rust_rubylight_phase_lock")]
    pub rubylight_phase_lock: bool,
    /// Switch draws into three images with swap interval 0 unless this is set.
    /// It restores two images and interval 1.
    #[serde(rename = "rust_disable_triple_buffer")]
    pub disable_triple_buffer: bool,
    /// Request swapchain images early during startup only. Applied on reconnect.
    #[serde(rename = "rust_early_image_acquisition")]
    pub early_image_acquisition: bool,
    /// Allow Switch to skip a decoded frame to catch up after sustained display backlog.
    #[serde(rename = "rust_auto_display_queue_recovery")]
    pub auto_display_queue_recovery: bool,
    /// Align Switch pacing with the display's VSync. Device-wide, so stream
    /// profiles cannot override it.
    #[serde(rename = "rust_vsync_aligned_pacing")]
    pub vsync_aligned_pacing: bool,
    pub stream_encryption: bool,
    pub click_by_tap: bool,
    pub wireguard_enabled: bool,
    pub wireguard_config_path: String,
    pub remote_access_provider: i32,
    pub netbird_server: String,
    pub netbird_setup_key: String,
    pub netbird_config_path: String,
    pub tailscale_control_host: String,
    pub tailscale_control_port: i32,
    pub tailscale_control_public_key: String,
    pub tailscale_hostname: String,
    pub tailscale_auth_key_path: String,
    pub netbird_direct_udp: bool,
    pub remote_access_prefer_lan: bool,
    pub remote_access_auto_connect: bool,
    pub show_host_web_config: bool,
    pub show_performance_tab: bool,
    /// Hiding the page suspends diagnostics without erasing saved choices.
    #[serde(rename = "rust_show_developer_options")]
    pub show_developer_options: bool,
    /// Animate the connection screen until the first video frame on Switch.
    #[serde(rename = "rust_animate_stream_startup")]
    pub animate_stream_startup: bool,
    #[serde(rename = "rust_pairing_name")]
    pub pairing_name: String,
    pub host_device_os: HostDeviceOs,
    pub write_log: bool,
    pub record_diag_logs: bool,
    #[serde(rename = "rust_pinch_to_zoom")]
    pub pinch_to_zoom: bool,
    pub disable_overlay_swipe: bool,
    pub overlay_hold_time: i32,
    pub mouse_input_hold_time: i32,
    pub current_mapping_layout: i32,
    pub app_locale: String,
    // Imported clients may use "theme" for unrelated settings.
    #[serde(rename = "rust_theme")]
    pub theme: Theme,
    pub debug_stats_corner: i32,
    pub overlay_system_button: i32,
    #[serde(rename = "rust_input_poll_hz")]
    pub input_poll_hz: u16,
    /// Claim the USB mouse and read its reports directly. Switch only.
    #[serde(rename = "rust_raw_usb_mouse")]
    pub raw_usb_mouse: bool,
    pub guide_system_button: i32,
    /// Absent means the platform default (Back + Start). An empty list disables it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub overlay_buttons: Option<Vec<i32>>,
    pub mouse_input_buttons: Vec<i32>,
    pub guide_key_buttons: Vec<i32>,
}
impl Default for GlobalSettings {
    fn default() -> Self {
        Self {
            performance_profile: String::new(),
            jitter_buffer: false,
            spike_buffer: false,
            gradual_release: false,
            preallocate_frames: false,
            rubylight_phase_lock: false,
            disable_triple_buffer: false,
            early_image_acquisition: true,
            auto_display_queue_recovery: true,
            vsync_aligned_pacing: Self::DEFAULT_VSYNC_ALIGNED_PACING,
            stream_encryption: false,
            click_by_tap: false,
            wireguard_enabled: false,
            wireguard_config_path: String::new(),
            remote_access_provider: 0,
            netbird_server: "https://api.netbird.io:443".into(),
            netbird_setup_key: String::new(),
            netbird_config_path: String::new(),
            tailscale_control_host: "controlplane.tailscale.com".into(),
            tailscale_control_port: 443,
            tailscale_control_public_key:
                "mkey:7d2792f9c98d753d2042471536801949104c247f95eac770f8fb321595e2173b".into(),
            tailscale_hostname: TAILSCALE_HOSTNAME.into(),
            tailscale_auth_key_path: String::new(),
            netbird_direct_udp: false,
            remote_access_prefer_lan: true,
            remote_access_auto_connect: false,
            show_host_web_config: false,
            show_performance_tab: true,
            show_developer_options: false,
            animate_stream_startup: true,
            pairing_name: String::new(),
            host_device_os: HostDeviceOs::Windows,
            write_log: false,
            record_diag_logs: false,
            pinch_to_zoom: false,
            disable_overlay_swipe: false,
            overlay_hold_time: 0,
            mouse_input_hold_time: 0,
            current_mapping_layout: 0,
            app_locale: "auto".into(),
            theme: Theme::default(),
            debug_stats_corner: 0,
            overlay_system_button: 0,
            input_poll_hz: 250,
            raw_usb_mouse: false,
            guide_system_button: 0,
            overlay_buttons: None,
            mouse_input_buttons: Vec::new(),
            guide_key_buttons: Vec::new(),
        }
    }
}

impl GlobalSettings {
    /// For new installs, files without the key and the default shown in menus.
    pub const DEFAULT_VSYNC_ALIGNED_PACING: bool = true;

    pub fn normalize(&mut self) {
        self.pairing_name = self.pairing_name.trim().to_owned();
        if self.pairing_name.chars().count() > 32 || self.pairing_name.contains(char::is_control) {
            self.pairing_name.clear();
        }
        if !INPUT_RATES.contains(&self.input_poll_hz) {
            self.input_poll_hz = 250;
        }
        if !matches!(self.remote_access_provider, 0 | 1 | 2 | 4) {
            self.remote_access_provider = 0;
        }
        self.tailscale_control_port = self.tailscale_control_port.clamp(1, 65535);
        // Earlier Rust builds wrote the C++ default even before first login.
        if matches!(self.tailscale_hostname.trim(), "" | "artemis-switch") {
            self.tailscale_hostname = TAILSCALE_HOSTNAME.into();
        }
        if !(0..=3).contains(&self.debug_stats_corner) {
            self.debug_stats_corner = 0;
        }
        if !matches!(
            self.app_locale.as_str(),
            "auto"
                | "en-US"
                | "fr"
                | "de"
                | "es"
                | "it"
                | "ja"
                | "ko"
                | "pt-BR"
                | "ru"
                | "zh-Hans"
                | "zh-Hant"
        ) {
            self.app_locale = "auto".into();
        }
    }
}

// settings.json and profile.json use different names for these values.
const RENAMES: &[(&str, &str)] = &[
    ("resolution_height", "resolution"),
    ("bitrate_kbps", "bitrate"),
    ("request_hdr", "enable_hdr"),
    ("dithering", "enable_dithering"),
    ("rcas", "enable_rcas"),
    ("play_audio_on_pc", "play_audio"),
    ("volume", "stream_volume"),
    ("deadzone_left", "deadzone_stick_left"),
    ("deadzone_right", "deadzone_stick_right"),
    ("swap_stick_to_dpad", "swap_joycon_stick_to_dpad"),
];
/// The Switch integer sliders discard fractional percentages. Allow for
/// float error at whole steps such as 53 / 100 and after controller nudges.
pub fn whole_percent(progress: f32) -> i32 {
    ((progress.clamp(0., 1.) + f32::EPSILON) * 100.) as i32
}

const PERCENTAGES: [&str; 4] = [
    "deadzone_left",
    "deadzone_right",
    "rcas_strength",
    "rumble_force",
];
const PROFILE_ONLY: &[&str] = &[
    "id",
    "name",
    "fsr_preset",
    "hidden",
    "keyboard_type_override",
    "mapping_layout_title",
    "force_full_range_video",
    "prevent_packet_loss",
    "packet_size",
    "adaptive_socket_buffer_opt_in",
    "custom_resolution_enabled",
    "custom_width",
    "custom_height",
    "scale_mode",
    "remember_zoom_pan",
    "forward_motion",
    "console_motion_fallback",
    "pointer_mode",
];

pub(crate) fn decode(mut row: Map<String, Value>) -> serde_json::Result<(GlobalSettings, Profile)> {
    if let Some(os) = row.get_mut("host_device_os") {
        *os = if *os == "macos" || *os == 1 {
            json!("macos")
        } else if *os == "linux" || *os == 2 {
            json!("linux")
        } else {
            json!("windows")
        };
    }
    if row
        .get("rust_input_poll_hz")
        .is_some_and(|v| u16::deserialize(v).is_err())
    {
        row.remove("rust_input_poll_hz");
    }
    // Unrecognized palettes must not prevent opening an otherwise valid library.
    if row
        .get("rust_theme")
        .is_some_and(|v| Theme::deserialize(v).is_err())
    {
        row.remove("rust_theme");
    }
    // Expand the old opt-in once. Explicit individual preferences win.
    if row.remove("rust_soup") == Some(json!(true)) {
        for key in [
            "jitter_buffer",
            "spike_buffer",
            "gradual_release",
            "preallocate_frames",
        ] {
            row.entry(key).or_insert(json!(true));
        }
    }
    let mut global: GlobalSettings = serde_json::from_value(Value::Object(row.clone()))?;
    global.normalize();
    for &key in PROFILE_ONLY {
        row.remove(key);
    }
    for &(profile, setting) in RENAMES {
        if let Some(v) = row.remove(setting) {
            row.insert(profile.into(), v);
        }
    }
    for key in PERCENTAGES {
        if let Some(v) = row.get_mut(key) {
            if let Some(percent) = v.as_i64() {
                *v = json!(percent as f32 / 100.0);
            }
        }
    }
    let codec = match row.get("video_codec").and_then(Value::as_i64) {
        Some(0) => "H264",
        Some(2) => "AV1",
        _ => "H265",
    };
    row.insert("video_codec".into(), json!(codec));
    // Switch uses audren on global settings load, even for older SDL saves.
    row.insert("audio_backend".into(), json!("audren"));
    if row.get("enable_upscaling") == Some(&Value::Bool(true)) {
        row.entry("upscaling_mode").or_insert(json!(2));
    }
    let mut p = Profile::from_json_for(Value::Object(row), crate::profile::Scope::Global)?;
    if !matches!(p.upscaling_mode, 2..=4) {
        p.upscaling_mode = 0;
    }
    Ok((global, p))
}

pub(crate) fn encode(global: &GlobalSettings, stream: &Profile) -> Value {
    let mut global = global.clone();
    global.normalize();
    let mut row = json!(global);
    // Older clients still read this flag. Replace any saved relay-only preference.
    row["tailscale_direct_connections"] = json!(true);
    let Value::Object(mut fields) = stream.fields() else {
        unreachable!()
    };
    for &key in PROFILE_ONLY {
        fields.remove(key);
    }
    for key in PERCENTAGES {
        if let Some(v) = fields.get_mut(key) {
            *v = json!((v.as_f64().unwrap_or_default() * 100.).round() as i32);
        }
    }
    fields.insert(
        "dithering_strength".into(),
        json!(stream.dithering_strength.round() as i32),
    );
    fields.insert(
        "video_codec".into(),
        json!(match stream.video_codec {
            VideoCodec::H264 => 0,
            VideoCodec::H265 => 1,
            VideoCodec::Av1 => 2,
        }),
    );
    fields.insert(
        "audio_backend".into(),
        json!(i32::from(stream.audio_backend == AudioBackend::Audren)),
    );
    fields.insert("enable_upscaling".into(), json!(stream.upscaling_mode != 0));
    for &(profile, setting) in RENAMES {
        if let Some(v) = fields.remove(profile) {
            fields.insert(setting.into(), v);
        }
    }
    row.as_object_mut().unwrap().extend(fields);
    row
}
