use artemis_locale::Catalog;
use artemis_settings::{ProfileStore, Settings};
use artemis_ui::{Field::*, *};
use std::collections::HashSet;

fn fields(screen: &Screen) -> Vec<Field> {
    screen.rows().map(|r| r.field).collect()
}

fn verify_labels(screen: &Screen) {
    let catalog = Catalog::new("en-US", "").unwrap();
    let check = |l: &Label| {
        if let Label::Key(key) = l {
            assert_ne!(*key, l.resolve(&catalog), "missing {key}")
        }
    };
    check(&screen.title);
    let mut ids = HashSet::new();
    for section in &screen.sections {
        if let Some(l) = &section.title {
            check(l)
        }
        for row in &section.rows {
            assert!(ids.insert(row.field), "duplicate {:?}", row.field);
            check(&row.title);
            row.help.iter().for_each(check);
            match &row.control {
                Control::Choice { selected, options } => {
                    assert!(*selected < options.len());
                    options.iter().for_each(check);
                }
                Control::Text { hint: Some(l), .. }
                | Control::Number { hint: Some(l), .. }
                | Control::Buttons { prompt: l, .. }
                | Control::Action(Some(l))
                | Control::ReadOnly(Some(l)) => check(l),
                Control::Slider { progress, .. } => assert!((0.0..=1.0).contains(progress)),
                _ => {}
            }
        }
    }
}

#[test]
fn each_visible_widget_dispatches_and_each_selector_rejects_out_of_range() {
    let caps = Capabilities {
        hdr: true,
        netbird: true,
        wireguard: Some(true),
        tailscale: true,
        ..Default::default()
    };
    let mut settings = Settings::default();
    settings.stream.upscaling_mode = 2;
    settings.stream.dithering = true;
    settings.stream.custom_resolution_enabled = true;
    settings.stream.resolution_height = -1;
    fn check(screen: Screen, mut apply: impl FnMut(Field, Edit) -> Result<Effect, Error>) {
        for r in screen.rows().filter(|r| r.enabled) {
            let edit = match &r.control {
                Control::Choice { selected, options } => {
                    assert_eq!(
                        apply(r.field, Edit::Select(options.len())),
                        Err(Error::Invalid)
                    );
                    Edit::Select(*selected)
                }
                Control::Toggle(v) => Edit::Toggle(*v),
                Control::Slider { progress, .. } => Edit::Slide(*progress),
                Control::Number { current, .. } => Edit::Number(*current),
                Control::Buttons { .. } => Edit::Buttons(vec![1, 2]),
                Control::Text { .. } => Edit::Text("sample".into()),
                Control::Action(_) => Edit::Activate,
                Control::ReadOnly(_) => panic!("focusable status"),
            };
            let result = apply(r.field, edit);
            assert!(result.is_ok(), "{:?}: {result:?}", r.field)
        }
    }
    let mut editor = ProfileEditor::create(&settings, caps);
    check(editor.screen(), |f, e| editor.apply(f, e));
    editor.apply(PacketSize, Edit::Number(750)).unwrap();
    let catalog = Catalog::new("en-US", "").unwrap();
    assert_eq!(
        editor
            .screen()
            .row(PacketSize)
            .unwrap()
            .detail(&catalog)
            .as_deref(),
        Some("750")
    );
    for p in Page::available(caps) {
        for provider in [0, 1, 2, 4] {
            let mut s = settings.clone();
            s.global.remote_access_provider = provider;
            let mut page = SettingsPage::new(&mut s, p, caps);
            check(page.screen(), |f, e| page.apply(f, e));
        }
    }
}

