use super::*;
use artemis_settings::{whole_percent, PointerMode, ScaleMode};

fn cycle<T: Copy + PartialEq>(current: T, values: &[T], forward: bool) -> T {
    let i = values.iter().position(|v| *v == current).unwrap_or(0);
    values[adjacent(i, values.len(), forward)]
}

impl Overlay {
    pub(crate) fn max_volume(&self) -> f32 {
        if self.live.profile.volume_amplification {
            500.
        } else {
            100.
        }
    }

    /// Relative volume in percentage points, including while the menu is closed.
    pub fn adjust_volume(&mut self, delta: i32) -> bool {
        let max = self.max_volume() as i32;
        let volume = &mut self.live.profile.volume;
        let next = (*volume).clamp(0, max).saturating_add(delta).clamp(0, max);
        std::mem::replace(volume, next) != next
    }

    /// Press one button of a pan row directly, as a finger does.
    pub fn press_step(&mut self, a: Action, index: usize) -> Vec<Effect> {
        if !matches!(a, Action::PanSteps { .. }) || index >= rows::PAN_STEPS.len() {
            return vec![];
        }
        self.pan_step = index;
        self.activate(a)
    }

    /// Direct slider input for touch or graphical frontends.
    pub fn slide(&mut self, a: Action, progress: f32) -> Vec<Effect> {
        use Action::*;
        if !progress.is_finite() || !self.enabled(a) {
            return vec![];
        }
        let v = progress.clamp(0., 1.);
        let p = &mut self.live.profile;
        let zoom = &mut self.live.zoom;
        match a {
            Volume => p.volume = pad::volume_percent(v, p.volume_amplification) as i32,
            MouseWheelSpeed => p.mouse_wheel_percent = whole_percent(v).max(1),
            MouseSpeed => p.mouse_speed_multiplier = whole_percent(v),
            Rumble => p.rumble_force = whole_percent(v) as f32 / 100.,
            DitherStrength => p.dithering_strength = 1. + 9. * v,
            RcasStrength => {
                p.rcas_strength = whole_percent(v) as f32 / 100.;
                p.clear_mismatched_fsr_preset();
            }
            Zoom => zoom.zoom = 1. + 3. * v,
            PanX | PanY => *zoom = zoom.with_pan(a == PanY, v * 2. - 1.),
            _ => return vec![],
        }
        *zoom = zoom.normalized();
        self.focus = Some(a);
        vec![Effect::Changed(a)]
    }

    pub(crate) fn adjust(&mut self, a: Action, forward: bool) -> Vec<Effect> {
        use Action::*;
        let Some(row) = self
            .menu_rows()
            .into_iter()
            .find(|r| r.enabled && r.action == a)
        else {
            return vec![];
        };
        if let Some(v) = row.progress {
            if a == Volume {
                self.adjust_volume(if forward { 5 } else { -5 });
                return vec![Effect::Changed(Volume)];
            }
            let step = match a {
                Zoom => 0.1 / 3.,
                PanX | PanY => 0.025,
                _ => 0.05,
            };
            let next = v + if forward { step } else { -step };
            return self.slide(a, next);
        }
        match a {
            PanSteps { .. } => {
                self.pan_step = if forward {
                    (self.pan_step + 1).min(rows::PAN_STEPS.len() - 1)
                } else {
                    self.pan_step.saturating_sub(1)
                };
                vec![]
            }
            LowLatency | Pointer | GuideSystem | MouseHold | KeyboardType | KeyboardLocale
            | KeyboardFingers | Upscaling | Slot | Rotate | Scale | FpsPosition | StatsDetail => {
                self.change(a, forward)
            }
            _ => vec![],
        }
    }

