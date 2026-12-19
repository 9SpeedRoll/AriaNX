use artemis_settings::*;
use serde_json::json;

#[test]
fn legacy_profile_fields_roundtrip() {
    let p=Profile::from_json(json!({
        "name":"", "resolution_height":900,"aspect_ratio":1,"video_codec":"av1","audio_backend":1,
        "swap_ui_keys":true,"swap_ui_xy":false,"pointer_mode":"unknown","touchscreen_mouse_mode":true,
        "keyboard_type":9,"client_refresh_rate_x100":5994,"deadzone_right":2,"rcas_strength":-1
    })).unwrap();
    assert_eq!(p.name, "Profile");
    assert_eq!(p.resolution_width(), 960);
    assert_eq!(p.video_codec, VideoCodec::Av1);
    assert_eq!(p.audio_backend, AudioBackend::Audren);
    assert_eq!(p.pointer_mode, PointerMode::Multitouch);
    assert!(p.swap_ui_ab && !p.swap_ui_xy);
    assert_eq!((p.keyboard_type, p.client_refresh_rate_x100), (0, 5994));
    assert_eq!((p.deadzone_right, p.rcas_strength), (1., 0.));
    let v = p.to_json();
    assert_eq!(v["swap_ui_keys"], true);
    assert_eq!(v["aspect_ratio"], "4:3");
    assert_eq!(Profile::from_json(v).unwrap(), p);
}

#[test]
fn normalization_and_fsr() {
    let mut p = Profile {
        resolution_height: -1,
        native_resolution_scale: 200,
        custom_width: 1,
        custom_height: i32::MAX,
        frames_queue_size: 0,
        packet_size: 1392,
        prevent_packet_loss: true,
        volume: 101,
        ..Profile::default()
    };
    p.normalize();
    assert_eq!(normalize_height(i32::MIN), 360);
    assert_eq!(p.resolution_width(), 0);
    assert!(p.high_resolution_may_lag());
    assert_eq!(
        (
            p.custom_width,
            p.custom_height,
            p.frames_queue_size,
            p.volume
        ),
        (1920, 7680, 1, 100)
    );
    assert_eq!(p.resolved_packet_size(), 1024);
    p.packet_size = 1234;
    assert_eq!(p.resolved_packet_size(), 1234);
    assert_eq!(p.fsr_preset, 0);
    p.set_fsr_preset(2);
    p.set_fsr_preset(0);
    assert_eq!((p.upscaling_mode, p.rcas, p.rcas_strength), (2, true, 0.35));
}
