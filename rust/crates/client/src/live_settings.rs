//! Persist the overlay's edits once, after playback. Keep the session's
//! effective profile out of global settings. See StreamingView's profile
//! backup/restore and onKeyboardTypeChanged in the C++ client.
//!
//! Drain the overlay at exit, including when there are no changed actions
//! (a pinch may have changed the final zoom). Collect before borrowing live.
//! `let changed: Vec<_> = controls.changes().collect();`
//! `pending.record(changed.into_iter(), controls.live());`
//! `pending.save(library)?;`
use crate::{control::Result, hosts::Library};
use artemis_overlay::{Action, Live};
use artemis_settings::{PointerMode, ScaleMode, Settings, ZoomPan};

#[cfg(test)]
mod tests;

#[derive(PartialEq, Eq)]
struct Binding {
    id: String,
    keyboard_override: bool,
}

fn binding(library: &Library, key: &str) -> Option<Binding> {
    library.profiles.selected_for_host(key).map(|p| Binding {
        id: p.id.clone(),
        keyboard_override: p.keyboard_type_override,
    })
}

pub struct LiveSettings {
    host_key: String,
    profile: Option<Binding>,
    pinch_to_zoom: Option<bool>,
    keyboard: Option<i32>,
    rotation: Option<u16>,
    fps_position: Option<u8>,
    show_fps: Option<bool>,
    detailed_stats: Option<bool>,
    vsync_aligned: Option<bool>,
    edits: Edits,
}

impl LiveSettings {
    pub fn new(library: &Library, host: usize) -> Result<Self> {
        let host = library.hosts.list().get(host).ok_or("Unknown host")?;
        Ok(Self::at_key(library, host.profile_key("")))
    }

    #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
    pub(crate) fn for_launch(
        library: &Library,
        key: &str,
        profile: &artemis_settings::Profile,
    ) -> Result<Self> {
        let session = Self::at_key(library, key);
        if session.profile.as_ref().map_or("", |p| p.id.as_str()) != profile.id {
            return Err("Stream profile binding changed before playback".into());
        }
        Ok(session)
    }

    fn at_key(library: &Library, key: &str) -> Self {
        Self {
            host_key: key.to_owned(),
            profile: binding(library, key),
            pinch_to_zoom: None,
            keyboard: None,
            rotation: None,
            fps_position: None,
            show_fps: None,
            detailed_stats: None,
            vsync_aligned: None,
            edits: Edits::default(),
        }
    }

    /// Record only fields changed by the overlay. No file I/O in the frame loop.
    pub fn record(&mut self, changed: impl Iterator<Item = Action>, live: &Live) {
        for action in changed {
            match action {
                Action::PinchToZoom => self.pinch_to_zoom = Some(live.pinch_to_zoom),
                Action::KeyboardType => self.keyboard = Some(live.profile.keyboard_type),
                // artemis_display.json is device-wide and outside C++ profile rollback.
                Action::ShowFps => self.show_fps = Some(live.show_fps),
                Action::StatsDetail => self.detailed_stats = Some(live.detailed_stats),
                // Device-wide too, but stored with the other global settings.
                Action::DisplayClock => self.vsync_aligned = live.display_clock,
                Action::FpsPosition => self.fps_position = Some(live.fps_position),
                Action::Rotate => self.rotation = Some(live.rotation as u16),
                _ if self.profile.is_none() => self.edits.record(action, live),
                _ => {}
            }
        }
        if self.profile.is_none() && live.profile.remember_zoom_pan {
            self.edits.zoom = Some(live.zoom.normalized());
        }
    }

