use crate::{
    global, storage, CustomResolution, GlobalSettings, PointerSettings, Profile, ProfileStore,
    VideoCodec, ZoomPan,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{collections::BTreeMap, fs, io, path::Path};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MappingLayout {
    pub title: String,
    #[serde(default)]
    pub mapping: BTreeMap<String, String>,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Document {
    hosts: Vec<Value>,
    mapping_layouts: Vec<MappingLayout>,
    settings: serde_json::Map<String, Value>,
    #[serde(flatten)]
    extra: serde_json::Map<String, Value>,
}

// C++ wrote translated labels as profile identifiers. These are historical
// wire values, independent of future changes to the visible translations.
fn legacy_builtin_layout(title: &str) -> Option<usize> {
    match title {
        "Xbox (Default)"
        | "Xbox (défaut)"
        | "Xbox (Standard)"
        | "Xbox (Por defecto)"
        | "Xbox (Padrão)"
        | "Xbox (기본)"
        | "Xbox (По умолчанию)"
        | "Xbox（默认）"
        | "Xbox（預設）" => Some(0),
        "Switch (Swap \u{e0e2}/\u{e0e3} and \u{e0e0}/\u{e0e1})"
        | "Switch (inverser \u{e0e2}/\u{e0e3} et \u{e0e0}/\u{e0e1})"
        | "Switch (\u{e0e2}/\u{e0e3} und \u{e0e0}/\u{e0e1} vertauschen)"
        | "Switch (Intercambiar \u{e0e2}/\u{e0e3} y \u{e0e0}/\u{e0e1})"
        | "Switch (Inverti \u{e0e2}/\u{e0e3} e \u{e0e0}/\u{e0e1})"
        | "Switch (Mudar \u{e0e2}/\u{e0e3} e \u{e0e0}/\u{e0e1})"
        | "Switch (교체 \u{e0e2}/\u{e0e3} 및 \u{e0e0}/\u{e0e1})"
        | "Switch (\u{e0e2}/\u{e0e3} и \u{e0e0}/\u{e0e1})"
        | "Switch（对调\u{e0e2}/\u{e0e3}和\u{e0e0}/\u{e0e1}）"
        | "Switch（對調\u{e0e2}/\u{e0e3}和\u{e0e0}/\u{e0e1}）" => Some(1),
        _ => None,
    }
}

/// Application state. Hosts stay in their original JSON representation so
/// host management can maintain endpoint priority, favorites and metadata.
#[derive(Clone)]
pub struct Settings {
    pub stream: Profile,
    pub zoom_pan: ZoomPan,
    /// DisplayTransformStore's device-wide rotation in degrees.
    pub display_rotation: u16,
    /// Row-major 3x3 badge anchor. Older setups inherit the debug corner.
    pub fps_position: Option<u8>,
    pub show_fps: bool,
    /// In-stream only. The plain summary is the default.
    pub detailed_stats: bool,
    pub pointer: PointerSettings,
    /// Wire-format entries, for key symbol validation by the input module.
    pub shortcuts: Vec<Value>,
    /// Legacy setting, the Switch now always offers all frame rates.
    pub unlock_all_frame_rates: bool,
    pub global: GlobalSettings,
    pub hosts: Vec<Value>,
    pub mapping_layouts: Vec<MappingLayout>,
    pub builtin_layout_titles: [String; 2],
    pub host_resolutions: BTreeMap<String, CustomResolution>,
    apollo_hosts: crate::apollo::Hosts,
    extra: serde_json::Map<String, Value>,
    extra_settings: serde_json::Map<String, Value>,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            zoom_pan: ZoomPan::default(),
            display_rotation: 0,
            fps_position: None,
            show_fps: false,
            detailed_stats: false,
            pointer: PointerSettings::default(),
            shortcuts: Vec::new(),
            unlock_all_frame_rates: false,
            stream: Profile {
                video_codec: VideoCodec::H265,
                low_latency_pacing: true,
                balanced_pacing: true,
                ..Profile::default()
            },
            global: GlobalSettings::default(),
            hosts: Vec::new(),
            mapping_layouts: Vec::new(),
            builtin_layout_titles: [
                "Xbox (Default)".into(),
                "Switch (Swap \u{e0e2}/\u{e0e3} and \u{e0e0}/\u{e0e1})".into(),
            ],
            host_resolutions: BTreeMap::new(),
            apollo_hosts: Default::default(),
            extra: Default::default(),
            extra_settings: Default::default(),
        }
    }
}
impl Settings {
    pub fn load(dir: impl AsRef<Path>) -> io::Result<Self> {
        let dir = dir.as_ref();
        let _guard = storage::transaction::begin(dir)?;
        let mut result = Self::default();
        if let Some(doc) = storage::read(&dir.join("settings.json"))? {
            let doc: Document = serde_json::from_value(doc)?;
            let (global, stream) = global::decode(doc.settings.clone())?;
            result.global = global;
            result.stream = stream;
            result.hosts = doc.hosts;
            result.mapping_layouts = doc.mapping_layouts;
            result.extra = doc.extra;
            result.extra_settings = doc.settings;
            result.extra_settings.remove("rust_soup");
            // Explicitly clearing a combo must not resurrect an old value.
            result.extra_settings.remove("overlay_buttons");
            if result
                .layout_name(result.global.current_mapping_layout)
                .is_none()
            {
                result.global.current_mapping_layout = 0;
            }
        }
        // Import the former handheld opt-in until a General setting has been saved.
        if !result.extra_settings.contains_key("rust_pinch_to_zoom") {
            result.global.pinch_to_zoom = crate::VirtualOptions::load(dir).local_pinch;
        }
        result.load_resolutions(dir)?;
        result.load_sidecars(dir)?;
        result.apollo_hosts = crate::apollo::Hosts::load(dir);
        Ok(result)
    }
    /// General saves leave the device display sidecar to the stream overlay.
    pub fn save(&self, dir: impl AsRef<Path>) -> io::Result<()> {
        self.save_with_fps(dir, self)
    }