// Order in settings.xml followed by artemis_settings.xml. The native-scale,
// custom-size, HDR and dithering-strength rows start hidden on Switch.
#[test]
fn global_tabs_match_switch_defaults() {
    let mut s = Settings::default();
    let caps = Capabilities::default();
    assert_eq!(
        Page::available(caps).collect::<Vec<_>>(),
        [
            Page::Video,
            Page::Controls,
            Page::Performance,
            Page::General,
            Page::Developer
        ]
    );
    let mut page = |p| SettingsPage::new(&mut s, p, caps).screen();
    let video = page(Page::Video);
    assert_eq!(
        fields(&video),
        [
            Fps,
            Resolution,
            AspectRatio,
            Codec,
            DecoderThreads,
            Hardware,
            Bitrate,
            RecommendedBitrate,
            FullRange,
            Dithering,
            Upscaling,
            Rcas,
            CustomResolution,
            Scale,
            Zoom,
            PanX,
            PanY,
            RememberZoom,
            ResetZoom,
            Notes
        ]
    );
    assert!(!video.row(Hardware).unwrap().enabled);
    assert!(!video.row(Dithering).unwrap().enabled);
    assert_eq!(
        fields(&page(Page::Performance)),
        [
            PerformanceProfile,
            ShowFps,
            ShowPerformance,
            LowLatency,
            #[cfg(feature = "switch-display-clock")]
            VsyncAlignedPacing,
            QueueSize,
            JitterBuffer,
            SpikeBuffer,
            GradualRelease,
            PreallocateFrames,
            PreventPacketLoss,
            PacketSize,
            AdaptiveSocketBuffer,
            Encryption,
            RubylightPhaseHelp,
            RubylightPhaseLock,
            TripleBuffering,
            EarlyImageAcquisition,
            DisplayQueueRecoveryHelp,
            AutoDisplayQueueRecovery
        ]
    );
    assert_eq!(
        fields(&page(Page::General)),
        [
            Language,
            Theme,
            AudioBackend,
            PlayAudio,
            AudioConfiguration,
            Amplification,
            Sops,
            TerminateApp,
            PairingName,
            ShowWebConfig,
            ShowDeveloperOptions
        ]
    );
    let controls = page(Page::Controls);
    assert_eq!(
        fields(&controls),
        [
            HostOs,
            SwapAb,
            SwapXy,
            InputPolling,
            RawUsbMouse,
            MappingLayout,
            DeadzoneLeft,
            DeadzoneRight,
            Rumble,
            SwapStick,
            GuideButtons,
            GuideSystem,
            OverlayHold,
            OverlayButtons,
            OverlaySystem,
            DisableSwipe,
            MouseHold,
            MouseButtons,
            KeyboardType,
            KeyboardLocale,
            KeyboardFingers,
            Pointer,
            GamingTrackpad,
            SwapMouseKeys,
            SwapScroll,
            SwapMouseSticks,
            MouseSpeed,
            MouseWheelSpeed,
            ControllerType,
            ForwardMotion,
            ConsoleFallback
        ]
    );
    let developer = page(Page::Developer);
    assert_eq!(
        fields(&developer),
        [
            DebugView,
            DebugCorner,
            #[cfg(feature = "switch-stream-startup")]
            AnimateStreamStartup,
            #[cfg(feature = "switch-usb-probe")]
            UsbProbe,
            RecordLogs,
            UploadLogs,
            ClearLogs
        ]
    );
    for screen in [&video, &controls, &developer] {
        verify_labels(screen)
    }
}

#[test]
fn profile_dialog_order_and_only_profile_controls() {
    let s = Settings::default();
    let mut editor = ProfileEditor::create(&s, Capabilities::default());
    let screen = editor.screen();
    assert_eq!(
        fields(&screen),
        [
            ProfileName,
            Hidden,
            Fps,
            Resolution,
            AspectRatio,
            CustomResolution,
            Hardware,
            Codec,
            DecoderThreads,
            Bitrate,
            RecommendedBitrate,
            FullRange,
            Dithering,
            Upscaling,
            FsrPreset,
            Rcas,
            Scale,
            RememberZoom,
            ControllerType,
            ForwardMotion,
            ConsoleFallback,
            PlayAudio,
            AudioConfiguration,
            AudioBackend,
            Amplification,
            Volume,
            Sops,
            TerminateApp,
            LowLatency,
            QueueSize,
            PreventPacketLoss,
            PacketSize,
            AdaptiveSocketBuffer,
            MappingLayout,
            SwapAb,
            SwapXy,
            DeadzoneLeft,
            DeadzoneRight,
            Rumble,
            SwapStick,
            KeyboardType,
            KeyboardLocale,
            KeyboardFingers,
            Pointer,
            GamingTrackpad,
            SwapMouseKeys,
            SwapScroll,
            SwapMouseSticks,
            MouseSpeed,
            MouseWheelSpeed,
            Confirm,
            Cancel
        ]
    );
    assert!(!screen.row(AudioBackend).unwrap().enabled);
    assert!(!screen.row(FsrPreset).unwrap().enabled);
    for field in [
        Language,
        Theme,
        HostOs,
        Encryption,
        RubylightPhaseLock,
        TripleBuffering,
        EarlyImageAcquisition,
        AutoDisplayQueueRecovery,
        VsyncAlignedPacing,
        JitterBuffer,
        SpikeBuffer,
        GradualRelease,
        PreallocateFrames,
        Zoom,
        DebugView,
        #[cfg(feature = "switch-stream-startup")]
        AnimateStreamStartup,
        Provider,
        OverlayButtons,
    ] {
        assert_eq!(editor.apply(field, Edit::Toggle(true)), Err(Error::Hidden));
    }
    verify_labels(&screen);
    let mut store = ProfileStore::default();
    let id = editor.confirm(&mut store, "").unwrap();
    assert_eq!(store.get(&id).unwrap().name, "Profile");
    verify_labels(
        &ProfileEditor::edit(&s, &store, &id, Capabilities::default())
            .unwrap()
            .screen(),
    );
}