    pub fn save(mut self, library: &mut Library) -> Result<()> {
        let home = library.home().to_owned();
        if let Some(kind) = self.keyboard {
            if !(0..=3).contains(&kind) {
                return Err("Invalid keyboard type".into());
            }
        }
        // A deleted/rebound profile must never turn a pending edit into a
        // global write. In particular, do not consult the library's active ID.
        if self.profile != binding(library, &self.host_key) {
            return Err("Stream profile binding changed during playback".into());
        }
        if let Some(degrees) = self
            .rotation
            .filter(|r| *r != library.settings.display_rotation)
        {
            library.settings.save_display_rotation(&home, degrees)?;
        }
        if let Some(pos) = self
            .fps_position
            .filter(|&pos| Some(pos) != library.settings.fps_position)
        {
            library.settings.save_fps_position(&home, pos)?;
        }
        if let Some(show) = self
            .show_fps
            .filter(|&show| show != library.settings.show_fps)
        {
            library.settings.save_fps_visibility(&home, show)?;
        }
        if let Some(detailed) = self
            .detailed_stats
            .filter(|&detailed| detailed != library.settings.detailed_stats)
        {
            library.settings.save_stats_detail(&home, detailed)?;
        }
        if let Some(enabled) = self
            .vsync_aligned
            .filter(|&on| on != library.settings.global.vsync_aligned_pacing)
        {
            library.settings.save_vsync_aligned_pacing(&home, enabled)?;
        }
        if let Some(profile) = self.profile {
            if let Some(on) = self
                .pinch_to_zoom
                .filter(|v| *v != library.settings.global.pinch_to_zoom)
            {
                let mut next = library.settings.clone();
                next.global.pinch_to_zoom = on;
                next.save(&home)?;
                library.settings = next;
            }
            let Some(kind) = self.keyboard else {
                return Ok(());
            };
            if !profile.keyboard_override {
                if kind != library.settings.stream.keyboard_type {
                    library.settings.save_inherited_keyboard(&home, kind)?;
                }
                return Ok(());
            }
            // A Switch preset is read-only. A temporary keyboard change
            // belongs to this stream, never to all PCs using the preset.
            if cfg!(target_os = "horizon") {
                return Ok(());
            }
            let mut stored = library
                .profiles
                .get(&profile.id)
                .ok_or("Missing stream profile")?
                .clone();
            if stored.keyboard_type != kind {
                stored.keyboard_type = kind;
                let mut profiles = library.profiles.clone();
                if !profiles.update(stored) {
                    return Err("Missing stream profile".into());
                }
                profiles.save(&home)?;
                library.profiles = profiles;
            }
            return Ok(());
        }

        self.edits.keyboard_type = self.keyboard;
        let mut next = library.settings.clone();
        self.edits.apply(&mut next);
        if let Some(on) = self.pinch_to_zoom {
            next.global.pinch_to_zoom = on;
        }
        if next.stream != library.settings.stream
            || next.global != library.settings.global
            || next.zoom_pan != library.settings.zoom_pan
        {
            next.save(&home)?;
            library.settings = next;
        }
        Ok(())
    }
}

// Per-field values survive multiple drains. Never snapshot unrelated launch
// settings (custom resolution, layout fallback, profile identity or credentials).
#[derive(Default)]
struct Edits {
    pointer_mode: Option<PointerMode>,
    volume: Option<i32>,
    volume_amplification: Option<bool>,
    mouse_speed_multiplier: Option<i32>,
    mouse_wheel_percent: Option<i32>,
    pacing: Option<artemis_settings::PacingPreset>,
    force_full_range_video: Option<bool>,
    keyboard_type: Option<i32>,
    keyboard_fingers: Option<i32>,
    keyboard_locale: Option<i32>,
    swap_mouse_keys: Option<bool>,
    swap_mouse_sticks: Option<bool>,
    swap_mouse_scroll: Option<bool>,
    upscaling_mode: Option<i32>,
    dithering: Option<bool>,
    dithering_strength: Option<f32>,
    rcas: Option<bool>,
    rcas_strength: Option<f32>,
    rumble_force: Option<f32>,
    swap_stick_to_dpad: Option<bool>,
    swap_ui_ab: Option<bool>,
    swap_ui_xy: Option<bool>,
    scale_mode: Option<ScaleMode>,
    remember_zoom_pan: Option<bool>,
    zoom: Option<ZoomPan>,
    guide_key_buttons: Option<Vec<i32>>,
    guide_system_button: Option<i32>,
    mouse_input_buttons: Option<Vec<i32>>,
    mouse_input_hold_time: Option<i32>,
    write_log: Option<bool>,
}

