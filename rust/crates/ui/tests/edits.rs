use artemis_locale::Catalog;
use artemis_settings::{HostDeviceOs, PointerMode, ProfileStore, Settings, ZoomPan};
use artemis_ui::{Edit::*, Field::*, *};

#[test]
fn confirm_updates_only_the_intended_profile_and_host() {
    let mut settings = Settings::default();
    settings.global.host_device_os = HostDeviceOs::MacOs;
    settings.stream.bitrate_kbps = 7000;
    settings.zoom_pan.zoom = 2.5;
    let original = settings.clone();
    let caps = Capabilities::default();
    let mut store = ProfileStore::default();
    let old = store.create("Unrelated", None);
    store.select_for_host("other", &old);
    let before = store.clone();
    let mut editor = ProfileEditor::create(&settings, caps);
    assert_eq!(editor.draft().bitrate_kbps, 7000);
    assert_eq!(
        editor.apply(ProfileName, Text("界".repeat(41))),
        Err(Error::Invalid)
    );
    editor.apply(ProfileName, Text("Couch".into())).unwrap();
    editor.apply(Hidden, Toggle(true)).unwrap();
    editor.apply(Fps, Select(2)).unwrap();
    editor.apply(Volume, Slide(0.559)).unwrap();
    editor.apply(KeyboardType, Select(3)).unwrap();
    editor.apply(KeyboardLocale, Select(5)).unwrap();
    editor.apply(MappingLayout, Select(1)).unwrap();
    editor.apply(DeadzoneLeft, Number(105)).unwrap();
    editor.apply(Pointer, Select(1)).unwrap();
    assert_eq!(editor.draft().pointer_mode, PointerMode::Multitouch);
    assert_eq!(
        editor.apply(GamingTrackpad, Toggle(true)),
        Err(Error::Hidden)
    );
    editor.apply(Pointer, Select(2)).unwrap();
    editor.apply(SwapDirectButtons, Toggle(true)).unwrap();
    assert!(!editor.draft().swap_mouse_keys);
    assert_eq!(editor.apply(SwapXy, Toggle(true)), Ok(Effect::None));
    editor.apply(RememberZoom, Toggle(false)).unwrap();
    assert_eq!(editor.apply(Confirm, Activate), Ok(Effect::Action(Confirm)));
    assert_eq!(store, before);
    let id = editor.confirm(&mut store, "host").unwrap();
    assert_eq!(store.selected_for_host("other"), before.get(&old));
    let p = store.selected_for_host("host").unwrap();
    assert!(p.hidden && p.swap_ui_xy && !p.swap_ui_ab);
    assert_eq!(p.name, "Couch");
    assert_eq!(
        (p.fps, p.client_refresh_rate_x100, p.volume),
        (60, 5994, 55)
    );
    assert_eq!(p.pointer_mode, PointerMode::AbsoluteSwapped);
    assert_eq!(p.deadzone_left, 1.);
    assert!(p.keyboard_type_override);
    assert_eq!((p.keyboard_type, p.keyboard_locale), (3, 5));
    assert_eq!(p.mapping_layout_title, settings.builtin_layout_titles[1]);
    let mut edit = ProfileEditor::edit(&settings, &store, &id, caps).unwrap();
    edit.apply(Fps, Select(5)).unwrap();
    edit.apply(KeyboardFingers, Select(3)).unwrap();
    assert_eq!(edit.confirm(&mut store, "").unwrap(), id);
    let p = store.selected_for_host("host").unwrap();
    assert_eq!((p.fps, p.client_refresh_rate_x100), (120, 11988));
    assert_eq!(p.keyboard_fingers, 0);
    assert_eq!(store.list().len(), 2);
    assert!(settings.global == original.global);
    assert_eq!(settings.stream, original.stream);
    assert_eq!(settings.zoom_pan, original.zoom_pan);
}

#[test]
fn cancel_or_deleted_draft_preserves_every_binding() {
    let settings = Settings::default();
    let mut store = ProfileStore::default();
    let id = store.create("A", None);
    let other = store.create("B", None);
    store.select_for_host("host", &other);
    let before = store.clone();
    let open = || ProfileEditor::edit(&settings, &store, &id, Capabilities::default()).unwrap();
    let mut editor = open();
    editor.apply(ProfileName, Text("Renamed".into())).unwrap();
    assert_eq!(editor.apply(Cancel, Activate), Ok(Effect::Action(Cancel)));
    drop(editor);
    assert_eq!(store, before);
    let stale = open();
    assert!(store.remove(&id));
    let before = store.clone();
    assert_eq!(
        stale.confirm(&mut store, "host"),
        Err(Error::MissingProfile)
    );
    assert_eq!(store, before);
}

