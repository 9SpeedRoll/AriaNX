use crate::{profile::bounded, storage, Profile, Settings};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{io, path::Path};

#[derive(Clone, Copy, Serialize, Deserialize, PartialEq, Debug)]
#[serde(default)]
pub struct Region {
    pub left: f32,
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
}
impl Default for Region {
    fn default() -> Self {
        Self {
            left: 0.,
            top: 0.,
            right: 1.,
            bottom: 1.,
        }
    }
}

#[derive(Clone, Copy, Serialize, Deserialize, PartialEq, Debug)]
#[serde(default)]
pub struct PointerSettings {
    pub local_cursor: bool,
    pub natural_scrolling: bool,
    pub tap_to_click: bool,
    pub two_finger_right_click: bool,
    pub sensitivity_x: f32,
    pub sensitivity_y: f32,
    pub scroll_sensitivity: f32,
    pub drag_threshold: f32,
    pub region: Region,
}
impl Default for PointerSettings {
    fn default() -> Self {
        Self {
            local_cursor: false,
            natural_scrolling: true,
            tap_to_click: true,
            two_finger_right_click: true,
            sensitivity_x: 1.,
            sensitivity_y: 1.,
            scroll_sensitivity: 1.,
            drag_threshold: 8.,
            region: Region::default(),
        }
    }
}

impl PointerSettings {
    pub fn normalized(mut self) -> Self {
        self.sensitivity_x = bounded(self.sensitivity_x, 0.1, 5., 1.);
        self.sensitivity_y = bounded(self.sensitivity_y, 0.1, 5., 1.);
        self.scroll_sensitivity = bounded(self.scroll_sensitivity, 0.1, 5., 1.);
        self.drag_threshold = bounded(self.drag_threshold, 0., 64., 8.);
        let r = &mut self.region;
        r.left = bounded(r.left, 0., 0.95, 0.);
        r.top = bounded(r.top, 0., 0.95, 0.);
        r.right = bounded(r.right, r.left + 0.05, 1., 1.);
        r.bottom = bounded(r.bottom, r.top + 0.05, 1., 1.);
        self
    }
}

#[derive(Clone, Copy, Serialize, Deserialize, PartialEq, Debug)]
#[serde(default)]
pub struct ZoomPan {
    pub zoom: f32,
    pub pan_x: f32,
    pub pan_y: f32,
}
impl Default for ZoomPan {
    fn default() -> Self {
        Self {
            zoom: 1.,
            pan_x: 0.,
            pan_y: 0.,
        }
    }
}
impl ZoomPan {
    pub fn normalized(mut self) -> Self {
        self.zoom = bounded(self.zoom, 1., 4., 1.);
        let limit = self.pan_limit();
        // Adding zero turns -0.0 into 0.0, which would show as "-0.00".
        self.pan_x = bounded(self.pan_x, -limit, limit, 0.) + 0.;
        self.pan_y = bounded(self.pan_y, -limit, limit, 0.) + 0.;
        self
    }

    /// The farthest either axis can move. At 1x the whole picture is visible,
    /// so this is zero.
    pub fn pan_limit(self) -> f32 {
        1. - 1. / bounded(self.zoom, 1., 4., 1.)
    }

    /// Set one axis to the nearest hundredth, within the current crop.
    pub fn with_pan(mut self, vertical: bool, value: f32) -> Self {
        let value = (value.clamp(-1., 1.) * 100.).round() / 100.;
        if vertical {
            self.pan_y = value;
        } else {
            self.pan_x = value;
        }
        self.normalized()
    }

    /// Move one axis by whole hundredths. Counting in integers keeps repeated
    /// steps from drifting.
    pub fn nudge_pan(self, vertical: bool, hundredths: i32) -> Self {
        let now = if vertical { self.pan_y } else { self.pan_x };
        let next = (now * 100.).round() + hundredths as f32;
        self.with_pan(vertical, next / 100.)
    }
}

impl Settings {
    /// Legacy setups inherit one of four debug corners on a row-major 3x3 grid.
    pub fn resolved_fps_position(&self) -> u8 {
        self.fps_position
            .filter(|&p| p < 9)
            .unwrap_or(match self.global.debug_stats_corner {
                1 => 2,
                2 => 6,
                3 => 8,
                _ => 0,
            })
    }

    /// The legacy display sidecar is independent of zoom preferences and
    /// profile-session rollback. Preserve other transform data on rotation.
    pub fn save_display_rotation(&mut self, dir: &Path, degrees: u16) -> io::Result<()> {
        if !matches!(degrees, 0 | 90 | 180 | 270) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        self.save_display_field(dir, "rotation", json!(degrees))?;
        self.display_rotation = degrees;
        Ok(())
    }