#[cfg(feature = "switch-stream-startup")]
#[test]
fn startup_animation_is_a_switch_developer_option() {
    let mut settings = Settings::default();
    let mut developer = SettingsPage::new(&mut settings, Page::Developer, Capabilities::default());
    assert_eq!(
        developer
            .screen()
            .row(AnimateStreamStartup)
            .unwrap()
            .control,
        Control::Toggle(true)
    );
    developer
        .apply(AnimateStreamStartup, Edit::Toggle(false))
        .unwrap();
    assert!(!developer.settings().global.animate_stream_startup);
    let mut desktop = SettingsPage::new(
        &mut settings,
        Page::Developer,
        Capabilities {
            desktop: true,
            ..Default::default()
        },
    );
    assert_eq!(
        desktop.apply(AnimateStreamStartup, Edit::Toggle(true)),
        Err(Error::Hidden)
    );
    assert!(!desktop.settings().global.animate_stream_startup);
}

#[test]
fn auto_display_queue_recovery_is_an_independent_switch_opt_out() {
    let mut settings = Settings::default();
    let mut page = SettingsPage::new(&mut settings, Page::Performance, Capabilities::default());
    let screen = page.screen();
    assert_eq!(
        screen.row(AutoDisplayQueueRecovery).unwrap().control,
        Control::Toggle(true)
    );
    assert!(!screen.row(DisplayQueueRecoveryHelp).unwrap().enabled);
    assert_eq!(
        screen.row(EarlyImageAcquisition).unwrap().control,
        Control::Toggle(true)
    );
    page.apply(EarlyImageAcquisition, Edit::Toggle(false))
        .unwrap();
    assert!(page.settings().global.auto_display_queue_recovery);
    page.apply(AutoDisplayQueueRecovery, Edit::Toggle(false))
        .unwrap();
    assert!(!page.settings().global.disable_triple_buffer);
    assert!(!page.settings().global.rubylight_phase_lock);
    page.apply(TripleBuffering, Edit::Toggle(false)).unwrap();
    page.apply(RubylightPhaseLock, Edit::Toggle(true)).unwrap();
    page.apply(PerformanceProfile, Edit::Select(1)).unwrap();
    assert_eq!(
        page.screen().row(AutoDisplayQueueRecovery).unwrap().control,
        Control::Toggle(false)
    );
    let mut desktop = SettingsPage::new(
        &mut settings,
        Page::Performance,
        Capabilities {
            desktop: true,
            ..Default::default()
        },
    );
    assert!(desktop.screen().row(DisplayQueueRecoveryHelp).is_none());
    assert!(!desktop.settings().global.early_image_acquisition);
    assert_eq!(
        desktop.apply(EarlyImageAcquisition, Edit::Toggle(true)),
        Err(Error::Hidden)
    );
    assert_eq!(
        desktop.apply(AutoDisplayQueueRecovery, Edit::Toggle(true)),
        Err(Error::Hidden)
    );
    assert!(!desktop.settings().global.auto_display_queue_recovery);
}

