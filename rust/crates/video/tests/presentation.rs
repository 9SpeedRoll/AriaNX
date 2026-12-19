use artemis_video::{presentation::*, upscaling::*};

const SCREEN: Size = Size::new(1280, 720);
const MODES: [ScaleMode; 3] = [ScaleMode::Fit, ScaleMode::Fill, ScaleMode::Stretch];

fn rect(x: f32, y: f32, width: f32, height: f32) -> Rect {
    Rect {
        x,
        y,
        width,
        height,
    }
}

#[test]
fn default_fill_and_fractional_fit_edges_match_the_switch() {
    assert_eq!(ScaleMode::default(), ScaleMode::Fill);
    let p = PresentationPlan::new(
        Size::new(720, 1280),
        SCREEN,
        ScaleMode::Fit,
        DisplayTransform::default(),
        true,
    );
    assert_eq!(p.destination, rect(437.5, 0., 405., 720.));
    assert_eq!(p.scissor(), Some([437, 0, 406, 720]));
    assert_eq!(p.post_process, Some(Size::new(405, 720)));
}

#[test]
fn handheld_and_dock_preserve_a_matched_source() {
    for mode in MODES {
        for screen in [SCREEN, Size::new(1920, 1080)] {
            let p = PresentationPlan::new(SCREEN, screen, mode, DisplayTransform::default(), true);
            assert_eq!(
                p.destination,
                rect(0., 0., screen.width as f32, screen.height as f32)
            );
            assert_eq!(p.source, rect(0., 0., 1280., 720.));
            assert_eq!(p.post_process, Some(screen));
            assert!(!p.clear_letterbox_to_black);
            assert_eq!(p.uv_data(), [0., 0., 1., 1.]);
        }
        assert_eq!(mode.next().next().next(), mode);
    }
}

#[test]
fn unclipped_fill_and_renderer_crop_are_distinct() {
    let src = Size::new(1920, 1080);
    let dst = Size::new(1280, 800);
    let fill = ScaleMode::Fill.destination_rect(src, dst);
    assert!(fill.x < 0.0 && fill.width > 1280.0);
    let [fit, fill, stretch] =
        MODES.map(|m| PresentationPlan::new(src, dst, m, DisplayTransform::default(), true));
    assert_eq!(fit.destination, rect(0., 40., 1280., 720.));
    assert_eq!(fit.post_process, Some(SCREEN));
    assert_eq!(fill.source, rect(96., 0., 1728., 1080.));
    assert_eq!(fill.destination, rect(0., 0., 1280., 800.));
    assert_eq!(stretch.source, fit.source);
    assert_eq!(stretch.destination, fill.destination);
    let none = PresentationPlan::new(
        src,
        Size::new(-1, 720),
        ScaleMode::Fit,
        DisplayTransform::default(),
        true,
    );
    assert_eq!(none, PresentationPlan::default());
    assert_eq!(none.local_to_stream([0.5, 0.5]), None);
    assert!(easu_constants(&none).is_none());
}

#[test]
fn four_three_fit_rejects_bars_and_fill_maps_vertical_crop() {
    let frame = Size::new(1024, 768);
    let fit = PresentationPlan::new(
        frame,
        SCREEN,
        ScaleMode::Fit,
        DisplayTransform::default(),
        false,
    );
    assert_eq!(fit.destination, rect(160., 0., 960., 720.));
    assert_eq!(fit.local_to_stream([0.1, 0.5]), None);
    assert_eq!(fit.local_to_stream([0.125, 0.5]), Some([0., 0.5]));
    assert!(fit.clear_letterbox_to_black);
    assert!(easu_constants(&fit).is_none());
    let fill = PresentationPlan::new(
        frame,
        SCREEN,
        ScaleMode::Fill,
        DisplayTransform::default(),
        true,
    );
    assert_eq!(fill.source, rect(0., 96., 1024., 576.));
    assert_eq!(fill.local_to_stream([0., 0.]), Some([0., 0.125]));
    let constants = easu_constants(&fill)
        .unwrap()
        .map(|r| r.map(f32::from_bits));
    assert!((constants[0][3] - 95.9).abs() < 1e-5);
    assert_eq!(
        constants[1],
        [1. / 1024., 1. / 768., 1. / 1024., -1. / 768.]
    );
    assert_eq!(constants[3], [0., 4. / 768., 0., 0.]);
}