impl Edits {
    fn record(&mut self, action: Action, live: &Live) {
        use Action::*;
        let p = &live.profile;
        match action {
            Pointer | TrackpadGaming | SwapDirectButtons => {
                self.pointer_mode = Some(p.pointer_mode)
            }
            Volume | Amplification => {
                if action == Amplification {
                    // Controls deduplicates actions. Toggling off and on can
                    // leave the flag unchanged but the volume capped at 100.
                    self.volume_amplification = Some(p.volume_amplification);
                }
                self.volume = Some(
                    p.volume
                        .clamp(0, if p.volume_amplification { 500 } else { 100 }),
                );
            }
            MouseWheelSpeed => self.mouse_wheel_percent = Some(p.mouse_wheel_percent),
            MouseSpeed => self.mouse_speed_multiplier = Some(p.mouse_speed_multiplier),
            LowLatency => self.pacing = Some(p.pacing_preset()),
            FullRange => self.force_full_range_video = Some(p.force_full_range_video),
            KeyboardFingers => self.keyboard_fingers = Some(p.keyboard_fingers),
            KeyboardLocale => self.keyboard_locale = Some(p.keyboard_locale),
            SwapMouseButtons => self.swap_mouse_keys = Some(p.swap_mouse_keys),
            SwapMouseSticks => self.swap_mouse_sticks = Some(p.swap_mouse_sticks),
            InvertScroll => self.swap_mouse_scroll = Some(p.swap_mouse_scroll),
            Upscaling => self.upscaling_mode = Some(p.upscaling_mode),
            Dithering => self.dithering = Some(p.dithering),
            DitherStrength => self.dithering_strength = Some(p.dithering_strength),
            Rcas => self.rcas = Some(p.rcas),
            RcasStrength => self.rcas_strength = Some(p.rcas_strength),
            Rumble => self.rumble_force = Some(p.rumble_force),
            SwapStick => self.swap_stick_to_dpad = Some(p.swap_stick_to_dpad),
            SwapAb => self.swap_ui_ab = Some(p.swap_ui_ab),
            SwapXy => self.swap_ui_xy = Some(p.swap_ui_xy),
            Scale => self.scale_mode = Some(p.scale_mode),
            Remember => {
                self.remember_zoom_pan = Some(p.remember_zoom_pan);
                if !p.remember_zoom_pan {
                    self.zoom = Some(ZoomPan::default());
                }
            }
            GuideButtons => self.guide_key_buttons = Some(live.guide_buttons.clone()),
            GuideSystem => self.guide_system_button = Some(live.guide_system),
            MouseButtons => self.mouse_input_buttons = Some(live.mouse_buttons.clone()),
            MouseHold => self.mouse_input_hold_time = Some(live.mouse_hold),
            Logs => self.write_log = Some(live.logs),
            // Zoom and pan use the final live state. Debug, hints, commands
            // and navigation have no persistent overlay preference.
            _ => {}
        }
    }

    fn apply(self, s: &mut Settings) {
        if let Some(preset) = self.pacing {
            s.stream.set_pacing_preset(preset);
        }
        macro_rules! assign {
            ($dst:ident, $($field:ident),+ $(,)?) => {
                $(if let Some(value) = self.$field {
                    s.$dst.$field = value;
                })+
            };
        }
        assign!(
            stream,
            pointer_mode,
            volume,
            volume_amplification,
            mouse_speed_multiplier,
            mouse_wheel_percent,
            force_full_range_video,
            keyboard_type,
            keyboard_fingers,
            keyboard_locale,
            swap_mouse_keys,
            swap_mouse_sticks,
            swap_mouse_scroll,
            upscaling_mode,
            dithering,
            dithering_strength,
            rcas,
            rcas_strength,
            rumble_force,
            swap_stick_to_dpad,
            swap_ui_ab,
            swap_ui_xy,
            scale_mode,
            remember_zoom_pan
        );
        assign!(
            global,
            guide_key_buttons,
            guide_system_button,
            mouse_input_buttons,
            mouse_input_hold_time,
            write_log
        );
        if let Some(zoom) = self.zoom {
            s.zoom_pan = if s.stream.remember_zoom_pan {
                zoom
            } else {
                ZoomPan::default()
            };
        }
    }
}
