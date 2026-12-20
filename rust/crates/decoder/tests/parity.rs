use artemis_decoder::*;

#[test]
fn negotiated_formats_and_hardware_policy() {
    use Backend::*;
    for (fmt, sdr, hdr) in [
        (Format::H264, 1, 1),
        (Format::Hevc, 0x100, 0x300),
        (Format::Av1, 0x1000, 0x3000),
    ] {
        assert_eq!(fmt.supported_mask(false), sdr);
        assert_eq!(fmt.supported_mask(true), hdr);
    }
    assert_eq!(Format::from_negotiated(0x300), None);
    assert_eq!(Format::from_negotiated(0x200), Some(Format::HevcMain10));
    assert!(Format::from_negotiated(0x2000).unwrap().ten_bit());
    for platform in [
        Platform::Switch,
        Platform::Apple,
        Platform::Linux,
        Platform::Windows,
        Platform::Android,
    ] {
        assert_eq!(platform.candidates(Format::Av1Main10, true), [Software]);
        assert_eq!(platform.candidates(Format::H264, false), [Software]);
    }
    assert_eq!(
        Platform::Switch.candidates(Format::HevcMain10, true),
        [NvTegra]
    );
    assert_eq!(
        Platform::Linux.candidates(Format::H264, true),
        [Vaapi, Cuda, Vdpau, Software]
    );
    assert_eq!(
        Platform::Windows.candidates(Format::Hevc, true),
        [D3d11Va, Software]
    );
    assert!(NvTegra.direct_frames(false));
    assert!(D3d11Va.direct_frames(true));
    assert!(!D3d11Va.direct_frames(false));
    assert!(!Platform::Switch.direct_submit());
    assert_eq!(SLICES_PER_FRAME, 4);
}

#[test]
fn decoder_threading_matches_hardware_slice_and_av1_limits() {
    let mut cfg = Config::new(Format::H264, 1280, 720);
    let hw = cfg.threading(Platform::Switch, Backend::NvTegra, true);
    assert_eq!(
        hw,
        ThreadPlan {
            mode: ThreadMode::Single,
            count: 1,
            low_delay: true,
            disable_film_grain: false
        }
    );
    let sw = cfg.threading(Platform::Switch, Backend::Software, true);
    assert_eq!(
        (sw.mode, sw.count, sw.low_delay),
        (ThreadMode::Slice, 3, false)
    );
    assert_eq!(
        cfg.threading(Platform::Linux, Backend::Software, true)
            .count,
        4
    );
    assert_eq!(cfg.threading(Platform::Linux, Backend::Software, false), hw);
    cfg.format = Format::Av1;
    for (threads, switch, desktop) in [
        (-1, 3, 0),
        (0, 3, 0),
        (1, 1, 1),
        (2, 2, 2),
        (4, 3, 4),
        (16, 3, 8),
    ] {
        cfg.threads = threads;
        let nx = cfg.threading(Platform::Switch, Backend::Software, false);
        let pc = cfg.threading(Platform::Windows, Backend::Software, false);
        assert_eq!(
            (nx.mode, nx.count, pc.count),
            (ThreadMode::Av1Bounded, switch, desktop)
        );
        assert!(nx.low_delay && nx.disable_film_grain && !pc.disable_film_grain);
    }
}

fn plane(data: &[u8], stride: i32) -> Plane<'_> {
    Plane { data, stride }
}

#[test]
fn aligned_layout_and_checked_dimensions() {
    let l = Layout::new(1280, 720, 64).unwrap();
    assert_eq!((l.chroma_width, l.chroma_height), (640, 360));
    assert_eq!((l.luma_bytes, l.chroma_bytes), (1280 * 720, 640 * 360 * 2));
    assert_eq!((l.chroma_offset % 64, l.total_bytes % 64), (0, 0));
    assert_eq!(Layout::new(0, 720, 64), Err(FrameError::InvalidSize));
    assert_eq!(Layout::new(2, 2, 3), Err(FrameError::InvalidAlignment));
    assert_eq!(
        Layout::new(usize::MAX, 2, 256),
        Err(FrameError::InvalidSize)
    );
}