#[test]
fn global_edits_never_change_saved_profiles() {
    let mut settings = Settings::default();
    let mut store = ProfileStore::default();
    ProfileEditor::create(&settings, Capabilities::default())
        .confirm(&mut store, "host")
        .unwrap();
    let before = store.clone();
    let mut video = SettingsPage::new(&mut settings, Page::General, Capabilities::default());
    assert_eq!(video.apply(Language, Select(7)), Ok(Effect::Restart));
    SettingsPage::new(&mut settings, Page::Video, Capabilities::default())
        .apply(Fps, Select(2))
        .unwrap();
    let mut video = SettingsPage::new(&mut settings, Page::Performance, Capabilities::default());
    assert!(!video.settings().global.jitter_buffer);
    video.apply(JitterBuffer, Toggle(true)).unwrap();
    assert!(video.settings().global.jitter_buffer);
    assert!(!video.settings().stream.adaptive_socket_buffer);
    video.apply(Encryption, Toggle(true)).unwrap();
    assert_eq!(video.apply(FsrPreset, Select(2)), Err(Error::Hidden));
    assert_eq!(video.apply(Volume, Slide(0.5)), Err(Error::Hidden));
    assert_eq!(
        video.apply(ProfileName, Text("x".into())),
        Err(Error::Hidden)
    );
    let mut video = SettingsPage::new(&mut settings, Page::Video, Capabilities::default());
    video.apply(LowLatency, Select(1)).unwrap();
    assert_eq!(video.settings().stream.fps, 60);
    assert_eq!(video.settings().stream.client_refresh_rate_x100, 0);
    assert_eq!(video.settings().global.app_locale, "ko");
    assert!(video.settings().global.stream_encryption);
    let mut controls = SettingsPage::new(&mut settings, Page::Controls, Capabilities::default());
    assert_eq!(
        controls.apply(SwapAb, Toggle(true)),
        Ok(Effect::SwapAb(true))
    );
    assert!(!controls.settings().stream.swap_ui_xy);
    controls.apply(HostOs, Select(1)).unwrap();
    controls.apply(KeyboardFingers, Select(3)).unwrap();
    assert_eq!(controls.settings().stream.keyboard_fingers, -1);
    assert_eq!(
        controls.settings().global.host_device_os,
        HostDeviceOs::MacOs
    );
    controls.apply(GamingTrackpad, Toggle(true)).unwrap();
    assert_eq!(
        controls.settings().stream.pointer_mode,
        PointerMode::GamingTrackpad
    );
    controls.apply(Pointer, Select(3)).unwrap();
    assert_eq!(
        controls.settings().stream.pointer_mode,
        PointerMode::Disabled
    );
    assert_eq!(
        controls.apply(SwapDirectButtons, Toggle(true)),
        Err(Error::Hidden)
    );
    assert_eq!(store, before);
    assert_eq!(
        settings.effective_profile(&store, "host").pacing_preset(),
        artemis_settings::PacingPreset::Balanced
    );
    assert_eq!(
        settings.effective_profile(&store, "other").pacing_preset(),
        artemis_settings::PacingPreset::LowLatency
    );
}

#[test]
fn localized_layouts_select_the_same_buttons_in_every_editor_language() {
    let mut settings = Settings::default();
    let caps = Capabilities::default();
    let mut store = ProfileStore::default();
    let id = store.create("TV", None);
    store.select_for_host("tv", &id);
    let mut profile = store.get(&id).unwrap().clone();
    for (code, _) in artemis_locale::APP_LOCALES {
        let catalog = Catalog::new(code, "ko").unwrap();
        let titles = catalog.builtin_layout_titles();
        for (i, title) in titles.iter().enumerate() {
            settings.global.current_mapping_layout = 1 - i as i32;
            profile.mapping_layout_title = title.clone();
            store.update(profile.clone());
            let mut editor = ProfileEditor::edit(&settings, &store, &id, caps).unwrap();
            assert_eq!(
                settings
                    .effective_profile(&store, "tv")
                    .mapping_layout_title,
                settings.builtin_layout_titles[i],
                "{code}"
            );
            let screen = editor.screen();
            let Control::Choice { selected, options } = &screen.row(MappingLayout).unwrap().control
            else {
                panic!("missing controller mappings");
            };
            assert_eq!(*selected, i, "{code}");
            assert_eq!(options[i].resolve(&catalog), title);
            editor.apply(SwapXy, Toggle(true)).unwrap();
            assert_eq!(editor.draft().mapping_layout_title, *title);
            editor.apply(MappingLayout, Select(1 - i)).unwrap();
            assert_eq!(
                editor.draft().mapping_layout_title,
                settings.builtin_layout_titles[1 - i]
            );
        }
    }
}