    /// Commit the menu draft and just the FPS fields edited since it opened.
    /// A live stream may have changed the other display fields in the meantime.
    pub fn save_with_fps(&self, dir: impl AsRef<Path>, previous: &Self) -> io::Result<()> {
        let moved = self.fps_position != previous.fps_position;
        if moved && self.fps_position.is_some_and(|position| position > 8) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let edit_display = moved || self.show_fps != previous.show_fps;
        let dir = dir.as_ref();
        fs::create_dir_all(dir)?;
        let mut stream = self.stream.clone();
        stream.normalize_for(crate::profile::Scope::Global);
        let mut settings = self.extra_settings.clone();
        let Value::Object(fields) = global::encode(&self.global, &stream) else {
            unreachable!()
        };
        // Optional flags are omitted when false. Do not revive a prior mode
        // from the preserved settings JSON after switching presets.
        settings.remove("balanced_pacing");
        settings.remove("extreme_pacing");
        settings.extend(fields);
        let mut root = Value::Object(self.extra.clone());
        root["settings"] = Value::Object(settings);
        root["hosts"] = json!(self.hosts);
        root["mapping_layouts"] = json!(self.mapping_layouts);
        let hosts = self
            .host_resolutions
            .iter()
            .map(|(k, v)| (k, v.normalized()))
            .collect::<BTreeMap<_, _>>();
        storage::transaction::commit(dir, edit_display, || {
            if edit_display {
                self.save_fps_changes(dir, previous)?;
            }
            self.save_sidecars(dir, &stream)?;
            storage::write(
                &dir.join("artemis_stream.json"),
                &json!({"schema_version":2,"default":stream.custom_resolution(),"hosts":hosts}),
            )?;
            storage::write(&dir.join("settings.json"), &root)
        })
    }

    /// A profile inheriting the global keyboard is allowed to change only
    /// this field. Avoid rewriting any other preference or stream sidecar.
    pub fn save_inherited_keyboard(&mut self, dir: &Path, kind: i32) -> io::Result<()> {
        patch_global(dir, "keyboard_type", json!(kind))?;
        self.stream.keyboard_type = kind;
        Ok(())
    }

