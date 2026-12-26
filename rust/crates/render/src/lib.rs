//! Packed NV12 presentation using the fork's deko3d shader contract.
use artemis_video::presentation::{DisplayTransform, PresentationPlan, ScaleMode, Size};

#[cfg(any(test, all(target_arch = "aarch64", target_os = "horizon")))]
mod effects;
#[cfg(any(test, all(target_arch = "aarch64", target_os = "horizon")))]
mod switch;
#[cfg(any(test, all(target_arch = "aarch64", target_os = "horizon")))]
mod timings;
#[cfg(any(test, all(target_arch = "aarch64", target_os = "horizon")))]
pub use switch::Renderer;
#[cfg(any(test, all(target_arch = "aarch64", target_os = "horizon")))]
pub use timings::Timings;

/// One record per tagged submission, copied only after its own fence retires.
/// CPU ticks run at 19.2 MHz. GPU ticks run at 614.4 MHz and have a separate
/// origin. Missing GPU samples and calibration fields are zero.
pub const GPU_TRACE_COLUMNS: [&str; 20] = [
    "submission_id",
    "frame",
    "kind",
    "cmd_slot",
    "image_slot",
    "prepare_reuses",
    "acquire_start_tick",
    "acquire_end_tick",
    "submit_start_tick",
    "submit_end_tick",
    "present_start_tick",
    "present_end_tick",
    "fence_start_tick",
    "fence_end_tick",
    "gpu_start_tick",
    "gpu_end_tick",
    "calibration_start_tick",
    "calibration_gpu_tick",
    "calibration_end_tick",
    "dropped",
];

use artemis_video::upscaling::{Filters, UpscalingMode};

/// Build each frame from the current controls. Presets have already populated
/// these values in the editor or importer, before any live adjustments.
pub fn profile_filters(
    mode: i32,
    rcas: bool,
    rcas_strength: f32,
    dithering: bool,
    dithering_strength: f32,
) -> Filters {
    Filters {
        mode: match mode {
            2 => UpscalingMode::Fsr1,
            3 => UpscalingMode::Sgsr1,
            4 => UpscalingMode::Nis,
            _ => UpscalingMode::Off,
        },
        rcas,
        rcas_strength,
        dithering,
        dithering_strength,
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Error {
    InvalidDimensions,
    InvalidPlanes,
    /// Malformed overlay input leaves the current image unchanged.
    InvalidOverlay,
    /// The overlay could not be allocated. Playback continues without one.
    OverlayUnavailable,
    DisplayBusy,
    Device,
}

/// Outcome of a native submission that may block on GPU fences.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Submission {
    /// The picture was submitted and presented.
    Drawn,
    /// The hardware layout cannot be sampled directly; upload software planes.
    Fallback,
    /// The picture or the connection was invalidated during a fence wait.
    /// Nothing was submitted; the reserved image stays reusable.
    Stale,
}

#[derive(Clone, Copy, Debug)]
pub struct Geometry {
    source: Size,
    screen: Size,
    luma: usize,
    chroma: usize,
}

impl Geometry {
    pub fn new(source: Size, docked: bool) -> Result<Self, Error> {
        // Bound all C allocation sizes, including the pair of RGBA8 swapchain images.
        if !source.valid() || source.width > 4096 || source.height > 4096 {
            return Err(Error::InvalidDimensions);
        }
        let w = source.width as usize;
        let h = source.height as usize;
        Ok(Self {
            source,
            screen: if docked {
                Size::new(1920, 1080)
            } else {
                Size::new(1280, 720)
            },
            luma: w * h,
            chroma: w.div_ceil(2) * h.div_ceil(2) * 2,
        })
    }

    pub fn screen(self) -> Size {
        self.screen
    }

    pub fn source(self) -> Size {
        self.source
    }

    pub fn validate(self, y: &[u8], uv: &[u8]) -> Result<(), Error> {
        if y.len() == self.luma && uv.len() == self.chroma {
            Ok(())
        } else {
            Err(Error::InvalidPlanes)
        }
    }

    pub fn plan(self, mode: ScaleMode, transform: DisplayTransform) -> PresentationPlan {
        PresentationPlan::new(self.source, self.screen, mode, transform, false)
    }
}

/// The first six vectors mirror the std140 Transformation in texture_fsh.glsl.
/// Keep the viewport and scissor separate from the uniform-buffer upload.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct Draw {
    uniform: [[f32; 4]; 6],
    viewport: [f32; 4],
    scissor: [u32; 4],
}