#[test]
fn gameplay_polling_defaults_to_250_and_accepts_all_rates() {
    let mut s = Settings::default();
    assert_eq!(s.global.input_poll_hz, 250);
    for (index, rate) in [125, 250, 500, 1000, 0].into_iter().enumerate() {
        SettingsPage::new(&mut s, Page::Controls, Capabilities::default())
            .apply(InputPolling, Select(index))
            .unwrap();
        assert_eq!(s.global.input_poll_hz, rate);
    }
}

#[test]
fn controller_conflicts_and_layout_actions_are_checked() {
    let mut s = Settings::default();
    let mut page = SettingsPage::new(&mut s, Page::Controls, Capabilities::default());
    page.apply(GuideSystem, Select(1)).unwrap();
    assert_eq!(
        page.apply(OverlaySystem, Select(1)),
        Err(Error::DuplicateSystemButton)
    );
    assert_eq!(page.settings().global.overlay_system_button, 0);
    page.apply(OverlaySystem, Select(2)).unwrap();
    assert_eq!(
        page.apply(GuideSystem, Select(2)),
        Err(Error::DuplicateSystemButton)
    );
    page.apply(GuideSystem, Select(0)).unwrap();
    page.apply(OverlaySystem, Select(0)).unwrap();
    page.apply(GuideButtons, Buttons(vec![])).unwrap();
    assert_eq!(
        page.apply(OverlayButtons, Buttons(vec![])),
        Err(Error::Invalid)
    );
    assert!(page.settings().global.overlay_buttons.is_none());
    assert_eq!(page.edit_layout(1), Err(Error::Disabled));
    assert_eq!(
        page.apply(MappingLayout, Select(2)),
        Ok(Effect::Action(MappingLayout))
    );
    let catalog = Catalog::new("ko", "").unwrap();
    assert_eq!(page.create_layout(&catalog), Ok(Effect::EditLayout(2)));
    assert_eq!(
        page.settings().mapping_layouts[0].title,
        catalog.get("settings/keys_mapping_new_title")
    );
    assert_eq!(page.settings().global.current_mapping_layout, 2);
    assert_eq!(page.edit_layout(2), Ok(Effect::EditLayout(2)));
}

#[test]
fn bitrate_threshold_and_slider_roundtrip() {
    for (raw, snapped) in [
        (0, 500),
        (749, 500),
        (750, 1000),
        (19749, 19500),
        (19750, 20000),
        (20000, 20000),
        (20499, 20000),
        (20500, 21000),
        (99999, 100000),
        (150000, 100000),
    ] {
        assert_eq!(bitrate_from_progress(bitrate_progress(raw)), snapped);
    }
    for n in 500..=100000 {
        let snap = bitrate_from_progress(bitrate_progress(n));
        assert_eq!(bitrate_from_progress(bitrate_progress(snap)), snap);
    }
}

#[test]
fn manual_upscaler_takes_precedence_over_a_saved_preset() {
    let s = Settings::default();
    let mut store = ProfileStore::default();
    for (index, mode, preset) in [(0, 0, 0), (1, 2, 2), (2, 3, 0), (3, 4, 0)] {
        let mut editor = ProfileEditor::create(&s, Capabilities::default());
        editor.apply(Upscaling, Select(1)).unwrap();
        editor.apply(FsrPreset, Select(2)).unwrap();
        editor.apply(Upscaling, Select(index)).unwrap();
        assert_eq!(editor.draft().fsr_preset, preset);
        editor.confirm(&mut store, "host").unwrap();
        let launch = s.effective_profile(&store, "host");
        assert_eq!(
            (
                launch.upscaling_mode,
                launch.fsr_preset,
                launch.rcas_strength
            ),
            (mode, preset, 0.35)
        );
    }
    assert_eq!(s.stream.fsr_preset, 0);
    assert_eq!(s.stream.upscaling_mode, 0);
}