    /// Save only this device-wide choice, so other edits made during a
    /// profile's stream stay out of the global settings.
    pub fn save_vsync_aligned_pacing(&mut self, dir: &Path, enabled: bool) -> io::Result<()> {
        patch_global(dir, "rust_vsync_aligned_pacing", json!(enabled))?;
        self.global.vsync_aligned_pacing = enabled;
        Ok(())
    }

    fn load_resolutions(&mut self, dir: &Path) -> io::Result<()> {
        let Some(mut doc) = storage::read(&dir.join("artemis_stream.json"))? else {
            return Ok(());
        };
        if doc["schema_version"].as_i64().unwrap_or(0) >= 2 && doc["hosts"].is_object() {
            self.host_resolutions = serde_json::from_value(doc["hosts"].take())?;
            for res in self.host_resolutions.values_mut() {
                *res = res.normalized();
            }
            if doc["default"].is_null() {
                return Ok(());
            }
            doc = doc["default"].take();
        }
        self.stream
            .set_custom_resolution(serde_json::from_value(doc)?);
        Ok(())
    }

    pub fn custom_resolution(&self, host: &str) -> CustomResolution {
        self.host_resolutions
            .get(host)
            .copied()
            .unwrap_or_else(|| self.stream.custom_resolution())
            .normalized()
    }

    fn layout_name(&self, index: i32) -> Option<&str> {
        let i = usize::try_from(index).ok()?;
        if i < 2 {
            Some(&self.builtin_layout_titles[i])
        } else {
            self.mapping_layouts.get(i - 2).map(|l| l.title.as_str())
        }
    }

    /// A profile first matches the exact installed title, including custom
    /// layouts. Only then try localized C++ aliases and the global fallback.
    pub fn mapping_layout_index(&self, title: &str) -> usize {
        self.builtin_layout_titles
            .iter()
            .map(String::as_str)
            .chain(
                self.mapping_layouts
                    .iter()
                    .map(|layout| layout.title.as_str()),
            )
            .position(|name| !title.is_empty() && title == name)
            .or_else(|| legacy_builtin_layout(title))
            .unwrap_or(self.global.current_mapping_layout.max(0) as usize)
    }

    pub fn snapshot(&self) -> Profile {
        self.stream_snapshot(crate::profile::Scope::Named)
    }

    fn stream_snapshot(&self, scope: crate::profile::Scope) -> Profile {
        let mut p = self.stream.clone();
        p.apollo = Default::default();
        p.normalize_for(scope);
        p.mapping_layout_title = self
            .layout_name(self.global.current_mapping_layout)
            .unwrap_or_default()
            .into();
        p.fsr_preset = 0;
        p.keyboard_type_override = false;
        p
    }

    /// Resolve only an explicit per-host binding. The library's active ID
    /// is not a default for unbound hosts. Never writes to global settings.
    pub fn effective_profile(&self, store: &ProfileStore, host: &str) -> Profile {
        let Some(mut p) = store.selected_for_host(host).cloned() else {
            let mut global = self.stream_snapshot(crate::profile::Scope::Global);
            global.apollo = self.apollo_hosts.for_host(host, false);
            return global;
        };
        p.apollo = self.apollo_hosts.for_host(host, true);
        if !p.keyboard_type_override {
            p.keyboard_type = self.stream.keyboard_type;
        }
        let index = self.mapping_layout_index(&p.mapping_layout_title);
        p.mapping_layout_title = self.layout_name(index as i32).unwrap_or_default().into();
        if !matches!(p.upscaling_mode, 2..=4) {
            p.upscaling_mode = 0;
        }
        p
    }
}

/// Replace one value in settings.json and keep everything else as saved.
fn patch_global(dir: &Path, key: &str, value: Value) -> io::Result<()> {
    let _guard = storage::transaction::begin(dir)?;
    let path = dir.join("settings.json");
    let mut root = storage::read(&path)?.ok_or(io::ErrorKind::NotFound)?;
    root["settings"]
        .as_object_mut()
        .ok_or(io::ErrorKind::InvalidData)?
        .insert(key.into(), value);
    storage::write(&path, &root)
}
