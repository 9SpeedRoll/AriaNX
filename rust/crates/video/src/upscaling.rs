//! Profile overrides and post-processing math from FsrPreset.hpp and DKVideoRenderer.

use crate::presentation::{PresentationPlan, ScaleMode, Size};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum UpscalingMode {
    #[default]
    Off = 0,
    MetalFx = 1,
    Fsr1 = 2,
    Sgsr1 = 3,
    Nis = 4,
}

impl UpscalingMode {
    pub fn switch_index(self) -> usize {
        match self {
            Self::Off | Self::MetalFx => 0,
            Self::Fsr1 => 1,
            Self::Sgsr1 => 2,
            Self::Nis => 3,
        }
    }

    pub fn from_switch_index(index: usize) -> Self {
        match index {
            1 => Self::Fsr1,
            2 => Self::Sgsr1,
            3 => Self::Nis,
            _ => Self::Off,
        }
    }

    pub fn preset_selectable(self) -> bool {
        self != Self::Off
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FsrPreset {
    #[default]
    Off = 0,
    Performance = 1,
    Balanced = 2,
    Quality = 3,
}

impl From<i32> for FsrPreset {
    fn from(value: i32) -> Self {
        match value {
            1 => Self::Performance,
            2 => Self::Balanced,
            3 => Self::Quality,
            _ => Self::Off,
        }
    }
}

impl FsrPreset {
    /// Off preserves every manual setting.
    pub fn apply(self, settings: &mut Filters) -> bool {
        let strength = match self {
            Self::Off => return false,
            Self::Performance => 0.50,
            Self::Balanced => 0.35,
            Self::Quality => 0.20,
        };
        settings.mode = UpscalingMode::Fsr1;
        settings.rcas = true;
        settings.rcas_strength = strength;
        true
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Filters {
    pub mode: UpscalingMode,
    pub rcas: bool,
    pub rcas_strength: f32,
    pub dithering: bool,
    pub dithering_strength: f32,
}

impl Filters {
    /// Direct renderer selection precedes resource and strength checks.
    pub fn use_direct_path(self, scale: ScaleMode, zoom: f32) -> bool {
        scale != ScaleMode::Fill
            && (zoom > 1.0 || (self.mode == UpscalingMode::Off && !self.rcas && !self.dithering))
    }

    /// Requested passes for the filtered path, before device resource checks.
    /// Switch checks the original frame size even when rotated.
    pub fn requested(self, frame: Size, screen: Size) -> Self {
        if !frame.valid() || !screen.valid() {
            return Self::default();
        }
        let upscale = screen.width > frame.width || screen.height > frame.height;
        Self {
            mode: if upscale {
                self.mode
            } else {
                UpscalingMode::Off
            },
            rcas: self.rcas && self.rcas_strength > 0.0,
            rcas_strength: self.rcas_strength.clamp(0.0, 1.0),
            dithering: self.mode != UpscalingMode::Off
                && self.dithering
                && self.dithering_strength > 0.0,
            dithering_strength: self.dithering_strength.clamp(1.0, 10.0),
        }
    }
}

/// Four uint4 rows for the FSR1 EASU shader. Input dimensions describe the
/// whole rotated texture, while con0 maps pixels into its visible subregion.
pub fn easu_constants(plan: &PresentationPlan) -> Option<[[u32; 4]; 4]> {
    let output = plan.post_process?;
    let input = plan.logical_source;
    let s = plan.source;
    if !output.valid() || !input.valid() || s.width <= 0.0 || s.height <= 0.0 {
        return None;
    }
    let x = (input.width as f32).recip();
    let y = (input.height as f32).recip();
    let sx = s.width * (output.width as f32).recip();
    let sy = s.height * (output.height as f32).recip();
    Some(
        [
            [sx, sy, 0.5 * sx - 0.5 + s.x, 0.5 * sy - 0.5 + s.y],
            [x, y, x, -y],
            [-x, 2.0 * y, x, 2.0 * y],
            [0.0, 4.0 * y, 0.0, 0.0],
        ]
        .map(|row| row.map(f32::to_bits)),
    )
}

pub fn rcas_constants(strength: f32) -> [u32; 4] {
    let stops = 2.0 * (1.0 - strength.clamp(0.0, 1.0));
    [(-stops).exp2().to_bits(), 0, 0, 0]
}