#[test]
fn profile_only_fsr_and_manual_strength_rules() {
    let mut s = Settings::default();
    let mut e = ProfileEditor::create(&s, Capabilities::default());
    assert_eq!(e.apply(FsrPreset, Select(2)), Err(Error::Disabled));
    e.apply(Upscaling, Select(3)).unwrap();
    e.apply(FsrPreset, Select(2)).unwrap();
    assert_eq!(e.draft().upscaling_mode, 2);
    assert!(e.draft().rcas);
    assert_eq!(e.draft().rcas_strength, 0.35);
    e.apply(RcasStrength, Slide(0.3505)).unwrap();
    assert_eq!(e.draft().fsr_preset, 2);
    e.apply(RcasStrength, Slide(0.7)).unwrap();
    assert_eq!(e.draft().fsr_preset, 0);
    e.apply(FsrPreset, Select(1)).unwrap();
    e.apply(Rcas, Toggle(false)).unwrap();
    assert_eq!(e.draft().fsr_preset, 0);
    assert_eq!(e.apply(RcasStrength, Slide(0.6)), Err(Error::Hidden));
    e.apply(FsrPreset, Select(3)).unwrap();
    e.apply(Upscaling, Select(0)).unwrap();
    assert_eq!(e.draft().fsr_preset, 0);
    e.apply(Dithering, Toggle(true)).unwrap();
    e.apply(DitheringStrength, Slide(0.5)).unwrap();
    assert_eq!(e.draft().dithering_strength, 5.5);
    let mut page = SettingsPage::new(&mut s, Page::Video, Capabilities::default());
    assert_eq!(page.apply(Dithering, Toggle(true)), Err(Error::Disabled));
    page.apply(Upscaling, Select(1)).unwrap();
    page.apply(Dithering, Toggle(true)).unwrap();
    page.apply(DitheringStrength, Slide(0.5)).unwrap();
    assert_eq!(page.settings().stream.dithering_strength, 6.);
    page.apply(Upscaling, Select(0)).unwrap();
    assert_eq!(page.apply(DitheringStrength, Slide(1.)), Err(Error::Hidden));
}

#[test]
fn imported_global_resolution_and_queue_are_visible_without_expanding_named_presets() {
    let mut s = Settings::default();
    s.stream.resolution_height = 900;
    s.stream.frames_queue_size = 8;
    let caps = Capabilities::default();
    let c = Catalog::new("en-US", "en-US").unwrap();
    let mut editor = ProfileEditor::create(&s, caps);
    assert_eq!(editor.draft().resolution_height, 720);
    assert_eq!(editor.draft().frames_queue_size, 5);
    assert_eq!(editor.apply(QueueSize, Select(5)), Err(Error::Invalid));
    assert_eq!(editor.apply(Resolution, Select(7)), Err(Error::Invalid));

    for (field, label, index) in [(Resolution, "900p", 5), (QueueSize, "8", 5)] {
        let mut page = SettingsPage::new(
            &mut s,
            if field == Resolution {
                Page::Video
            } else {
                Page::Performance
            },
            caps,
        );
        let screen = page.screen();
        let row = screen.row(field).unwrap();
        assert_eq!(row.detail(&c).as_deref(), Some(label));
        assert!(matches!(row.control, Control::Choice { selected, .. } if selected == index));
        page.apply(field, Select(index)).unwrap();
    }
    let mut page = SettingsPage::new(&mut s, Page::Video, caps);
    page.apply(LowLatency, Select(1)).unwrap();
    assert_eq!(page.settings().stream.resolution_height, 900);
    assert_eq!(page.settings().stream.frames_queue_size, 8);
    let mut video = SettingsPage::new(&mut s, Page::Video, caps);
    video.apply(Resolution, Select(6)).unwrap();
    assert_eq!(video.apply(Resolution, Select(7)), Err(Error::Invalid));
    let mut page = SettingsPage::new(&mut s, Page::Performance, caps);
    page.apply(QueueSize, Select(4)).unwrap();
    assert_eq!(page.settings().stream.resolution_height, 1080);
    assert_eq!(page.settings().stream.frames_queue_size, 5);
    assert_eq!(page.apply(QueueSize, Select(5)), Err(Error::Invalid));
}

