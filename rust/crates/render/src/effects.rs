//! Translate active stream settings into the original Switch shader passes.
use super::{DisplayTransform, Draw, Error, Geometry, PresentationPlan, ScaleMode, Size};
use artemis_video::upscaling::{easu_constants, rcas_constants, Filters, UpscalingMode};

/// Numeric IDs match the bundled shader order and native/render.c.
const DECODE: u32 = 1;
const FSR: u32 = 2;
const SGSR: u32 = 3;
const NIS: u32 = 4;
const RCAS: u32 = 5;
const PRESENT: u32 = 6;

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(crate) struct Pass {
    shader: u32,
    target: [u32; 2],
    bytes: u32,
    constants: [[u32; 4]; 6],
}

impl Pass {
    fn new<const N: usize>(shader: u32, size: Size, uniforms: [[u32; 4]; N]) -> Self {
        let mut pass = Self {
            shader,
            target: [size.width as u32, size.height as u32],
            bytes: (N * 16) as u32,
            ..Self::default()
        };
        pass.constants[..N].copy_from_slice(&uniforms);
        pass
    }
}

/// Up to three offscreen passes followed by a presentation pass. A zero
/// target selects the swapchain. A zero shader ends the pass list.
#[repr(C)]
pub(crate) struct FramePlan {
    direct: Draw,
    passes: [Pass; 4],
}