impl Draw {
    pub fn new(
        plan: PresentationPlan,
        matrix: [[f32; 3]; 3],
        offset: [f32; 3],
    ) -> Result<Self, Error> {
        let vector = |[x, y, z]: [f32; 3]| [x, y, z, 0.0];
        let [a, b, c] = matrix.map(vector);
        let d = plan.destination;
        Ok(Self {
            uniform: [
                a,
                b,
                c,
                vector(offset),
                plan.uv_data(),
                [plan.rotation as i32 as f32, 0.0, 0.0, 0.0],
            ],
            // Fractional Fit can exceed a screen edge by one float ULP.
            // deko3d floors the origin and converts it to an unsigned pixel.
            viewport: [
                d.x.max(0.0),
                d.y.max(0.0),
                d.width.min(plan.screen.width as f32),
                d.height.min(plan.screen.height as f32),
            ],
            scissor: plan.scissor().ok_or(Error::InvalidDimensions)?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use artemis_video::presentation::Rotation;

    #[test]
    fn odd_chroma_and_bad_lengths() {
        let g = Geometry::new(Size::new(5, 3), false).unwrap();
        assert_eq!(g.validate(&[0; 15], &[0; 12]), Ok(()));
        assert_eq!(g.validate(&[0; 15], &[0; 11]), Err(Error::InvalidPlanes));
        assert_eq!(g.validate(&[0; 16], &[0; 12]), Err(Error::InvalidPlanes));
        for w in [-1, 0, 4097, i32::MAX] {
            assert!(Geometry::new(Size::new(w, 480), false).is_err());
        }
    }

    #[test]
    fn fit_keeps_black_bars_on_both_outputs() {
        for (dock, screen, viewport) in [
            (false, Size::new(1280, 720), [160, 0, 960, 720]),
            (true, Size::new(1920, 1080), [240, 0, 1440, 1080]),
        ] {
            let g = Geometry::new(Size::new(640, 480), dock).unwrap();
            assert_eq!(g.screen(), screen);
            let plan = g.plan(ScaleMode::Fit, DisplayTransform::default());
            let draw = Draw::new(plan, [[0.; 3]; 3], [0.; 3]).unwrap();
            assert_eq!(draw.scissor, viewport);
            assert_eq!(draw.viewport, viewport.map(|v| v as f32));
            assert_eq!(draw.uniform[4], [0., 0., 1., 1.]);
        }
    }

    #[test]
    fn fractional_fit_viewport_does_not_wrap() {
        let g = Geometry::new(Size::new(1248, 540), false).unwrap();
        let plan = g.plan(ScaleMode::Fit, DisplayTransform::default());
        let draw = Draw::new(plan, [[0.; 3]; 3], [0.; 3]).unwrap();
        assert_eq!(draw.viewport[0], 0.);
        assert_eq!(draw.viewport[2], 1280.);
    }

    #[test]
    fn rotated_fill_and_std140_offsets() {
        let g = Geometry::new(Size::new(480, 640), true).unwrap();
        let transform = DisplayTransform {
            rotation: Rotation::Deg90,
            ..Default::default()
        };
        let plan = g.plan(ScaleMode::Fill, transform);
        let draw = Draw::new(plan, [[1., 2., 3.]; 3], [4., 5., 6.]).unwrap();
        assert_eq!(draw.scissor, [0, 0, 1920, 1080]);
        assert_eq!(draw.uniform[0], [1., 2., 3., 0.]);
        assert_eq!(draw.uniform[3], [4., 5., 6., 0.]);
        assert_eq!(draw.uniform[4], [0., 0.125, 1., 4. / 3.]);
        assert_eq!(draw.uniform[5][0], 90.);
        assert_eq!(std::mem::offset_of!(Draw, viewport), 96);
        assert_eq!(std::mem::offset_of!(Draw, scissor), 112);
        assert_eq!(std::mem::size_of::<Draw>(), 128);
    }
}