#[test]
fn rotation_changes_logical_dimensions_and_uvs_before_zoom() {
    for rotation in [
        Rotation::Deg0,
        Rotation::Deg90,
        Rotation::Deg180,
        Rotation::Deg270,
    ] {
        let xy = [0.25, 0.75];
        assert_eq!(rotation.stream_to_local(rotation.local_to_stream(xy)), xy);
        for mode in MODES {
            for zoom in [1., 2.] {
                for post in [false, true] {
                    let p = PresentationPlan::new(
                        Size::new(720, 1280),
                        SCREEN,
                        mode,
                        DisplayTransform {
                            rotation,
                            zoom,
                            pan: [0.25, 0.],
                        },
                        post,
                    );
                    assert_eq!(p.post_process.is_some(), post);
                    assert_eq!(
                        p.logical_source.width,
                        if rotation.swaps_dimensions() {
                            1280
                        } else {
                            720
                        }
                    );
                    assert_eq!(
                        p.clear_letterbox_to_black,
                        mode == ScaleMode::Fit && !rotation.swaps_dimensions()
                    );
                    if rotation == Rotation::Deg90 && zoom == 1. {
                        assert_eq!(p.local_to_stream([0., 0.]), Some([0., 1.]));
                    }
                    let [x, y, sx, sy] = p.uv_data();
                    assert!(x >= 0. && y >= 0. && x + 1. / sx <= 1.00001 && y + 1. / sy <= 1.00001);
                }
            }
        }
    }
    assert_eq!(
        Rotation::Deg90.local_vector_to_stream([0.5, 0.25]),
        [0.25, -0.5]
    );
}

#[test]
fn pan_cannot_escape_fill_crop() {
    let p = PresentationPlan::new(
        Size::new(1024, 768),
        SCREEN,
        ScaleMode::Fill,
        DisplayTransform {
            zoom: 10.,
            pan: [1., -1.],
            ..Default::default()
        },
        true,
    );
    assert_eq!(p.source, rect(768., 96., 256., 144.));
    assert_eq!(p.local_to_stream([1., 1.]), Some([1., 0.3125]));
    let invalid = DisplayTransform {
        zoom: f32::NAN,
        pan: [1., f32::NAN],
        ..Default::default()
    };
    assert_eq!(invalid.normalized(), DisplayTransform::default());
}

#[test]
fn presets_preserve_manual_choices_when_off_and_set_fsr1_when_active() {
    let manual = Filters {
        mode: UpscalingMode::Nis,
        dithering: true,
        dithering_strength: 12.,
        ..Default::default()
    };
    let mut f = manual;
    for value in [-1, 0, 4] {
        assert!(!FsrPreset::from(value).apply(&mut f));
        assert_eq!(f, manual);
    }
    for (value, strength) in [(1, 0.5), (2, 0.35), (3, 0.2)] {
        assert!(FsrPreset::from(value).apply(&mut f));
        assert_eq!(f.mode, UpscalingMode::Fsr1);
        assert!(f.rcas && f.dithering);
        assert_eq!(f.rcas_strength, strength);
    }
    assert_eq!(rcas_constants(0.5), [0.5_f32.to_bits(), 0, 0, 0]);
    for i in 0..=3 {
        assert_eq!(UpscalingMode::from_switch_index(i).switch_index(), i);
    }
    assert!(!f.use_direct_path(ScaleMode::Fit, 1.));
    assert!(f.use_direct_path(ScaleMode::Fit, 2.));
    assert!(!f.use_direct_path(ScaleMode::Fill, 2.));
    let same = f.requested(SCREEN, SCREEN);
    assert_eq!(same.mode, UpscalingMode::Off);
    assert!(same.dithering && same.rcas);
    assert_eq!(same.dithering_strength, 10.);
    assert_eq!(
        f.requested(SCREEN, Size::new(1920, 1080)).mode,
        UpscalingMode::Fsr1
    );
}
