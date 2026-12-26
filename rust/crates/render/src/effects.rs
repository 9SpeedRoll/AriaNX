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
        // With a pixel-aligned full-screen viewport, the last RGBA8 target
        // and the swapchain have identical coordinates and precision. Skip
        // the target and its identity blit. Letterboxing still needs a local
        // origin for gl_FragCoord (EASU/RCAS), and dithering needs the blit.
        if !f.dithering
            && output == plan.screen
            && frame.direct.viewport == [0., 0., output.width as f32, output.height as f32]
        {
            debug_assert!(next > 1);
            frame.passes[next - 1].target = [0, 0];
            return Ok(frame);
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
    fn handheld_native_720p_skips_upscaling_but_can_still_use_post_targets() {
        let geometry = Geometry::new(Size::new(1280, 720), false).unwrap();
        for scale in [ScaleMode::Fit, ScaleMode::Fill, ScaleMode::Stretch] {
            for mode in [0, 2, 3, 4] {
                for rcas in [false, true] {
                    for dither in [false, true] {
                        let frame = FramePlan::new(
                            geometry,
                            profile_filters(mode, rcas, 0.2, dither, 3.0),
                            scale,
                            DisplayTransform::default(),
                            [[0.; 3]; 3],
                            [0.; 3],
                        )
                        .unwrap();
                        let expected = match (rcas, mode != 0 && dither) {
                            (false, false) => [0; 4],
                            (true, false) => [DECODE, RCAS, 0, 0],
                            (false, true) => [DECODE, PRESENT, 0, 0],
                            (true, true) => [DECODE, RCAS, PRESENT, 0],
                        };
                        assert_eq!(shaders(&frame), expected);
                        if expected[0] != 0 {
                            assert_eq!(frame.passes[0].target, [1280, 720]);
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn preset_selects_easu_then_rcas_then_dither() {
        for strength in [0.5, 0.35, 0.2] {
            let filters = profile_filters(2, true, strength, true, 12.);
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
    fn frame_after_a_preset_uses_the_new_scaler_and_sharpening() {
        let source = Size::new(1280, 720);
        let frame = |mode, sharpen, strength| {
            plan(
                source,
                profile_filters(mode, sharpen, strength, false, 3.),
                ScaleMode::Fill,
                DisplayTransform::default(),
            )
        };
        assert_eq!(shaders(&frame(2, true, 0.35)), [DECODE, FSR, RCAS, 0]);
        assert_eq!(shaders(&frame(3, true, 0.35)), [DECODE, SGSR, RCAS, 0]);
        assert_eq!(shaders(&frame(4, false, 0.35)), [DECODE, NIS, 0, 0]);
        assert_eq!(shaders(&frame(0, false, 0.35)), [0; 4]);
        let manual = frame(2, true, 0.83);
        assert_eq!(manual.passes[2].constants[0], rcas_constants(0.83));
        assert_eq!(shaders(&frame(2, false, 0.83)), [DECODE, FSR, 0, 0]);
    }

    #[test]
    fn rotation_and_fill_apply_crop_once() {
        let transform = DisplayTransform {
            rotation: Rotation::Deg90,
            ..DisplayTransform::default()
        };
        for shader in [FSR, SGSR, NIS] {
            let f = profile_filters(shader as i32, false, 0., false, 0.);
            let frame = plan(Size::new(480, 640), f, ScaleMode::Fill, transform);
            assert_eq!(shaders(&frame), [DECODE, shader, 0, 0]);
            assert_eq!(frame.passes[1].target, [0, 0]);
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
        let rcas = profile_filters(0, true, 0.35, true, 3.);
        let dither = profile_filters(2, false, 0., true, 0.1);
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
            let f = profile_filters(mode, true, f32::NAN, true, 5.);
            assert_eq!(shaders(&plan(small, f, ScaleMode::Fill, normal)), [0; 4]);
        }
    }

    #[test]
    fn only_skip_pixel_aligned_identity_blits() {
        let input = Size::new(960, 540);
        for docked in [false, true] {
            let g = Geometry::new(input, docked).unwrap();
            for mode in [ScaleMode::Fill, ScaleMode::Stretch, ScaleMode::Fit] {
                for (upscale, rcas, shaders_used) in [
                    (0, true, [DECODE, RCAS, 0, 0]),
                    (2, false, [DECODE, FSR, 0, 0]),
                    (3, false, [DECODE, SGSR, 0, 0]),
                    (4, false, [DECODE, NIS, 0, 0]),
                    (2, true, [DECODE, FSR, RCAS, 0]),
                ] {
                    let frame = FramePlan::new(
                        g,
                        profile_filters(upscale, rcas, 0.5, false, 0.),
                        mode,
                        DisplayTransform::default(),
                        [[0.; 3]; 3],
                        [0.; 3],
                    )
                    .unwrap();
                    assert_eq!(shaders(&frame), shaders_used);
                    let last = shaders_used.iter().position(|&s| s == 0).unwrap() - 1;
                    assert_eq!(frame.passes[last].target, [0, 0]);
                    assert!(frame.passes[..last].iter().all(|p| p.target[0] > 0));
                    // upscaling_pass_fsh samples at the pixel center. With
                    // linear filtering the maximum channel error on any pair
                    // of neighboring RGBA8 pixels must round back to zero.
                    for axis in [0, 1] {
                        let width = frame.direct.viewport[axis + 2];
                        for i in 0..width as u32 {
                            let uv = (i as f32 + 0.5 - frame.direct.viewport[axis]) / width;
                            let sample = uv * width - 0.5;
                            assert!((sample - i as f32).abs() * 255. < 0.5);
                        }
                    }
                }
            }
        }
        // A rounded post target can equal the screen while Fit leaves a
        // fractional offset. The last pass must still apply that viewport.
        let f = profile_filters(0, true, 0.5, false, 0.);
        let almost = plan(
            Size::new(1925, 1083),
            f,
            ScaleMode::Fit,
            DisplayTransform::default(),
        );
        assert_eq!(shaders(&almost), [DECODE, RCAS, PRESENT, 0]);
        assert_eq!(almost.passes[1].target, [1920, 1080]);
        assert!(almost.direct.viewport[0] > 0.);
    }

    #[test]
    fn native_pipeline_abi() {
        assert_eq!(std::mem::offset_of!(Pass, constants), 16);
        assert_eq!(std::mem::size_of::<Pass>(), 112);
        assert_eq!(std::mem::offset_of!(FramePlan, passes), 128);
        assert_eq!(std::mem::size_of::<FramePlan>(), 576);
    }
}