#[test]
fn odd_planar_frames_honor_signed_strides_and_skip_padding() {
    let y = [7, 8, 9, 99, 4, 5, 6, 99, 1, 2, 3];
    let u = [10, 20, 99, 30, 40];
    let v = [50, 60, 99, 70, 80];
    for format in [PixelFormat::Yuv420p, PixelFormat::Yuvj420p] {
        let src = SoftwareFrame {
            width: 3,
            height: 3,
            format,
            color: Color::default(),
            planes: [plane(&y, -4), plane(&u, 3), plane(&v, 3)],
        };
        let out = src.to_nv12().unwrap();
        assert_eq!(out.luma(), [1, 2, 3, 4, 5, 6, 7, 8, 9]);
        assert_eq!(out.chroma(), [10, 50, 20, 60, 30, 70, 40, 80]);
        assert_eq!((out.layout().chroma_offset, out.bytes().len()), (256, 512));
        let mut dst = [99; 32];
        let l = src.pack_into(&mut dst, 8).unwrap();
        assert_eq!(&dst[9..l.chroma_offset], &[99; 7]);
    }
}

#[test]
fn invalid_planes_and_short_outputs_never_partially_write() {
    let mut src = SoftwareFrame {
        width: 2,
        height: 2,
        format: PixelFormat::Nv12,
        color: Color::default(),
        planes: [plane(&[1, 2, 3, 4], 2), plane(&[1], 2), Plane::default()],
    };
    let mut dst = [0xaa; 6];
    assert_eq!(src.pack_into(&mut dst, 1), Err(FrameError::InvalidPlane(1)));
    assert_eq!(dst, [0xaa; 6]);
    src.planes[1] = plane(&[5, 6], 2);
    assert_eq!(
        src.pack_into(&mut dst[..5], 1),
        Err(FrameError::OutputTooSmall)
    );
    assert_eq!(dst, [0xaa; 6]);
    src.planes[0].stride = 0;
    assert_eq!(src.pack_into(&mut dst, 1), Err(FrameError::InvalidPlane(0)));
}

#[test]
fn little_endian_10bit_formats_use_different_bit_positions() {
    let planar = SoftwareFrame {
        width: 2,
        height: 2,
        format: PixelFormat::Yuv420p10le,
        color: Color::default(),
        planes: [
            plane(&[0, 0, 255, 3, 0, 2, 4, 0], 4),
            plane(&[160, 0], 2),
            plane(&[128, 2], 2),
        ],
    };
    let p010 = SoftwareFrame {
        format: PixelFormat::P010le,
        planes: [
            plane(&[0, 0, 192, 255, 0, 128, 0, 1], 4),
            plane(&[0, 40, 0, 160], 4),
            Plane::default(),
        ],
        ..planar
    };
    for frame in [planar, p010] {
        let nv = frame.to_nv12().unwrap();
        assert_eq!(nv.luma(), [0, 255, 128, 1]);
        assert_eq!(nv.chroma(), [40, 160]);
    }
}

#[test]
fn colored_samples_match_the_six_deko3d_matrices() {
    use ColorSpace::*;
    // Evaluate gl_color_matrix and gl_color_offset in DKVideoRendererLegacy.inc
    // with non-neutral chroma so swaps, range errors and wrong matrices differ.
    for (space, limited, full) in [
        (Bt601, [207, 104, 66, 255], [195, 105, 71, 255]),
        (Bt709, [216, 112, 63, 255], [204, 112, 69, 255]),
        (Bt2020, [211, 105, 62, 255], [199, 106, 68, 255]),
    ] {
        for (force, expected) in [(false, limited), (true, full)] {
            let color = Color::effective(space, true, true, force);
            assert_eq!(color.transform().rgba(128, 96, 176), expected);
        }
    }
}

#[test]
fn nvtegra_jpeg_quirk_and_cpu_color_conversion() {
    use ColorSpace::*;
    assert!(Color::effective(Bt601, true, false, false).full_range);
    assert!(!Color::effective(Bt601, true, true, false).full_range);
    assert!(Color::effective(Bt709, false, true, true).full_range);
    for space in [Bt601, Bt709, Bt2020] {
        let t = Color::effective(space, true, true, false).transform();
        assert_eq!(t.rgba(16, 128, 128), [0, 0, 0, 255]);
        assert_eq!(t.rgba(235, 128, 128), [255; 4]);
        assert_eq!(
            Color::effective(space, false, false, true)
                .transform()
                .rgba(16, 128, 128),
            [16, 16, 16, 255]
        );
    }
    let frame = SoftwareFrame {
        width: 2,
        height: 2,
        format: PixelFormat::Nv12,
        color: Color::default(),
        planes: [
            plane(&[81, 81, 99, 81, 81], 3),
            plane(&[90, 240], 2),
            Plane::default(),
        ],
    };
    let nv = frame.to_nv12().unwrap();
    let mut rgba = [0; 16];
    nv.write_rgba(&mut rgba).unwrap();
    assert_eq!(rgba, [254, 0, 0, 255].repeat(4).as_slice());
    assert_eq!(
        nv.write_rgba(&mut rgba[..15]),
        Err(FrameError::OutputTooSmall)
    );
}