    pub fn save_fps_position(&mut self, dir: &Path, position: u8) -> io::Result<()> {
        if position > 8 {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        self.save_display_field(dir, "fps_position", json!(position))?;
        self.fps_position = Some(position);
        Ok(())
    }

    pub fn save_fps_visibility(&mut self, dir: &Path, visible: bool) -> io::Result<()> {
        self.save_display_field(dir, "show_fps", json!(visible))?;
        self.show_fps = visible;
        Ok(())
    }

    pub fn save_stats_detail(&mut self, dir: &Path, detailed: bool) -> io::Result<()> {
        self.save_display_field(dir, "detailed_stats", json!(detailed))?;
        self.detailed_stats = detailed;
        Ok(())
    }

    fn save_display_field(
        &self,
        dir: &Path,
        key: &str,
        value: serde_json::Value,
    ) -> io::Result<()> {
        let _guard = storage::transaction::begin(dir)?;
        Self::edit_display(dir, |doc| {
            doc.insert(key.into(), value);
        })
    }

    /// Called only inside the settings transaction. Clearing the position
    /// restores inheritance without baking in the current debug corner.
    pub(crate) fn save_fps_changes(&self, dir: &Path, previous: &Self) -> io::Result<()> {
        Self::edit_display(dir, |doc| {
            if self.show_fps != previous.show_fps {
                doc.insert("show_fps".into(), json!(self.show_fps));
            }
            if self.fps_position != previous.fps_position {
                if let Some(position) = self.fps_position {
                    doc.insert("fps_position".into(), json!(position));
                } else {
                    doc.remove("fps_position");
                }
            }
        })
    }

    // The caller holds the settings transaction lock across read, merge and write.
    fn edit_display(
        dir: &Path,
        edit: impl FnOnce(&mut serde_json::Map<String, serde_json::Value>),
    ) -> io::Result<()> {
        let path = dir.join(storage::transaction::DISPLAY);
        let mut doc = storage::read(&path)?.unwrap_or_else(|| {
            json!({
                "schema_version":1,"zoom":1.0,"pan_x":0.0,"pan_y":0.0
            })
        });
        if doc["schema_version"] != 1 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        edit(doc.as_object_mut().ok_or(io::ErrorKind::InvalidData)?);
        storage::write(&path, &doc)
    }

    pub(crate) fn load_sidecars(&mut self, dir: &Path) -> io::Result<()> {
        // Older clients ignore a malformed or unsupported display transform.
        if let Ok(Some(doc)) = storage::read(&dir.join(storage::transaction::DISPLAY)) {
            if doc["schema_version"] == 1 {
                self.show_fps = doc["show_fps"].as_bool().unwrap_or(false);
                self.detailed_stats = doc["detailed_stats"].as_bool().unwrap_or(false);
                self.fps_position = doc["fps_position"]
                    .as_u64()
                    .filter(|&i| i < 9)
                    .map(|i| i as u8);
                if let Some(degrees @ (90 | 180 | 270)) = doc["rotation"].as_u64() {
                    self.display_rotation = degrees as u16;
                }
            }
        }
        let mut p = self.stream.fields();
        if let Some(advanced) = storage::read(&dir.join("artemis_advanced_stream.json"))? {
            self.unlock_all_frame_rates = advanced["unlock_all_frame_rates"] == true;
            for key in [
                "packet_size",
                "adaptive_socket_buffer_opt_in",
                "force_full_range_video",
                "prevent_packet_loss",
            ] {
                if let Some(v) = advanced.get(key) {
                    p[key] = v.clone();
                }
            }
        }
        if let Some(motion) = storage::read(&dir.join("artemis_motion.json"))? {
            if let Some(v) = motion.get("allow_gamepad_motion_sensors") {
                p["forward_motion"] = v.clone();
            }
            if let Some(v) = motion.get("allow_console_motion_fallback") {
                p["console_motion_fallback"] = v.clone();
            }
        }
        if let Some(scale) = storage::read(&dir.join("artemis_video_scale.json"))? {
            p["scale_mode"] = scale["mode"].clone();
        }
        if let Some(zoom) = storage::read(&dir.join("artemis_zoom_pan.json"))? {
            if zoom["remember"] == true {
                self.zoom_pan = serde_json::from_value::<ZoomPan>(zoom)?.normalized();
                p["remember_zoom_pan"] = json!(true);
            }
        }
        if let Some(mut input) = storage::read(&dir.join("artemis_input.json"))? {
            if input["schema_version"] != 1 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "unsupported artemis_input.json version",
                ));
            }
            if input["pointer"].is_object() {
                p["pointer_mode"] = input["pointer"]["mode"].clone();
                self.pointer = serde_json::from_value::<PointerSettings>(input["pointer"].take())?
                    .normalized();
            }
            if let Some(list) = input["shortcuts"].as_array() {
                self.shortcuts = list.clone();
            }
        }
        self.stream = Profile::from_json_for(p, crate::profile::Scope::Global)?;
        Ok(())
    }

    pub(crate) fn save_sidecars(&self, dir: &Path, p: &Profile) -> io::Result<()> {
        storage::write(
            &dir.join("artemis_advanced_stream.json"),
            &json!({
                "unlock_all_frame_rates":self.unlock_all_frame_rates,
                "packet_size":p.packet_size,"prevent_packet_loss":p.prevent_packet_loss,
                "adaptive_socket_buffer_opt_in":p.adaptive_socket_buffer,
                "force_full_range_video":p.force_full_range_video
            }),
        )?;
        storage::write(
            &dir.join("artemis_motion.json"),
            &json!({
                "allow_gamepad_motion_sensors":p.forward_motion,
                "allow_console_motion_fallback":p.console_motion_fallback
            }),
        )?;
        storage::write(
            &dir.join("artemis_video_scale.json"),
            &json!({"mode":p.scale_mode}),
        )?;
        let mut zoom = if p.remember_zoom_pan {
            json!(self.zoom_pan.normalized())
        } else {
            json!(ZoomPan::default())
        };
        zoom["remember"] = json!(p.remember_zoom_pan);
        storage::write(&dir.join("artemis_zoom_pan.json"), &zoom)?;
        let mut pointer = json!(self.pointer.normalized());
        pointer["mode"] = json!(p.pointer_mode);
        storage::write(
            &dir.join("artemis_input.json"),
            &json!({"schema_version":1,"pointer":pointer,"shortcuts":self.shortcuts}),
        )
    }
}
