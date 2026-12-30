use artemis_settings::*;
use serde_json::{json, Value};
use std::fs;

#[test]
fn triple_buffer_defaults_on_for_older_installs_and_respects_explicit_opt_out() {
    assert!(!Settings::default().global.disable_triple_buffer);
    let dir = std::env::temp_dir().join(format!("artemis-triple-buffer-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let path = dir.join("settings.json");
    // Earlier builds stored a positive opt-in. Only the new opt-out disables it.
    for legacy in [None, Some(false), Some(true)] {
        for opt_out in [None, Some(false), Some(true)] {
            let mut doc = json!({"settings": {}});
            if let Some(value) = legacy {
                doc["settings"]["rust_triple_buffer"] = json!(value);
            }
            if let Some(value) = opt_out {
                doc["settings"]["rust_disable_triple_buffer"] = json!(value);
            }
            fs::write(&path, doc.to_string()).unwrap();
            let expected = opt_out.unwrap_or(false);
            let loaded = Settings::load(&dir).unwrap();
            assert_eq!(loaded.global.disable_triple_buffer, expected, "{doc}");
            loaded.save(&dir).unwrap();
            let saved: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            assert_eq!(saved["settings"]["rust_disable_triple_buffer"], expected);
            let reloaded = Settings::load(&dir).unwrap();
            assert_eq!(reloaded.global.disable_triple_buffer, expected, "{doc}");
        }
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn display_queue_recovery_defaults_on_and_retains_saved_choice_outside_profiles() {
    const KEY: &str = "rust_auto_display_queue_recovery";
    assert!(Settings::default().global.auto_display_queue_recovery);
    let dir = std::env::temp_dir().join(format!("artemis-display-recovery-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let path = dir.join("settings.json");
    let older = json!({"settings": {
        "rust_disable_triple_buffer": true,
        "rust_rubylight_phase_lock": true
    }});
    fs::write(&path, older.to_string()).unwrap();
    let mut settings = Settings::load(&dir).unwrap();
    assert!(settings.global.auto_display_queue_recovery);
    assert!(settings.global.early_image_acquisition);
    for enabled in [false, true] {
        settings.global.auto_display_queue_recovery = enabled;
        settings.global.early_image_acquisition = !enabled;
        settings.save(&dir).unwrap();
        let saved: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(saved["settings"][KEY], enabled);
        settings = Settings::load(&dir).unwrap();
        assert_eq!(settings.global.auto_display_queue_recovery, enabled);
        assert_eq!(settings.global.early_image_acquisition, !enabled);
        assert!(settings
            .snapshot()
            .to_json()
            .get("rust_early_image_acquisition")
            .is_none());
        assert!(settings.global.disable_triple_buffer);
        assert!(settings.global.rubylight_phase_lock);
        assert!(settings.snapshot().to_json().get(KEY).is_none());
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn startup_animation_defaults_on_and_persists_outside_profiles() {
    const KEY: &str = "rust_animate_stream_startup";
    let dir = std::env::temp_dir().join(format!("artemis-startup-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let path = dir.join("settings.json");
    fs::write(&path, r#"{"settings":{}}"#).unwrap();
    let mut settings = Settings::load(&dir).unwrap();
    assert!(settings.global.animate_stream_startup);
    for enabled in [false, true] {
        settings.global.animate_stream_startup = enabled;
        settings.save(&dir).unwrap();
        let saved: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(saved["settings"][KEY], enabled);
        settings = Settings::load(&dir).unwrap();
        assert_eq!(settings.global.animate_stream_startup, enabled);
        assert!(settings.snapshot().to_json().get(KEY).is_none());
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn switch_phase_lock_defaults_off_and_round_trips_outside_profiles() {
    let dir = std::env::temp_dir().join(format!("artemis-phase-lock-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join("settings.json"), r#"{"settings":{}}"#).unwrap();
    let mut settings = Settings::load(&dir).unwrap();
    assert!(!settings.global.rubylight_phase_lock);
    for enabled in [true, false] {
        settings.global.rubylight_phase_lock = enabled;
        settings.save(&dir).unwrap();
        settings = Settings::load(&dir).unwrap();
        assert_eq!(settings.global.rubylight_phase_lock, enabled);
        assert!(settings
            .snapshot()
            .to_json()
            .get("rust_rubylight_phase_lock")
            .is_none());
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn saved_render_trace_choice_from_older_builds_is_ignored() {
    let saved: GlobalSettings =
        serde_json::from_value(json!({"render_trace": true, "record_diag_logs": true})).unwrap();
    assert!(saved.record_diag_logs);
    assert!(serde_json::to_value(saved)
        .unwrap()
        .get("render_trace")
        .is_none());
}

#[test]
fn tailscale_always_saves_direct_for_older_clients() {
    let dir = std::env::temp_dir().join(format!("artemis-ts-direct-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let path = dir.join("settings.json");
    for old in [json!({}), json!({"tailscale_direct_connections": false})] {
        fs::write(&path, json!({"settings": old}).to_string()).unwrap();
        let settings = Settings::load(&dir).unwrap();
        settings.save(&dir).unwrap();
        let saved: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(saved["settings"]["tailscale_direct_connections"], true);
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn tailscale_has_a_distinct_switch_name_and_preserves_custom_names() {
    let mut settings = GlobalSettings::default();
    assert_eq!(settings.tailscale_hostname, "arianx-rust");
    for old in ["", "  ", "artemis-switch"] {
        settings.tailscale_hostname = old.into();
        settings.normalize();
        assert_eq!(settings.tailscale_hostname, "arianx-rust");
    }
    settings.tailscale_hostname = "family-switch".into();
    settings.normalize();
    assert_eq!(settings.tailscale_hostname, "family-switch");
}

#[test]
fn soup_is_global_and_off_for_legacy_profiles() {
    let dir = std::env::temp_dir().join(format!("artemis-soup-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let mut settings = Settings::load(&dir).unwrap();
    settings.stream = Profile::from_json(json!({"name":"Soup","soup":true})).unwrap();
    assert!(!settings.global.jitter_buffer);
    assert!(settings.stream.to_json().get("soup").is_none());
    fs::write(
        dir.join("settings.json"),
        r#"{"settings":{"rust_soup":true,"spike_buffer":false}}"#,
    )
    .unwrap();
    let mut settings = Settings::load(&dir).unwrap();
    assert!(
        settings.global.jitter_buffer
            && settings.global.gradual_release
            && settings.global.preallocate_frames
    );
    assert!(!settings.global.spike_buffer);
    settings.global.jitter_buffer = false;
    settings.save(&dir).unwrap();
    assert!(!fs::read_to_string(dir.join("settings.json"))
        .unwrap()
        .contains("rust_soup"));
    let g = Settings::load(&dir).unwrap().global;
    assert!(!g.jitter_buffer && !g.spike_buffer && g.gradual_release && g.preallocate_frames);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn device_polling_rate_survives_reload_and_defaults_for_existing_users() {
    let dir = std::env::temp_dir().join(format!("artemis-hid-rate-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join("settings.json"), r#"{"settings":{}}"#).unwrap();
    let mut settings = Settings::load(&dir).unwrap();
    assert_eq!(settings.global.input_poll_hz, 250);
    for invalid in [json!(-1), json!(123), json!(100000), json!("bad")] {
        let data = json!({"settings":{"rust_input_poll_hz":invalid}});
        fs::write(dir.join("settings.json"), data.to_string()).unwrap();
        assert_eq!(Settings::load(&dir).unwrap().global.input_poll_hz, 250);
    }
    for rate in INPUT_RATES {
        settings.global.input_poll_hz = rate;
        settings.save(&dir).unwrap();
        assert_eq!(Settings::load(&dir).unwrap().global.input_poll_hz, rate);
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn device_theme_defaults_to_aria_dark_and_preserves_foreign_settings() {
    let dir = std::env::temp_dir().join(format!("artemis-device-theme-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    assert_eq!(Settings::load(&dir).unwrap().global.theme, Theme::AriaDark);
    let path = dir.join("settings.json");
    let mut old = json!({
        "settings": {"theme": {"variant": 3}, "app_locale":"de", "frames_queue_size":8},
        "hosts": [{"address":"pc.local","name":"Desk"}]
    });
    for value in [
        None,
        Some(json!("future")),
        Some(json!(42)),
        Some(Value::Null),
    ] {
        if let Some(value) = value {
            old["settings"]["rust_theme"] = value;
        }
        fs::write(&path, old.to_string()).unwrap();
        assert_eq!(Settings::load(&dir).unwrap().global.theme, Theme::AriaDark);
    }
    let mut settings = Settings::load(&dir).unwrap();
    let profile = settings.snapshot();
    settings.global.theme = Theme::BorealisGrey;
    assert_eq!(settings.snapshot(), profile);
    settings.save(&dir).unwrap();
    let saved: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(saved["settings"]["rust_theme"], "borealis_grey");
    assert_eq!(saved["settings"]["theme"], old["settings"]["theme"]);
    assert_eq!(saved["hosts"], old["hosts"]);
    let reopened = Settings::load(&dir).unwrap();
    assert_eq!(reopened.global.theme, Theme::BorealisGrey);
    assert_eq!(reopened.global.app_locale, "de");
    assert_eq!(reopened.stream.frames_queue_size, 8);
    let mut profiles = ProfileStore::default();
    profiles.create("Living room", Some(&reopened.snapshot()));
    let export = dir.join("profile.json");
    profiles.export_json(&export).unwrap();
    assert!(!fs::read_to_string(export).unwrap().contains("rust_theme"));
    for (name, theme) in [
        ("aria_dark", Theme::AriaDark),
        ("aria_light", Theme::AriaLight),
        ("pink", Theme::Pink),
        ("borealis_grey", Theme::BorealisGrey),
        ("switch_dark", Theme::SwitchDark),
    ] {
        old["settings"]["rust_theme"] = json!(name);
        fs::write(&path, old.to_string()).unwrap();
        let explicit = Settings::load(&dir).unwrap();
        assert_eq!(explicit.global.theme, theme);
        explicit.save(&dir).unwrap();
        let saved: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(saved["settings"]["rust_theme"], name);
        assert_eq!(saved["settings"]["theme"], old["settings"]["theme"]);
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn global_and_host_settings_stay_independent() {
    let mut s = Settings::default();
    s.stream.keyboard_type = 2;
    let mut store = ProfileStore::default();
    store.add_missing_defaults();
    let active = store.active().unwrap().id.clone();
    let global = s.effective_profile(&store, "pc");
    assert_eq!(global.video_codec, VideoCodec::H265);
    store.select_for_host("pc", &active);
    let mut p = s.effective_profile(&store, "pc");
    assert_eq!(p.video_codec, VideoCodec::H264);
    assert_eq!(p.keyboard_type, 2);
    p.keyboard_type_override = true;
    p.keyboard_type = 1;
    p.volume = 10;
    p.mapping_layout_title = "missing".into();
    store.update(p);
    let p = s.effective_profile(&store, "pc");
    assert_eq!(p.mapping_layout_title, s.builtin_layout_titles[0]);
    assert_eq!((p.keyboard_type, p.volume), (1, 10));
    assert_eq!(s.snapshot(), global);
}

#[test]
fn imported_controller_mapping_survives_a_locale_change() {
    let mut s = Settings::default();
    s.global.current_mapping_layout = 1;
    let mut store = ProfileStore::default();
    let title = "Xbox (défaut)";
    store
        .import(
            json!({
                "profiles": [{"id":"fr","name":"Salon","mapping_layout_title":title}],
                "host_profile":{"pc":"fr"}
            }),
            false,
        )
        .unwrap();
    assert_eq!(
        s.effective_profile(&store, "pc").mapping_layout_title,
        s.builtin_layout_titles[0]
    );
    assert_eq!(store.get("fr").unwrap().mapping_layout_title, title);
    assert_eq!(s.global.current_mapping_layout, 1);

    // An exact user layout match takes precedence over a foreign title alias.
    s.mapping_layouts.push(MappingLayout {
        title: title.into(),
        mapping: Default::default(),
    });
    assert_eq!(
        s.effective_profile(&store, "pc").mapping_layout_title,
        title
    );
}

#[test]
fn global_nonpreset_stream_values_survive_sidecars_and_unrelated_edits() {
    let dir = std::env::temp_dir().join(format!("artemis-global-range-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let path = dir.join("settings.json");
    fs::write(
        &path,
        json!({"settings": {
            "resolution":900, "frames_queue_size":8,
            "keyboard_fingers":-1, "volume_amplification":true, "stream_volume":218
        }})
        .to_string(),
    )
    .unwrap();
    fs::write(
        dir.join("artemis_advanced_stream.json"),
        r#"{"packet_size":1024,"adaptive_socket_buffer":true}"#,
    )
    .unwrap();
    let mut s = Settings::load(&dir).unwrap();
    assert_eq!(
        (s.stream.resolution_height, s.stream.frames_queue_size),
        (900, 8)
    );
    assert_eq!(s.stream.packet_size, 1024);
    assert!(!s.stream.adaptive_socket_buffer);
    s.stream.adaptive_socket_buffer = true;
    let mut profiles = ProfileStore::default();
    profiles.import(json!({
        "profiles":[{"id":"named","name":"Named","resolution_height":900,"frames_queue_size":8}],
        "host_profile":{"bound":"named"}
    }),false).unwrap();
    let p = s.effective_profile(&profiles, "unbound");
    assert_eq!(p.dimensions(1280, 720), (1600, 900));
    assert_eq!(
        (p.frames_queue_size, p.keyboard_fingers, p.volume),
        (8, -1, 218)
    );
    for named in [s.snapshot(), s.effective_profile(&profiles, "bound")] {
        assert_eq!((named.resolution_height, named.frames_queue_size), (720, 5));
    }
    s.stream.aspect_ratio = AspectRatio::Standard;
    s.save(&dir).unwrap();
    let saved: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(saved["settings"]["resolution"], 900);
    assert_eq!(saved["settings"]["frames_queue_size"], 8);
    let reopened = Settings::load(&dir).unwrap();
    let p = reopened.effective_profile(&profiles, "unbound");
    assert!(p.adaptive_socket_buffer);
    assert_eq!(p.dimensions(1920, 1080), (1200, 900));
    assert_eq!(
        (p.frames_queue_size, p.keyboard_fingers, p.volume),
        (8, -1, 218)
    );
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn global_stream_limits_match_switch_decoder_and_playback_bounds() {
    let mut s = Settings::default();
    for (height, queue, expected) in [
        (-1, 0, (1280, 720, 1)),
        (901, 8, (1602, 902, 8)),
        (2304, 16, (4096, 2304, 16)),
        (2305, 17, (2560, 1440, 16)),
        (i32::MAX, i32::MAX, (2560, 1440, 16)),
    ] {
        s.stream.resolution_height = height;
        s.stream.frames_queue_size = queue;
        let p = s.effective_profile(&ProfileStore::default(), "");
        let (w, h) = p.dimensions(1280, 720);
        assert_eq!((w, h, p.frames_queue_size), expected);
    }
}

#[test]
fn migration_preserves_data_and_uses_native_units() {
    let dir = std::env::temp_dir().join(format!("artemis-globals-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let path = dir.join("settings.json");
    let doc = json!({"hosts":[{"hostname":"pc","favorites":[{"name":"Desktop","id":3}]}],
        "mapping_layouts":[{"title":"Custom","mapping":{"2":"3"}}],"root_feature":true,
        "settings":{"resolution":1080,"aspect_ratio":1,"video_codec":2,"bitrate":5000,"audio_backend":0,
        "swap_ui_keys":true,"swap_ui_ab":false,"host_device_os":1,"stream_volume":77,"enable_upscaling":true,
        "remote_access_provider":3,"tailscale_control_port":-1,"app_locale":"fr","rcas_strength":37,
        "deadzone_stick_left":15,"rumble_force":80,"enable_hdr":true,"current_mapping_layout":2,"legacy_feature":"on"}});
    fs::write(&path, doc.to_string()).unwrap();
    fs::write(
        dir.join("artemis_stream.json"),
        r#"{"width":720,"height":1280,"custom_resolution_enabled":true}"#,
    )
    .unwrap();
    let mut s = Settings::load(&dir).unwrap();
    let p = s.snapshot();
    assert_eq!(p.mapping_layout_title, "Custom");
    assert_eq!(p.dimensions(1280, 720), (720, 1280));
    assert_eq!(p.aspect_ratio, AspectRatio::Standard);
    assert_eq!(p.audio_backend, AudioBackend::Audren);
    assert_eq!(
        (
            p.resolution_height,
            p.bitrate_kbps,
            p.volume,
            p.upscaling_mode
        ),
        (1080, 5000, 77, 2)
    );
    assert_eq!(
        (p.rcas_strength, p.rumble_force, p.deadzone_left),
        (0.37, 0.8, 0.15)
    );
    assert!(p.swap_ui_xy && !p.swap_ui_ab && p.request_hdr);
    assert_eq!(s.global.host_device_os, HostDeviceOs::MacOs);
    assert_eq!(s.global.remote_access_provider, 0);
    assert_eq!(s.global.tailscale_control_port, 1);
    s.host_resolutions
        .insert("pc".into(), CustomResolution::default());
    s.stream.keyboard_fingers = -1;
    s.stream.scale_mode = ScaleMode::Stretch;
    s.stream.remember_zoom_pan = true;
    s.zoom_pan = ZoomPan {
        zoom: 2.,
        pan_x: 0.9,
        pan_y: -0.65,
    };
    s.pointer.sensitivity_x = 10.;
    s.shortcuts
        .push(json!({"id":"custom","name":"Print","keys":["CTRL","P"]}));
    s.stream.pointer_mode = PointerMode::AbsoluteSwapped;
    s.stream.force_full_range_video = true;
    s.stream.packet_size = 1;
    s.stream.playstation_controller = true;
    s.stream.forward_motion = false;
    s.stream.console_motion_fallback = true;
    let p = s.snapshot();
    s.save(&dir).unwrap();
    let saved: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    for key in ["hosts", "mapping_layouts", "root_feature"] {
        assert_eq!(saved[key], doc[key]);
    }
    assert_eq!(saved["settings"]["legacy_feature"], "on");
    assert_eq!(saved["settings"]["rcas_strength"], 37);
    assert_eq!(saved["settings"]["video_codec"], 2);
    assert!(saved["settings"].get("fsr_preset").is_none());
    let restored = Settings::load(&dir).unwrap();
    assert_eq!(restored.snapshot(), p);
    assert!(restored.stream.playstation_controller);
    assert_eq!(p.keyboard_fingers, 0);
    assert_eq!(restored.stream.keyboard_fingers, -1);
    assert_eq!(
        restored
            .effective_profile(&ProfileStore::default(), "")
            .keyboard_fingers,
        -1
    );
    assert_eq!(restored.pointer.sensitivity_x, 5.);
    assert_eq!(restored.shortcuts, s.shortcuts);
    assert_eq!(
        restored.zoom_pan,
        ZoomPan {
            zoom: 2.,
            pan_x: 0.5,
            pan_y: -0.5
        }
    );
    let mut changed = restored.clone();
    changed.stream.remember_zoom_pan = false;
    changed.save(&dir).unwrap();
    assert_eq!(Settings::load(&dir).unwrap().zoom_pan, ZoomPan::default());
    assert!(!restored.custom_resolution("pc").custom_resolution_enabled);
    assert!(
        restored
            .custom_resolution("other")
            .custom_resolution_enabled
    );
    fs::remove_file(path).unwrap();
    for file in [
        "artemis_stream.json",
        "artemis_motion.json",
        "artemis_input.json",
        "artemis_zoom_pan.json",
        "artemis_video_scale.json",
        "artemis_advanced_stream.json",
    ] {
        fs::remove_file(dir.join(file)).unwrap();
    }
    fs::remove_dir(dir).unwrap();
}

#[test]
fn exporting_a_settings_snapshot_never_includes_remote_access_credentials() {
    let mut s = Settings::default();
    s.global.netbird_setup_key = "placeholder-private-value".into();
    s.global.wireguard_config_path = "placeholder-private-file.conf".into();
    s.global.tailscale_auth_key_path = "placeholder-private-file.txt".into();
    let mut store = ProfileStore::default();
    store.create("shared", Some(&s.snapshot()));
    let dir = std::env::temp_dir().join(format!("artemis-exports-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    store.save(&dir).unwrap();
    let path = dir.join("profile.json");
    let text = fs::read_to_string(&path).unwrap();
    assert!(!text.contains("placeholder-private"));
    assert!(!text.contains("netbird"));
    fs::remove_file(path).unwrap();
    fs::remove_dir(dir).unwrap();
}

#[test]
fn newer_profiles_are_rejected_before_mutation() {
    let mut store = ProfileStore::default();
    let before = store.clone();
    assert!(store
        .import(
            json!({"schema_version":15,"profiles":[{"id":"p","future_option":true}]}),
            false
        )
        .is_err());
    assert_eq!(store, before);
}

#[test]
fn fresh_global_uses_balanced_and_explicit_pacing_survives_reload() {
    let dir = std::env::temp_dir().join(format!("artemis-pacing-{}", std::process::id()));
    let mut s = Settings::load(&dir).unwrap();
    assert_eq!(s.stream.pacing_preset(), PacingPreset::Balanced);
    for mode in [
        PacingPreset::Balanced,
        PacingPreset::Extreme,
        PacingPreset::LowLatency,
        PacingPreset::Smooth,
    ] {
        s.stream.set_pacing_preset(mode);
        s.save(&dir).unwrap();
        s = Settings::load(&dir).unwrap();
        assert_eq!(s.stream.pacing_preset(), mode);
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn performance_tab_starts_visible_and_respects_a_saved_choice() {
    let dir = std::env::temp_dir().join(format!("artemis-performance-{}", std::process::id()));
    let mut s = Settings::load(&dir).unwrap();
    assert!(s.global.show_performance_tab);
    assert!(!s.show_fps && !s.detailed_stats);
    s.global.show_performance_tab = false;
    s.save(&dir).unwrap();
    assert!(!Settings::load(&dir).unwrap().global.show_performance_tab);

    // Files from before the option existed get the new default.
    let path = dir.join("settings.json");
    let mut doc: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let old = doc["settings"]
        .as_object_mut()
        .unwrap()
        .remove("show_performance_tab");
    assert_eq!(old, Some(json!(false)));
    fs::write(&path, serde_json::to_vec(&doc).unwrap()).unwrap();
    assert!(Settings::load(&dir).unwrap().global.show_performance_tab);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn pan_steps_do_not_drift_and_stop_at_the_crop() {
    let start = ZoomPan {
        zoom: 4.,
        ..Default::default()
    };
    for vertical in [false, true] {
        let pan = |z: ZoomPan| if vertical { z.pan_y } else { z.pan_x };
        let other = |z: ZoomPan| if vertical { z.pan_x } else { z.pan_y };
        let fine = (0..10).fold(start, |z, _| z.nudge_pan(vertical, 1));
        assert_eq!(fine, start.nudge_pan(vertical, 10));
        assert_eq!(pan(fine), 0.1);
        let home = (0..10).fold(fine, |z, _| z.nudge_pan(vertical, -1));
        assert_eq!(home, start);
        for (step, limit) in [(10, 0.75), (-10, -0.75)] {
            let end = (0..30).fold(start, |z, _| z.nudge_pan(vertical, step));
            assert_eq!((pan(end), other(end)), (limit, 0.));
        }
        // The value is limited to 1.00 even before the crop applies.
        assert_eq!(pan(start.with_pan(vertical, 9.)), 0.75);
    }
    // A pinch leaves arbitrary fractions. The first step rounds them.
    let pinched = ZoomPan {
        pan_x: 0.12345,
        ..start
    };
    assert_eq!(pinched.nudge_pan(false, 1).pan_x, 0.13);
    // Nothing to pan at 1x, and no "-0.00".
    let still = ZoomPan::default().nudge_pan(false, -10);
    assert_eq!((still.pan_limit(), start.pan_limit()), (0., 0.75));
    assert_eq!(format!("{:.2}", still.pan_x), "0.00");
    assert_eq!(format!("{:.2}", start.with_pan(true, -0.004).pan_y), "0.00");
}

#[test]
fn vsync_aligned_pacing_defaults_on_and_patches_only_its_own_key() {
    const KEY: &str = "rust_vsync_aligned_pacing";
    let default = GlobalSettings::DEFAULT_VSYNC_ALIGNED_PACING;
    assert!(default);
    assert_eq!(Settings::default().global.vsync_aligned_pacing, default);
    let dir = std::env::temp_dir().join(format!("artemis-vsync-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let path = dir.join("settings.json");
    // An older file has no key. An unknown one has to survive.
    let older = json!({"settings": {"low_latency_frame_pacing": true, "future": 7}});
    fs::write(&path, older.to_string()).unwrap();
    let mut settings = Settings::load(&dir).unwrap();
    assert_eq!(settings.global.vsync_aligned_pacing, default);
    settings.save(&dir).unwrap();
    // A pending edit in memory must not reach the file.
    settings.stream.bitrate_kbps += 1;
    for enabled in [false, true] {
        let mut expected: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        settings.save_vsync_aligned_pacing(&dir, enabled).unwrap();
        assert_eq!(settings.global.vsync_aligned_pacing, enabled);
        let saved: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        expected["settings"][KEY] = json!(enabled);
        assert_eq!(saved, expected);
        let loaded = Settings::load(&dir).unwrap();
        assert_eq!(loaded.global.vsync_aligned_pacing, enabled);
        assert!(loaded.snapshot().to_json().get(KEY).is_none());
        loaded.save(&dir).unwrap();
        assert_eq!(
            Settings::load(&dir).unwrap().global.vsync_aligned_pacing,
            enabled
        );
    }
    fs::remove_dir_all(dir).unwrap();
}