#[test]
fn changing_aspect_keeps_imported_height_consistent_with_save_and_launch() {
    use artemis_settings::AspectRatio::Standard;

    let dir = std::env::temp_dir().join(format!("aria-aspect-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let locale = Catalog::new("en-US", "en-US").unwrap();
    for (height, expected) in [
        (720, 720),
        (900, 900),
        (2304, 2304),
        (2305, 1440),
        (3072, 1440),
    ] {
        let mut settings = Settings::default();
        settings.stream.aspect_ratio = Standard;
        settings.stream.resolution_height = height;
        settings.stream.frames_queue_size = 8;
        let mut page = SettingsPage::new(&mut settings, Page::Video, Capabilities::default());
        page.apply(AspectRatio, Select(0)).unwrap();
        let edited = page.settings();
        let effective = edited.effective_profile(&ProfileStore::default(), "");
        assert_eq!(edited.stream.resolution_height, expected);
        assert_eq!(
            edited.stream.dimensions(1280, 720),
            effective.dimensions(1280, 720)
        );
        assert_eq!(edited.stream.frames_queue_size, 8);
        edited.save(&dir).unwrap();
        let mut restored = Settings::load(&dir).unwrap();
        assert_eq!(restored.stream.resolution_height, expected);
        let reopened = SettingsPage::new(&mut restored, Page::Video, Capabilities::default());
        let detail = |p: &SettingsPage<'_>| p.screen().row(Resolution).unwrap().detail(&locale);
        assert_eq!(detail(&page), detail(&reopened));
        page.apply(AspectRatio, Select(1)).unwrap();
        assert_eq!(page.settings().stream.resolution_height, expected);
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn aspect_edit_keeps_custom_and_native_dimensions() {
    for custom in [false, true] {
        let mut s = Settings::default();
        s.stream.aspect_ratio = artemis_settings::AspectRatio::Standard;
        s.stream.resolution_height = if custom { 3072 } else { -1 };
        s.stream.custom_resolution_enabled = custom;
        s.stream.custom_width = 1024;
        s.stream.custom_height = 768;
        let before = s.stream.dimensions(1280, 720);
        let mut page = SettingsPage::new(&mut s, Page::Video, Capabilities::default());
        page.apply(AspectRatio, Select(0)).unwrap();
        assert_eq!(page.settings().stream.dimensions(1280, 720), before);
    }
}

#[test]
fn packets_pan_and_invalid_inputs() {
    let mut s = Settings::default();
    let mut p = SettingsPage::new(&mut s, Page::Performance, Capabilities::default());
    assert_eq!(
        p.apply(PacketSize, Select(4)),
        Ok(Effect::PacketPrompt { current: 1392 })
    );
    assert_eq!(p.settings().stream.packet_size, 0);
    assert_eq!(
        p.apply(AdaptiveSocketBuffer, Toggle(true)),
        Err(Error::Disabled)
    );
    assert!(!p.settings().stream.adaptive_socket_buffer);
    let caps = Capabilities {
        external_nx: true,
        ..Default::default()
    };
    let mut p = SettingsPage::new(&mut s, Page::Performance, caps);
    p.apply(AdaptiveSocketBuffer, Toggle(true)).unwrap();
    assert!(p.settings().stream.adaptive_socket_buffer);
    p.apply(PacketSize, Number(1)).unwrap();
    assert_eq!(p.settings().stream.packet_size, 200);
    p.apply(PacketSize, Number(99999)).unwrap();
    assert_eq!(p.settings().stream.packet_size, 65535);
    p.apply(PacketSize, Select(2)).unwrap();
    assert_eq!(p.settings().stream.packet_size, 1346);
    p.apply(QueueSize, Select(4)).unwrap();
    assert_eq!(p.settings().stream.frames_queue_size, 5);
    assert_eq!(p.apply(PacketSize, Number(-2)), Err(Error::Invalid));
    let mut p = SettingsPage::new(&mut s, Page::Video, caps);
    p.apply(Zoom, Slide(1.)).unwrap();
    p.apply(PanX, Slide(1.)).unwrap();
    p.apply(PanY, Slide(0.)).unwrap();
    assert_eq!(
        p.settings().zoom_pan,
        ZoomPan {
            zoom: 4.,
            pan_x: 0.75,
            pan_y: -0.75
        }
    );
    p.apply(RememberZoom, Toggle(false)).unwrap();
    assert_eq!(p.settings().zoom_pan, ZoomPan::default());
    let original = p.settings().stream.clone();
    for (field, edit) in [
        (Fps, Select(5)),
        (Bitrate, Slide(f32::NAN)),
        (Resolution, Select(usize::MAX)),
        (Upscaling, Toggle(true)),
    ] {
        assert_eq!(p.apply(field, edit), Err(Error::Invalid));
    }
    assert_eq!(p.settings().stream, original);
}

#[test]
fn jitter_and_nx_socket_settings_are_independent_at_profile_selection() {
    let mut settings = Settings::default();
    let profiles = ProfileStore::default();
    let caps = Capabilities {
        external_nx: true,
        ..Default::default()
    };
    for sockets in [false, true] {
        for jitter in [true, false] {
            let mut video = SettingsPage::new(&mut settings, Page::Performance, caps);
            video.apply(AdaptiveSocketBuffer, Toggle(sockets)).unwrap();
            video.apply(JitterBuffer, Toggle(jitter)).unwrap();
            let profile = settings.effective_profile(&profiles, "pc");
            assert_eq!(settings.global.jitter_buffer, jitter);
            assert_eq!(profile.adaptive_socket_buffer, sockets);
        }
    }
}