#[test]
fn phase_lock_is_a_switch_only_opt_in_independent_of_performance_profiles() {
    let mut settings = Settings::default();
    let mut page = SettingsPage::new(&mut settings, Page::Performance, Capabilities::default());
    let screen = page.screen();
    assert_eq!(
        screen.row(RubylightPhaseLock).unwrap().control,
        Control::Toggle(false)
    );
    assert!(!screen.row(RubylightPhaseHelp).unwrap().enabled);
    assert_eq!(
        screen.row(TripleBuffering).unwrap().control,
        Control::Toggle(true)
    );
    page.apply(TripleBuffering, Edit::Toggle(false)).unwrap();
    assert!(page.settings().global.disable_triple_buffer);
    page.apply(RubylightPhaseLock, Edit::Toggle(true)).unwrap();
    page.apply(PerformanceProfile, Edit::Select(1)).unwrap();
    assert!(page.settings().global.rubylight_phase_lock);
    let mut desktop = SettingsPage::new(
        &mut settings,
        Page::Performance,
        Capabilities {
            desktop: true,
            ..Default::default()
        },
    );
    assert!(desktop.screen().row(RubylightPhaseHelp).is_none());
    assert_eq!(
        desktop.apply(RubylightPhaseLock, Edit::Toggle(false)),
        Err(Error::Hidden)
    );
    assert!(desktop.settings().global.rubylight_phase_lock);
}

#[test]
fn developer_switches_are_opt_in() {
    let mut settings = Settings::default();
    let page = SettingsPage::new(&mut settings, Page::Developer, Capabilities::default());
    let screen = page.screen();
    assert!(screen.row(ShowWebConfig).is_none());
    for field in [DebugView, RecordLogs] {
        assert!(matches!(
            screen.row(field).unwrap().control,
            Control::Toggle(false)
        ));
    }
}

#[test]
fn optional_rows_rebuild_and_stale_edits_are_rejected() {
    let mut s = Settings::default();
    let caps = Capabilities {
        upscaling: false,
        console_motion: false,
        ..Default::default()
    };
    let mut page = SettingsPage::new(&mut s, Page::Video, caps);
    assert_eq!(page.apply(Upscaling, Edit::Select(1)), Err(Error::Hidden));
    assert_eq!(page.apply(NativeScale, Edit::Select(3)), Err(Error::Hidden));
    assert_eq!(
        page.apply(Hardware, Edit::Toggle(false)),
        Err(Error::Disabled)
    );
    assert_eq!(
        page.apply(CustomHeight, Edit::Number(1440)),
        Err(Error::Hidden)
    );
    page.apply(Resolution, Edit::Select(0)).unwrap();
    page.apply(NativeScale, Edit::Select(3)).unwrap();
    assert!(page.screen().row(LagWarning).is_some());
    page.apply(Resolution, Edit::Select(5)).unwrap();
    assert!(page.screen().row(LagWarning).is_none());
    page.apply(Resolution, Edit::Select(6)).unwrap();
    page.apply(CustomResolution, Edit::Toggle(true)).unwrap();
    page.apply(CustomWidth, Edit::Number(1)).unwrap();
    assert_eq!(page.settings().stream.custom_width, 640);
    verify_labels(&page.screen());
    page.apply(CustomResolution, Edit::Toggle(false)).unwrap();
    assert_eq!(
        page.apply(CustomWidth, Edit::Number(512)),
        Err(Error::Hidden)
    );
    let mut editor = ProfileEditor::create(&s, caps);
    assert_eq!(
        editor.apply(ConsoleFallback, Edit::Toggle(true)),
        Err(Error::Disabled)
    );
    editor.apply(CustomResolution, Edit::Toggle(true)).unwrap();
    editor.apply(CustomWidth, Edit::Number(1)).unwrap();
    editor.apply(CustomHeight, Edit::Number(99999)).unwrap();
    assert_eq!(
        (editor.draft().custom_width, editor.draft().custom_height),
        (1920, 7680)
    );
    assert!(editor.screen().row(LagWarning).is_some());
    verify_labels(&editor.screen());
}

