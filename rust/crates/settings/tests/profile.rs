use artemis_settings::*;
use serde_json::json;

#[test]
fn software_threads_default_to_four_and_preserve_existing_profiles() {
    assert_eq!(Settings::default().stream.decoder_threads, 4);
    let mut store = ProfileStore::default();
    assert!(store.add_missing_defaults() > 0);
    assert!(store.list().iter().all(|p| p.decoder_threads == 4));
    assert_eq!(Profile::from_json(json!({})).unwrap().decoder_threads, 4);
    for count in [0, 2, 3, 4] {
        let saved = Profile::from_json(json!({"decoder_threads": count})).unwrap();
        assert_eq!(saved.decoder_threads, count);
        assert_eq!(
            Profile::from_json(saved.to_json()).unwrap().decoder_threads,
            count
        );
    }
}

#[test]
fn rcas_starts_off_for_global_and_named_launches_but_respects_saved_choices() {
    let mut settings = Settings::default();
    let mut store = ProfileStore::default();
    assert!(store.add_missing_defaults() > 0);
    assert!(store.list().iter().all(|p| !p.rcas));
    assert!(!settings.effective_profile(&store, "pc").rcas);

    let blank = store.create("Blank", None);
    store.select_for_host("pc", &blank);
    assert!(!settings.effective_profile(&store, "pc").rcas);
    let legacy = Profile::from_json(json!({"rcas_strength": 0.6})).unwrap();
    assert!(!legacy.rcas);

    settings.stream.rcas = true;
    let copy = store.create("Sharp", Some(&settings.snapshot()));
    store.select_for_host("pc", &copy);
    settings.stream.rcas = false;
    assert!(settings.effective_profile(&store, "pc").rcas);
    assert!(!settings.effective_profile(&store, "unbound").rcas);
    assert!(
        Profile::from_json(store.get(&copy).unwrap().to_json())
            .unwrap()
            .rcas
    );
}

#[test]
fn only_multithreaded_software_avc_and_hevc_request_slices() {
    let mut p = Profile::default();
    for codec in [VideoCodec::H264, VideoCodec::H265, VideoCodec::Av1] {
        p.video_codec = codec;
        for threads in [0, 1, 2, 4] {
            p.decoder_threads = threads;
            p.use_hw_decoding = true;
            assert!(!p.request_slice_threads());
            p.use_hw_decoding = false;
            assert_eq!(
                p.request_slice_threads(),
                threads > 1 && codec != VideoCodec::Av1
            );
        }
    }
}

#[test]
fn pacing_presets_preserve_legacy_profiles_and_round_trip() {
    let mut p = Profile::from_json(json!({"low_latency_pacing":true})).unwrap();
    assert_eq!(p.pacing_preset(), PacingPreset::LowLatency);
    assert_eq!(Profile::default().pacing_preset(), PacingPreset::Smooth);
    for preset in PacingPreset::ALL {
        p.set_pacing_preset(preset);
        let saved = p.to_json();
        assert_eq!(saved["low_latency_pacing"], preset != PacingPreset::Smooth);
        assert_eq!(Profile::from_json(saved).unwrap().pacing_preset(), preset);
    }
}

#[test]
fn mouse_defaults_only_fill_missing_profile_values() {
    let p = Profile::from_json(json!({})).unwrap();
    assert_eq!((p.mouse_speed_multiplier, p.mouse_wheel_percent), (47, 100));
    let saved = Profile::from_json(json!({
        "mouse_speed_multiplier": 42, "mouse_wheel_percent": 50
    }))
    .unwrap();
    assert_eq!(
        (saved.mouse_speed_multiplier, saved.mouse_wheel_percent),
        (42, 50)
    );
    assert_eq!(Profile::from_json(saved.to_json()).unwrap(), saved);
}

