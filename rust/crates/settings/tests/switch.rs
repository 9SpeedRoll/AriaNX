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