#[test]
fn unsupported_filters_are_hidden_without_erasing_saved_profile_values() {
    let mut s = Settings::default();
    let mut store = ProfileStore::default();
    let mut original = s.snapshot();
    original.set_fsr_preset(2);
    original.dithering = true;
    let id = store.create("Filtered", Some(&original));
    let caps = Capabilities {
        upscaling: false,
        ..Default::default()
    };
    let mut editor = ProfileEditor::edit(&s, &store, &id, caps).unwrap();
    let global = SettingsPage::new(&mut s, Page::Video, caps).screen();
    let profile = editor.screen();
    for f in [
        Upscaling,
        Dithering,
        DitheringStrength,
        Rcas,
        RcasStrength,
        FsrPreset,
    ] {
        assert!(global.row(f).is_none(), "{f:?}");
        assert!(profile.row(f).is_none(), "{f:?}");
    }
    assert!(profile.row(Scale).is_some() && profile.row(RememberZoom).is_some());
    assert_eq!(editor.apply(FsrPreset, Edit::Select(0)), Err(Error::Hidden));
    editor.apply(Volume, Edit::Slide(0.5)).unwrap();
    editor.confirm(&mut store, "").unwrap();
    let saved = store.get(&id).unwrap();
    assert_eq!(saved.fsr_preset, 2);
    assert!(saved.dithering && saved.rcas);
    assert_eq!(saved.upscaling_mode, 2);
    assert_eq!(saved.rcas_strength, 0.35);
    assert_eq!(s.stream.fsr_preset, 0);
}

#[test]
fn custom_dimensions_refresh_warnings_for_profiles_and_global_settings() {
    let mut s = Settings::default();
    let mut profile = ProfileEditor::create(&s, Capabilities::default());
    let mut global = SettingsPage::new(&mut s, Page::Video, Capabilities::default());
    let edits = || {
        [
            (Resolution, Edit::Select(6), true),
            (CustomResolution, Edit::Toggle(true), false),
            (CustomWidth, Edit::Number(1080), false),
            (CustomHeight, Edit::Number(1440), true),
            (Resolution, Edit::Select(4), true),
            (CustomResolution, Edit::Toggle(false), false),
        ]
    };
    for (field, edit, warn) in edits() {
        profile.apply(field, edit).unwrap();
        assert_eq!(
            profile.screen().row(LagWarning).is_some(),
            warn,
            "profile {field:?}"
        );
    }
    for (field, edit, warn) in edits() {
        global.apply(field, edit).unwrap();
        assert_eq!(
            global.screen().row(LagWarning).is_some(),
            warn,
            "global {field:?}"
        );
    }
}

#[test]
fn mesh_state_hides_secrets_and_tracks_active_provider_separately() {
    let mut s = Settings::default();
    let caps = Capabilities {
        wireguard: Some(false),
        netbird: true,
        tailscale: true,
        ..Default::default()
    };
    assert_eq!(Page::available(caps).count(), 6);
    let mut page = SettingsPage::new(&mut s, Page::Mesh, caps);
    assert_eq!(fields(&page.screen()), [Status, Provider]);
    assert_eq!(
        page.apply(Provider, Edit::Select(1)),
        Ok(Effect::Connect(2))
    );
    page.apply(NetBirdKey, Edit::SetupKey("sentinel".into()))
        .unwrap();
    assert!(!format!("{:?}", page.screen()).contains("sentinel"));
    page.mesh.active_provider = Some(2);
    page.mesh.last_error = Some(Label::Literal("retry"));
    assert_eq!(
        fields(&page.screen()),
        [
            Status,
            ActiveVpn,
            Address,
            Peers,
            Ice,
            LastError,
            Connect,
            Provider,
            NetBirdServer,
            NetBirdKey,
            NetBirdDirect,
            PreferLan,
            AutoConnect,
            WireGuardBackend,
            NetBirdBackend,
            TailscaleBackend
        ]
    );
    verify_labels(&page.screen());
    assert_eq!(
        page.apply(NetBirdDirect, Edit::Toggle(true)),
        Ok(Effect::ReconnectNetBird)
    );
    assert_eq!(page.apply(Connect, Edit::Activate), Ok(Effect::Disconnect));
    assert_eq!(page.settings().global.remote_access_provider, 2);
    page.mesh = MeshStatus::default();
    assert_eq!(
        page.apply(Provider, Edit::Select(2)),
        Ok(Effect::Connect(4))
    );
    assert_eq!(page.settings().global.remote_access_provider, 4);
    assert_eq!(
        &fields(&page.screen())[..4],
        &[Status, Provider, TailscaleConnect, Connect]
    );
    page.mesh.active_provider = Some(4);
    assert!(page.screen().row(TailscaleConnect).is_none());
    assert!(page.screen().row(VpnRoute).is_some());
    page.mesh.active_provider = None;
    assert_eq!(
        page.apply(NetBirdKey, Edit::SetupKey("".into())),
        Err(Error::Hidden)
    );
    assert_eq!(page.settings().global.netbird_setup_key, "sentinel");
    verify_labels(&page.screen());
    page.apply(Provider, Edit::Select(3)).unwrap();
    assert!(page.screen().row(Peers).is_none());
    verify_labels(&page.screen());
    assert_eq!(
        page.apply(WireGuardPath, Edit::VerifiedPath("sdmc:/vpn.conf".into())),
        Ok(Effect::Connect(1))
    );
    assert_eq!(
        page.apply(Provider, Edit::Select(0)),
        Ok(Effect::Disconnect)
    );
    assert_eq!(fields(&page.screen()), [Status, Provider]);
    assert_eq!(
        setup_key_from_file("# x\n[config]: 0\nSETUP_KEY = 'value'\n"),
        Some("value")
    );
    assert_eq!(setup_key_from_file(" ;x\n\nraw"), Some("raw"));
    assert_eq!(setup_key_from_file("key=\n"), None);
}