#[test]
fn four_pointer_choices_preserve_all_six_saved_modes() {
    use PointerMode::*;
    assert_eq!(Profile::default().pointer_mode, NaturalTrackpad);
    for (stored, mode, choice) in [
        ("natural-trackpad", NaturalTrackpad, 0),
        ("gaming-trackpad", GamingTrackpad, 0),
        ("multitouch", Multitouch, 1),
        ("absolute", Absolute, 2),
        ("absolute-swapped", AbsoluteSwapped, 2),
        ("disabled", Disabled, 3),
    ] {
        let p = Profile::from_json(json!({"pointer_mode":stored})).unwrap();
        assert_eq!(p.pointer_mode, mode);
        assert_eq!(mode.choice(), choice);
        assert_eq!(mode.with_choice(choice), mode);
        assert_eq!(p.to_json()["pointer_mode"], stored);
        assert_eq!(p.to_json()["touchscreen_mouse_mode"], mode == Multitouch);
        assert_eq!(mode.with_choice(4), mode);
        if choice != 0 {
            assert_eq!(mode.with_gaming(true), mode);
        }
        if choice != 2 {
            assert_eq!(mode.with_swapped(true), mode);
        }
    }
    assert_eq!(NaturalTrackpad.with_gaming(true), GamingTrackpad);
    assert_eq!(GamingTrackpad.with_gaming(false), NaturalTrackpad);
    assert_eq!(Absolute.with_swapped(true), AbsoluteSwapped);
    assert_eq!(AbsoluteSwapped.with_swapped(false), Absolute);
}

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
fn preset_import_fills_missing_values_but_keeps_manual_overrides() {
    for (id, strength) in [(1, 0.50), (2, 0.35), (3, 0.20)] {
        let p = Profile::from_json(json!({"fsr_preset":id})).unwrap();
        assert_eq!(
            (p.fsr_preset, p.upscaling_mode, p.rcas, p.rcas_strength),
            (id, 2, true, strength)
        );
        assert_eq!(Profile::from_json(p.to_json()).unwrap(), p);
    }
    let mut store = ProfileStore::default();
    store.import(json!({"profiles":[
        {"id":"manual", "fsr_preset":2, "upscaling_mode":4, "rcas":false, "rcas_strength":0.9},
        {"id":"off", "fsr_preset":2, "upscaling_mode":0},
        {"id":"soft", "fsr_preset":2, "rcas_strength":0.18},
        {"id":"legacy", "fsr_preset":2, "upscaling_mode":2},
        {"id":"invalid", "fsr_preset":999}
    ]}), false).unwrap();
    let manual = store.get("manual").unwrap();
    assert_eq!(
        (
            manual.fsr_preset,
            manual.upscaling_mode,
            manual.rcas,
            manual.rcas_strength
        ),
        (0, 4, false, 0.9)
    );
    let off = store.get("off").unwrap();
    assert_eq!(
        (off.fsr_preset, off.upscaling_mode, off.rcas_strength),
        (0, 0, 0.2)
    );
    let soft = store.get("soft").unwrap();
    assert_eq!(
        (soft.fsr_preset, soft.upscaling_mode, soft.rcas_strength),
        (0, 2, 0.18)
    );
    let legacy = store.get("legacy").unwrap();
    assert_eq!(
        (
            legacy.fsr_preset,
            legacy.upscaling_mode,
            legacy.rcas_strength
        ),
        (2, 2, 0.35)
    );
    let invalid = store.get("invalid").unwrap();
    assert_eq!((invalid.fsr_preset, invalid.upscaling_mode), (0, 0));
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

#[test]
fn adaptive_buffer_requires_explicit_opt_in() {
    let mut profile = Profile::from_json(json!({})).unwrap();
    assert!(!profile.adaptive_socket_buffer);
    assert_eq!(profile.frames_queue_size, 3);
    assert!(!profile.low_latency_pacing);
    assert_eq!(profile.resolved_packet_size(), 1392);
    let legacy = Profile::from_json(json!({"adaptive_socket_buffer": true})).unwrap();
    assert!(!legacy.adaptive_socket_buffer);
    profile.adaptive_socket_buffer = true;
    assert!(
        Profile::from_json(profile.to_json())
            .unwrap()
            .adaptive_socket_buffer
    );
}