    pub(crate) fn change(&mut self, a: Action, forward: bool) -> Vec<Effect> {
        use Action::*;
        use PointerMode::*;
        if a == Slot {
            self.slot = adjacent(self.slot(), self.count(), forward);
            self.diagnostics = None;
            return vec![];
        }
        let l = &mut self.live;
        let p = &mut l.profile;
        let axis = |vertical| if vertical { PanY } else { PanX };
        match a {
            // Report the axis, so applying and saving match the slider.
            PanSteps { vertical } => {
                let step = rows::PAN_STEPS[self.pan_step];
                l.zoom = l.zoom.nudge_pan(vertical, step);
                return vec![Effect::Changed(axis(vertical))];
            }
            ResetPan { vertical } => {
                l.zoom = l.zoom.with_pan(vertical, 0.);
                return vec![Effect::Changed(axis(vertical))];
            }
            PinchToZoom => l.pinch_to_zoom ^= true,
            Pointer => {
                p.pointer_mode = p
                    .pointer_mode
                    .with_choice(adjacent(p.pointer_mode.choice(), 4, forward))
                    .with_gaming(self.pointer.gaming)
                    .with_swapped(self.pointer.swapped);
            }
            TrackpadGaming => {
                self.pointer.gaming = p.pointer_mode != GamingTrackpad;
                p.pointer_mode = p.pointer_mode.with_gaming(self.pointer.gaming);
            }
            SwapDirectButtons => {
                self.pointer.swapped = p.pointer_mode != AbsoluteSwapped;
                p.pointer_mode = p.pointer_mode.with_swapped(self.pointer.swapped);
            }
            LowLatency => {
                let preset = cycle(
                    p.pacing_preset(),
                    &artemis_settings::PacingPreset::ALL,
                    forward,
                );
                p.set_pacing_preset(preset);
                if !self.clock_overridden && l.display_clock.is_some() {
                    l.display_clock = Some(preset.vsync_default());
                }
            }
            FullRange => p.force_full_range_video ^= true,
            Amplification => {
                p.volume_amplification ^= true;
                if !p.volume_amplification {
                    p.volume = p.volume.min(100);
                }
            }
            GuideSystem => {
                let mut next = cycle(l.guide_system, &[0, 1, 2], forward);
                if next != 0 && next == self.overlay_system {
                    next = cycle(next, &[0, 1, 2], forward);
                }
                l.guide_system = next;
            }
            MouseHold => l.mouse_hold = cycle(l.mouse_hold, &[0, 1, 2, 3, 4, 5], forward),
            KeyboardType => p.keyboard_type = cycle(p.keyboard_type, &[0, 1, 2, 3], forward),
            KeyboardLocale => {
                let len = artemis_locale::KEYBOARD_LOCALES.len();
                let i = p.keyboard_locale as usize;
                p.keyboard_locale = adjacent(if i < len { i } else { 0 }, len, forward) as i32;
            }
            KeyboardFingers => {
                p.keyboard_fingers = cycle(p.keyboard_fingers, &[3, 4, 5, -1], forward)
            }
            SwapMouseButtons => p.swap_mouse_keys ^= true,
            SwapMouseSticks => p.swap_mouse_sticks ^= true,
            InvertScroll => p.swap_mouse_scroll ^= true,
            SwapStick => p.swap_stick_to_dpad ^= true,
            SwapAb => p.swap_ui_ab ^= true,
            SwapXy => p.swap_ui_xy ^= true,
            Upscaling => p.upscaling_mode = cycle(p.upscaling_mode, &[0, 2, 3, 4], forward),
            Dithering => p.dithering ^= true,
            Rcas => p.rcas ^= true,
            Rotate => {
                l.rotation = cycle(
                    l.rotation,
                    &[
                        Rotation::Deg0,
                        Rotation::Deg90,
                        Rotation::Deg180,
                        Rotation::Deg270,
                    ],
                    forward,
                )
            }
            Scale => {
                p.scale_mode = cycle(
                    p.scale_mode,
                    &[ScaleMode::Fit, ScaleMode::Fill, ScaleMode::Stretch],
                    forward,
                )
            }
            Remember => p.remember_zoom_pan ^= true,
            ResetZoom => l.zoom = ZoomPan::default(),
            Logs => l.logs ^= true,
            ShowFps => l.show_fps ^= true,
            StatsDetail => l.detailed_stats ^= true,
            DisplayClock => {
                if let Some(on) = &mut l.display_clock {
                    *on = !*on;
                    self.clock_overridden = *on != p.pacing_preset().vsync_default();
                }
            }
            InPlace => self.in_place = self.in_place.map(|on| !on),
            FpsPosition => l.fps_position = adjacent(l.fps_position as usize, 9, forward) as u8,
            Debug => l.debug ^= true,
            _ => return vec![],
        }
        if matches!(a, Upscaling | Rcas) {
            p.clear_mismatched_fsr_preset();
        }
        if matches!(
            a,
            Pointer | PinchToZoom | TrackpadGaming | SwapDirectButtons | Rotate
        ) {
            vec![Effect::ReleaseInput, Effect::Changed(a)]
        } else {
            vec![Effect::Changed(a)]
        }
    }
}