impl FramePlan {
    pub(crate) fn new(
        geometry: Geometry,
        mut filters: Filters,
        mode: ScaleMode,
        transform: DisplayTransform,
        matrix: [[f32; 3]; 3],
        offset: [f32; 3],
    ) -> Result<Self, Error> {
        if filters.mode == UpscalingMode::MetalFx {
            filters.mode = UpscalingMode::Off;
        }
        let mut f = filters.requested(geometry.source(), geometry.screen());
        if filters.use_direct_path(mode, transform.normalized().zoom) {
            f = Filters::default();
        }
        let upscale = match f.mode {
            UpscalingMode::Fsr1 => FSR,
            UpscalingMode::Sgsr1 => SGSR,
            UpscalingMode::Nis => NIS,
            _ => 0,
        };
        let post = upscale != 0 || f.rcas || f.dithering;
        let plan =
            PresentationPlan::new(geometry.source(), geometry.screen(), mode, transform, post);
        let mut frame = Self {
            direct: Draw::new(plan, matrix, offset)?,
            passes: [Pass::default(); 4],
        };
        let Some(output) = plan.post_process else {
            return Ok(frame);
        };
        let mut decode = frame.direct.uniform;
        if upscale == FSR {
            // FSR applies the crop via con0. The fork's SGSR and NIS shaders
            // sample normalized UVs, so keep their crop in the decode pass.
            decode[4] = [0., 0., 1., 1.];
        }
        let first = if upscale == 0 {
            output
        } else {
            plan.logical_source
        };
        frame.passes[0] = Pass::new(DECODE, first, decode.map(|v| v.map(f32::to_bits)));
        let mut next = 1;
        if upscale != 0 {
            let constants = easu_constants(&plan).ok_or(Error::InvalidDimensions)?;
            frame.passes[next] = Pass::new(upscale, output, constants);
            next += 1;
        }
        if f.rcas {
            frame.passes[next] = Pass::new(RCAS, output, [rcas_constants(f.rcas_strength)]);
            next += 1;
        }
        let control = if f.dithering {
            [1., f.dithering_strength, 0., 0.]
        } else {
            [0.; 4]
        };
        frame.passes[next] = Pass::new(PRESENT, Size::default(), [control.map(f32::to_bits)]);
        Ok(frame)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profile_filters;
    use artemis_video::presentation::Rotation;

    fn plan(
        source: Size,
        filters: Filters,
        mode: ScaleMode,
        transform: DisplayTransform,
    ) -> FramePlan {
        FramePlan::new(
            Geometry::new(source, true).unwrap(),
            filters,
            mode,
            transform,
            [[1.; 3]; 3],
            [0.; 3],
        )
        .unwrap()
    }

    fn shaders(frame: &FramePlan) -> [u32; 4] {
        frame.passes.map(|pass| pass.shader)
    }

    #[test]
    fn preset_selects_easu_then_rcas_then_dither() {
        for (preset, strength) in [(1, 0.5), (2, 0.35), (3, 0.2)] {
            let filters = profile_filters(4, preset, false, 0., true, 12.);
            let frame = plan(
                Size::new(1280, 720),
                filters,
                ScaleMode::Fill,
                DisplayTransform::default(),
            );
            assert_eq!(shaders(&frame), [DECODE, FSR, RCAS, PRESENT]);
            assert_eq!(
                frame.passes.map(|p| p.target),
                [[1280, 720], [1920, 1080], [1920, 1080], [0, 0]]
            );
            assert_eq!(frame.passes.map(|p| p.bytes), [96, 64, 16, 16]);
            let [sx, sy, x0, y0] = frame.passes[1].constants[0].map(f32::from_bits);
            for (actual, expected) in [(sx, 2. / 3.), (sy, 2. / 3.), (x0, -1. / 6.), (y0, -1. / 6.)]
            {
                assert!((actual - expected).abs() < 0.000001);
            }
            let factor = f32::from_bits(frame.passes[2].constants[0][0]);
            assert!((factor - 2.0f32.powf(-2.0 * (1. - strength))).abs() < 0.000001);
            assert_eq!(
                frame.passes[3].constants[0].map(f32::from_bits),
                [1., 10., 0., 0.]
            );
        }
    }

    #[test]
    fn rotation_and_fill_apply_crop_once() {
        let transform = DisplayTransform {
            rotation: Rotation::Deg90,
            ..DisplayTransform::default()
        };
        for shader in [FSR, SGSR, NIS] {
            let f = profile_filters(shader as i32, 0, false, 0., false, 0.);
            let frame = plan(Size::new(480, 640), f, ScaleMode::Fill, transform);
            assert_eq!(shaders(&frame), [DECODE, shader, PRESENT, 0]);
            assert_eq!(frame.passes[0].target, [640, 480]);
            assert_eq!(frame.passes[0].constants[5][0], 90f32.to_bits());
            let crop = [0., 0.125, 1., 4. / 3.];
            assert_eq!(frame.direct.uniform[4], crop);
            let uv = frame.passes[0].constants[4].map(f32::from_bits);
            if shader == FSR {
                assert_eq!(uv, [0., 0., 1., 1.]);
                let con0 = frame.passes[1].constants[0].map(f32::from_bits);
                assert!((con0[3] - (60. + 0.5 / 3. - 0.5)).abs() < 0.00001);
            } else {
                assert_eq!(uv, crop);
            }
        }
    }

    #[test]
    fn direct_zoom_and_filter_only_paths_match_switch() {
        let small = Size::new(640, 480);
        let full = Size::new(1920, 1080);
        let normal = DisplayTransform::default();
        let zoom = DisplayTransform { zoom: 2., ..normal };
        let rcas = profile_filters(0, 0, true, 0.35, true, 3.);
        let dither = profile_filters(2, 0, false, 0., true, 0.1);
        for mode in [ScaleMode::Fit, ScaleMode::Stretch] {
            assert_eq!(shaders(&plan(small, dither, mode, zoom)), [0; 4]);
        }
        assert_eq!(
            shaders(&plan(small, dither, ScaleMode::Fill, zoom)),
            [DECODE, FSR, PRESENT, 0]
        );
        let sharpened = plan(small, rcas, ScaleMode::Fit, normal);
        assert_eq!(shaders(&sharpened), [DECODE, RCAS, PRESENT, 0]);
        assert_eq!(sharpened.passes[0].target, [1440, 1080]);
        assert_eq!(sharpened.direct.scissor, [240, 0, 1440, 1080]);
        assert_eq!(sharpened.passes[2].constants[0], [0; 4]);
        let dithered = plan(full, dither, ScaleMode::Fill, normal);
        assert_eq!(shaders(&dithered), [DECODE, PRESENT, 0, 0]);
        assert_eq!(
            dithered.passes[1].constants[0].map(f32::from_bits),
            [1., 1., 0., 0.]
        );
        for mode in [-1, 0, 1, 5] {
            let f = profile_filters(mode, 0, true, f32::NAN, true, 5.);
            assert_eq!(shaders(&plan(small, f, ScaleMode::Fill, normal)), [0; 4]);
        }
    }

    #[test]
    fn native_pipeline_abi() {
        assert_eq!(std::mem::offset_of!(Pass, constants), 16);
        assert_eq!(std::mem::size_of::<Pass>(), 112);
        assert_eq!(std::mem::offset_of!(FramePlan, passes), 128);
        assert_eq!(std::mem::size_of::<FramePlan>(), 576);
    }
}