#[test]
fn recommended_bitrate_follows_the_draft_and_changes_it_only_when_accepted() {
    let mut s = Settings::default();
    let caps = Capabilities {
        screen: (1280, 720),
        ..Default::default()
    };
    let detail = |screen: &Screen| {
        let row = screen.row(RecommendedBitrate).unwrap();
        row.detail(&Catalog::new("en-US", "").unwrap()).unwrap()
    };
    let mut page = SettingsPage::new(&mut s, Page::Video, caps);
    page.apply(Bitrate, Edit::Slide(0.)).unwrap();
    // Heights are native, 360, 480, 540, 720, 1080 and 1440.
    for (height, mbps) in [(0, "11.0"), (4, "11.0"), (5, "20.0"), (6, "31.0")] {
        page.apply(Resolution, Edit::Select(height)).unwrap();
        assert_eq!(detail(&page.screen()), format!("{mbps} Mbps"));
        assert_eq!(page.settings().stream.bitrate_kbps, 500);
    }
    page.apply(RecommendedBitrate, Edit::Activate).unwrap();
    assert_eq!(page.settings().stream.bitrate_kbps, 31000);
    let screen = page.screen();
    assert_eq!(
        screen.row(RecommendedBitrate).unwrap().title,
        Label::Frontend("Using recommended bitrate")
    );
    // A later resolution change never overwrites the accepted value.
    page.apply(Resolution, Edit::Select(5)).unwrap();
    assert_eq!(page.settings().stream.bitrate_kbps, 31000);

    let mut editor = ProfileEditor::create(&s, caps);
    let half = artemis_settings::FRAME_RATE_PRESETS
        .iter()
        .position(|p| p.0 == 30)
        .unwrap();
    editor.apply(Fps, Edit::Select(half)).unwrap();
    assert_eq!(detail(&editor.screen()), "10.0 Mbps");
    editor.apply(RecommendedBitrate, Edit::Activate).unwrap();
    assert_eq!(editor.draft().bitrate_kbps, 10000);
    assert_eq!(s.stream.bitrate_kbps, 31000);
}

#[test]
fn vsync_aligned_pacing_needs_a_switch_build_that_includes_it() {
    let mut settings = Settings::default();
    let desktop = Capabilities {
        desktop: true,
        ..Default::default()
    };
    for caps in [Capabilities::default(), desktop] {
        let shown = cfg!(feature = "switch-display-clock") && !caps.desktop;
        let mut page = SettingsPage::new(&mut settings, Page::Performance, caps);
        assert_eq!(page.screen().row(VsyncAlignedPacing).is_some(), shown);
        if !shown {
            assert_eq!(
                page.apply(VsyncAlignedPacing, Edit::Toggle(false)),
                Err(Error::Hidden)
            );
            assert!(page.settings().global.vsync_aligned_pacing);
            continue;
        }
        for enabled in [false, true] {
            page.apply(VsyncAlignedPacing, Edit::Toggle(enabled))
                .unwrap();
            // Choosing a performance profile leaves it alone.
            page.apply(PerformanceProfile, Edit::Select(1)).unwrap();
            assert_eq!(page.settings().global.vsync_aligned_pacing, enabled);
            assert_eq!(
                page.screen().row(VsyncAlignedPacing).unwrap().control,
                Control::Toggle(enabled)
            );
        }
    }
}
