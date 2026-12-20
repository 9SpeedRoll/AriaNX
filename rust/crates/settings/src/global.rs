use crate::{AudioBackend, Profile, VideoCodec};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

const TAILSCALE_HOSTNAME: &str = "arianx-rust";

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HostDeviceOs {
    Windows,
    MacOs,
    Linux,
}

/// Global-only options. Contains the NetBird setup key, so it intentionally
/// does not implement Debug.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GlobalSettings {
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
    pub tailscale_direct_connections: bool,
    pub netbird_direct_udp: bool,
    pub remote_access_prefer_lan: bool,
    pub remote_access_auto_connect: bool,
    pub show_host_web_config: bool,
    pub show_performance_tab: bool,
    pub host_device_os: HostDeviceOs,
    pub write_log: bool,
    pub record_diag_logs: bool,
    pub disable_overlay_swipe: bool,
    pub overlay_hold_time: i32,
    pub mouse_input_hold_time: i32,
    pub current_mapping_layout: i32,
    pub app_locale: String,
    pub debug_stats_corner: i32,
    pub overlay_system_button: i32,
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
            tailscale_direct_connections: false,
            netbird_direct_udp: false,
            remote_access_prefer_lan: true,
            remote_access_auto_connect: false,
            show_host_web_config: true,
            show_performance_tab: true,
            host_device_os: HostDeviceOs::Windows,
            write_log: false,
            record_diag_logs: false,
            disable_overlay_swipe: false,
            overlay_hold_time: 0,
            mouse_input_hold_time: 0,
            current_mapping_layout: 0,
            app_locale: "auto".into(),
            debug_stats_corner: 0,
            overlay_system_button: 0,
            guide_system_button: 0,
            overlay_buttons: None,
            mouse_input_buttons: Vec::new(),
            guide_key_buttons: Vec::new(),
        }
    }
}

impl GlobalSettings {
    pub fn normalize(&mut self) {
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
    let disable_gesture = row.get("keyboard_fingers").and_then(Value::as_i64) == Some(-1);
    let volume = row.get("volume").and_then(Value::as_i64);
    let mut p = Profile::from_json(Value::Object(row))?;
    // Profile normalization caps named presets at 100. A global stream can
    // retain the amplified overlay slider's full range across launches.
    if let Some(volume) = volume.filter(|_| p.volume_amplification) {
        p.volume = volume.clamp(0, 500) as i32;
    }
    if disable_gesture {
        p.keyboard_fingers = -1;
    }
    if !matches!(p.upscaling_mode, 2..=4) {
        p.upscaling_mode = 0;
    }
    Ok((global, p))
}

pub(crate) fn encode(global: &GlobalSettings, stream: &Profile) -> Value {
    let mut global = global.clone();
    global.normalize();
    let mut row = json!(global);
    let Value::Object(mut fields) = stream.to_json() else {
        unreachable!()
    };
    for &key in PROFILE_ONLY {
        fields.remove(key);
    }
    if stream.keyboard_fingers == -1 {
        fields.insert("keyboard_fingers".into(), json!(-1));
    }
    if stream.volume_amplification {
        fields.insert("volume".into(), json!(stream.volume.clamp(0, 500)));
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
