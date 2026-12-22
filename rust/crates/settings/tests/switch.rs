use artemis_settings::*;
#[test]
fn budget_only_applies_to_custom_dimensions() {
    let mut p = Profile {
        resolution_height: 1440,
        ..Profile::default()
    };
    assert_eq!(p.dimensions(1280, 720), (2560, 1440));
    p.resolution_height = -1;
    p.native_resolution_scale = 75;
    assert_eq!(p.dimensions(1280, 720), (960, 540));
    p.custom_resolution_enabled = true;
    p.custom_width = 1080;
    p.custom_height = 1920;
    assert_eq!(p.dimensions(1280, 720), (1080, 1920));
    p.custom_width = 1920;
    assert_eq!(p.dimensions(1280, 720), (1440, 1440));
    p.custom_width = 721;
    p.custom_height = 1081;
    assert_eq!(p.dimensions(1280, 720), (722, 1082));
    assert_eq!(p.refresh_rate_x100(), 6000);
    p.client_refresh_rate_x100 = 5994;
    assert_eq!(p.refresh_rate_x100(), 5994);
}

#[test]
fn warning_follows_yuv_aligned_launch_height_in_both_display_modes() {
    let mut p = Profile {
        resolution_height: 720,
        custom_resolution_enabled: true,
        ..Profile::default()
    };
    for (width, height, warn) in [
        (1280, 1438, false),
        (1280, 1439, true), // YUV rounding to 1440
        (1280, 1440, true),
        (1080, 1920, true),
        (1920, 1440, false), // reduced by the custom resolution pixel budget
        (1920, 1920, true),  // normalized to 1440 by 1440
    ] {
        p.custom_width = width;
        p.custom_height = height;
        assert_eq!(p.high_resolution_may_lag(), warn, "{width}x{height}");
    }
    p.resolution_height = 1440;
    p.custom_height = 720;
    assert!(!p.high_resolution_may_lag());
    p.custom_resolution_enabled = false;
    assert!(p.high_resolution_may_lag());
    p.resolution_height = -1;
    for scale in [50, 75, 100, 200] {
        p.native_resolution_scale = scale;
        for (w, h) in [(1280, 720), (1920, 1080)] {
            assert_eq!(p.high_resolution_may_lag(), p.dimensions(w, h).1 >= 1440);
        }
    }
}

#[test]
fn switch_validation_collects_all_errors_and_normalizes() {
    let p = SwitchStreamProfile {
        width: i32::MAX,
        height: 2000,
        fps: 77,
        bitrate_kbps: 250000,
        decoder_threads: 9,
        codec: "VP9".into(),
    };
    assert_eq!(p.validate().len(), 7);
    let mut p = p.normalized();
    assert!(p.validate().is_empty());
    assert_eq!(
        (p.fps, p.bitrate_kbps, p.decoder_threads, p.codec.as_str()),
        (90, 100000, 2, "HEVC")
    );
    p.codec = "H265".into();
    p.fps = 50;
    let p = p.normalized();
    assert_eq!((p.fps, p.codec.as_str()), (40, "HEVC"));
}
#[test]
fn selector_preserves_ntsc_and_prefers_integer_fallback() {
    for (i, (fps, client_refresh_rate_x100, _)) in FRAME_RATE_PRESETS.into_iter().enumerate() {
        let p = Profile {
            fps,
            client_refresh_rate_x100,
            ..Profile::default()
        };
        assert_eq!(p.frame_rate_preset_index(), i);
    }
    let mut p = Profile {
        fps: 120,
        client_refresh_rate_x100: 1234,
        ..Profile::default()
    };
    assert_eq!(p.frame_rate_preset_index(), 6);
    p.fps = 50;
    assert_eq!(p.frame_rate_preset_index(), 3);
}

#[test]
fn recommended_bitrate_uses_the_launch_size_and_refresh_rate() {
    let mut p = Profile::default();
    for (height, fps, kbps) in [
        (1080, 60, 20000),
        (1080, 30, 10000),
        (720, 60, 10887),
        (1440, 60, 30792),
        (360, 30, 1925),
    ] {
        (p.resolution_height, p.fps) = (height, fps);
        let got = p.recommended_bitrate_kbps((1280, 720));
        assert!((got - kbps).abs() <= 1, "{height}p{fps}: {got}");
    }
    (p.resolution_height, p.fps) = (-1, 60);
    assert_eq!(p.recommended_bitrate_kbps((1920, 1080)), 20000);
    assert!((p.recommended_bitrate_kbps((1280, 720)) - 10887).abs() <= 1);
    p.client_refresh_rate_x100 = 5994;
    assert_eq!(p.recommended_bitrate_kbps((1920, 1080)), 19980);
    p.custom_resolution_enabled = true;
    (p.custom_width, p.custom_height) = (1280, 720);
    assert!(p.recommended_bitrate_kbps((1920, 1080)) < 11000);
}
