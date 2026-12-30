use artemis_host::{parse_server_info, HostKind, ServerInfo};
use artemis_input::{Button::*, Keyboard, Mouse, Pad, MOVE_LEFT, MOVE_RIGHT};
use artemis_overlay::{
    stream_sink,
    Action::{self, *},
    Capabilities, ComparisonStatus, Effect, Overlay, Page,
};
use artemis_settings::{HostDeviceOs, PointerMode, Settings, ZoomPan};
use artemis_stream::Input;

fn host() -> ServerInfo {
    parse_server_info(
        r#"<root status_code="200"><appversion>7.1.0</appversion>
        <GsVersion>Apollo</GsVersion><PairStatus>1</PairStatus><currentgame>1</currentgame>
        <state>BUSY</state><ServerCodecModeSupport>1</ServerCodecModeSupport>
        <ServerCommand>Custom</ServerCommand><ServerCommand>Restart server</ServerCommand>
        <ServerCommand>Reset monitor</ServerCommand></root>"#,
    )
    .unwrap()
}
fn menu() -> Overlay {
    let mut s = Settings::default();
    s.global.show_performance_tab = true;
    Overlay::new(&s, s.stream.clone(), &host(), Capabilities::default())
}

#[test]
fn frame_pacing_cycles_all_presets_in_session() {
    use artemis_video::pacing::Pacing;
    let mut m = menu();
    m.select_tab(Page::Performance);
    for (label, mode) in [
        ("Smooth", Pacing::Adaptive),
        ("Extreme", Pacing::Extreme),
        ("Low Latency", Pacing::LowLatency),
        ("Balanced", Pacing::Balanced),
    ] {
        m.activate(LowLatency);
        let row = m
            .rows()
            .into_iter()
            .find(|r| r.action == LowLatency)
            .unwrap();
        assert_eq!(row.title, "Frame pacing");
        assert_eq!(row.detail, label);
        assert_eq!(artemis_overlay::frame_pacing(&m.live().profile), mode);
    }
}
fn actions(m: &Overlay) -> Vec<Action> {
    m.rows()
        .into_iter()
        .filter(|row| row.enabled)
        .map(|row| row.action)
        .collect()
}

#[test]
fn quick_pointer_mode_is_live_and_not_repeated_under_options() {
    let mut m = menu();
    m.press(Down);
    assert_eq!(m.focused(), Some(Pointer));
    assert_eq!(m.press(A), [Effect::ReleaseInput, Effect::Changed(Pointer)]);
    assert_eq!(m.rows()[1].detail, "Touchscreen");
    m.select_tab(Page::Options);
    assert!(!actions(&m).contains(&Pointer));
    m.select_tab(Page::Quick);
    m.press(Down);
    assert_eq!(
        m.press(Right),
        [Effect::ReleaseInput, Effect::Changed(Pointer)]
    );
    m.select_tab(Page::Quick);
    assert_eq!(m.rows()[1].detail, "Direct mouse");
}

#[test]
fn pointer_cycle_uses_four_choices_and_only_the_current_advanced_control() {
    use PointerMode::*;
    let mut m = menu();
    assert_eq!(m.live().profile.pointer_mode, NaturalTrackpad);
    for (label, mode, option) in [
        ("Touchpad", NaturalTrackpad, Some(TrackpadGaming)),
        ("Touchscreen", Multitouch, None),
        ("Direct mouse", Absolute, Some(SwapDirectButtons)),
        ("Off", Disabled, None),
    ] {
        assert_eq!(m.live().profile.pointer_mode, mode);
        assert_eq!(m.rows()[1].detail, label);
        m.select_tab(Page::Options);
        m.activate(Open(Page::MouseOptions));
        let advanced = Open(Page::PointerOptions);
        assert_eq!(actions(&m).contains(&advanced), option.is_some());
        if let Some(action) = option {
            m.activate(advanced);
            assert_eq!(actions(&m), [action]);
            assert_eq!(m.rows()[0].detail, "Off");
            assert_eq!(m.press(A), [Effect::ReleaseInput, Effect::Changed(action)]);
            assert_eq!(m.rows()[0].detail, "On");
            assert!(!m.live().profile.swap_mouse_keys);
            m.press(B);
            assert_eq!(m.focused(), Some(advanced));
        } else {
            m.activate(advanced);
            assert_eq!(m.page(), Page::MouseOptions);
        }
        m.back();
        m.select_tab(Page::Quick);
        m.press(Down);
        assert_eq!(
            m.press(Right),
            [Effect::ReleaseInput, Effect::Changed(Pointer)]
        );
    }
    assert_eq!(m.live().profile.pointer_mode, GamingTrackpad);
    m.press(Left);
    m.press(Left);
    assert_eq!(m.live().profile.pointer_mode, AbsoluteSwapped);
    m.select_tab(Page::Options);
    m.activate(Open(Page::MouseOptions));
    // Controller focus never lands on the hidden Back row.
    for _ in 0..12 {
        m.press(Down);
        assert_ne!(m.focused(), Some(Action::Back));
    }
    m.activate(SwapMouseButtons);
    assert!(m.live().profile.swap_mouse_keys);
    assert_eq!(m.live().profile.pointer_mode, AbsoluteSwapped);
    m.activate(Open(Page::PointerOptions));
    m.press(A);
    assert_eq!(m.live().profile.pointer_mode, Absolute);
    assert!(m.live().profile.swap_mouse_keys);
}

#[test]
fn advanced_profile_modes_survive_cycling_and_decoder_restart() {
    for mode in [PointerMode::GamingTrackpad, PointerMode::AbsoluteSwapped] {
        let mut settings = Settings::default();
        settings.stream.pointer_mode = mode;
        let mut m = Overlay::new(
            &settings,
            settings.stream.clone(),
            &host(),
            Default::default(),
        );
        m.press(Down);
        m.press(Right);
        let snapshot = m.restart_preferences();
        let mut resumed =
            Overlay::from_preferences(&settings, snapshot, &host(), Default::default());
        resumed.press(Down);
        resumed.press(Left);
        assert_eq!(resumed.live().profile.pointer_mode, mode);
    }
}

#[test]
fn focused_quick_menu_and_live_audio_are_isolated_from_settings() {
    let mut s = Settings::default();
    s.stream.volume_amplification = true;
    s.stream.pointer_mode = PointerMode::GamingTrackpad;
    let mut m = Overlay::new(&s, s.stream.clone(), &host(), Capabilities::default());
    assert_eq!(
        actions(&m),
        [
            Open(Page::Keyboard),
            Pointer,
            Shortcut(artemis_input::close_window(
                artemis_input::HostDeviceOs::Windows
            )),
            Volume,
            Open(Page::Mouse),
            Open(Page::Shortcuts),
            Confirm { quit: false },
        ]
    );
    for _ in 0..3 {
        assert_eq!(
            m.activate(Pointer),
            [Effect::ReleaseInput, Effect::Changed(Pointer)]
        );
    }
    assert_eq!(m.live().profile.pointer_mode, PointerMode::Disabled);
    m.activate(Pointer);
    assert_eq!(m.live().profile.pointer_mode, PointerMode::GamingTrackpad);
    m.slide(Volume, 1.5);
    assert_eq!(m.live().profile.volume, 500);
    m.press(Left);
    assert_eq!(m.live().profile.volume, 495);
    assert!(m.slide(Volume, f32::NAN).is_empty());
    m.press(Rb);
    m.activate(Amplification);
    assert_eq!(m.live().profile.volume, 100);
    assert!(s.stream.volume_amplification);
    assert_eq!(s.stream.pointer_mode, PointerMode::GamingTrackpad);
}

#[test]
fn menu_uses_host_os_for_labels_and_real_timed_key_events() {
    for (os, meta, modifier) in [
        (HostDeviceOs::MacOs, "Command menu", 0x5b),
        (HostDeviceOs::Linux, "Super key", 0xa2),
        (HostDeviceOs::Windows, "Start menu", 0xa2),
    ] {
        let mut s = Settings::default();
        s.global.host_device_os = os;
        let mut m = Overlay::new(&s, s.stream.clone(), &host(), Capabilities::default());
        let (meta_key, paste_keys) = match os {
            HostDeviceOs::MacOs => ("Command", "Command+V"),
            HostDeviceOs::Windows => ("Win", "Ctrl+V"),
            HostDeviceOs::Linux => ("Super", "Ctrl+V"),
        };
        assert!(!actions(&m).contains(&Shortcut(MOVE_LEFT)));
        assert!(!actions(&m).contains(&Shortcut(MOVE_RIGHT)));
        m.activate(Open(Page::Shortcuts));
        let tasks = Shortcut(artemis_input::TASK_SWITCHER);
        let row = m.rows().into_iter().find(|r| r.action == tasks).unwrap();
        assert_eq!(
            row.detail,
            if os == HostDeviceOs::MacOs {
                "Ctrl+Option+Tab"
            } else {
                "Ctrl+Alt+Tab"
            }
        );
        assert!(m
            .rows()
            .iter()
            .any(|r| matches!(r.action, Shortcut(s) if s.id=="switch_window")
                && r.detail
                    == if os == HostDeviceOs::MacOs {
                        "Command+Tab"
                    } else {
                        "Alt+Tab"
                    }));
        assert!(m
            .rows()
            .iter()
            .any(|r| r.title == "Paste" && r.detail == paste_keys));
        for (action, arrow) in [(MOVE_LEFT, "Left"), (MOVE_RIGHT, "Right")] {
            assert!(m
                .rows()
                .iter()
                .any(|r| r.action == Shortcut(action)
                    && r.detail == format!("{meta_key}+Shift+{arrow}")));
        }
        assert!(m.rows().iter().any(|r| r.title == meta));
        assert_eq!(
            m.rows().iter().any(|r| r.title == "Game Bar"),
            os == HostDeviceOs::Windows
        );
        let paste = m
            .rows()
            .into_iter()
            .find(|r| r.title == "Paste")
            .unwrap()
            .action;
        let effects = m.activate(paste);
        assert_eq!(m.page(), Page::Quick);
        assert_eq!(m.focused(), Some(Open(Page::Shortcuts)));
        let mut events = Vec::new();
        let mut keyboard = Keyboard::default();
        let mut send = |input| {
            events.push(input);
            true
        };
        assert_eq!(
            effects[0].send_keys(&mut keyboard, 10, &mut send),
            Some(Ok(()))
        );
        keyboard.poll(60, stream_sink(send));
        let key = |code, pressed| Input::Key {
            code,
            pressed,
            modifiers: 0,
        };
        assert_eq!(
            events,
            [
                key(modifier, true),
                key(0x56, true),
                key(0x56, false),
                key(modifier, false)
            ]
        );
        // Sending closes the menu, so use a fresh one.
        let mut m = Overlay::new(&s, s.stream.clone(), &host(), Capabilities::default());
        m.activate(Open(Page::Shortcuts));
        assert_eq!(
            m.activate(tasks),
            [Effect::Shortcut(artemis_input::TASK_SWITCHER)]
        );
    }
}

#[test]
fn commands_obey_permissions_wire_order_and_refresh() {
    let mut m = menu();
    m.activate(Open(Page::Shortcuts));
    m.activate(Open(Page::Commands));
    let restart = m
        .rows()
        .into_iter()
        .find(|r| {
            r.action
                == Command {
                    index: 1,
                    generation: 0,
                }
        })
        .unwrap()
        .action;
    assert_eq!(m.activate(restart), [Effect::ServerCommand(1)]);
    let mut server = host();
    server.server_commands = vec![String::new(); 257];
    server.server_commands[255] = "Reset display".into();
    server.server_commands[256] = "Restart".into();
    m.update_server(&server);
    assert!(m.activate(restart).is_empty());
    m.activate(Open(Page::Commands));
    let last = m.rows()[255].action;
    assert!(!m.rows()[0].enabled);
    assert_eq!(m.rows().len(), 256); // one per byte index
    assert_eq!(m.activate(last), [Effect::ServerCommand(255)]);
    m.report(Effect::ServerCommand(255), false);
    assert!(m
        .rows()
        .iter()
        .any(|row| row.action == Open(Page::Commands) && row.detail == "Send failed"));
    m.activate(Open(Page::Commands));
    server.server_commands[255] = "Shutdown".into();
    m.update_server(&server);
    m.activate(Open(Page::Commands));
    assert!(m.activate(last).is_empty());
    server.permission = Some(0);
    m.update_server(&server);
    assert_eq!(m.page(), Page::Shortcuts);
    assert!(!actions(&m).contains(&Open(Page::Commands)));
    server.permission = Some(0x100000);
    server.kind = HostKind::Vibeshine;
    m.update_server(&server);
    assert!(!actions(&m).contains(&Open(Page::Commands)));
    server.kind = HostKind::Apollo;
    server.paired = false;
    m.update_server(&server);
    assert!(!actions(&m).contains(&Open(Page::Commands)));
}

fn request(m: &mut Overlay, a: Action) -> u64 {
    let [Effect::Clipboard { request, .. }] = m.activate(a)[..] else {
        panic!("clipboard request missing")
    };
    request
}

#[test]
fn clipboard_rechecks_access_and_pastes_only_after_successful_upload() {
    let mut server = host();
    let mut s = Settings::default();
    s.global.host_device_os = HostDeviceOs::MacOs;
    let mut m = Overlay::new(&s, s.stream.clone(), &server, Capabilities::default());
    m.select_tab(Page::Options);
    assert!(!actions(&m).contains(&Open(Page::Clipboard)));
    server.permission = Some(0x20000);
    m.update_server(&server);
    m.activate(Open(Page::Clipboard));
    assert!(m.activate(Upload).is_empty());
    let id = request(&mut m, Fetch);
    m.finish_clipboard(id, Ok("ok".into()));
    let id = request(&mut m, Edit);
    m.finish_clipboard(id, Ok("é".repeat(32769)));
    assert_eq!(m.clipboard(), "ok");
    server.permission = Some(0x10000);
    m.update_server(&server);
    assert!(m.clipboard().is_empty());
    m.activate(Open(Page::Clipboard));
    assert!(m.activate(Fetch).is_empty());
    let id = request(&mut m, Paste);
    assert!(m.finish_clipboard(id, Err(())).is_empty());
    let id = request(&mut m, Paste);
    let [Effect::Shortcut(s)] = m.finish_clipboard(id, Ok(String::new()))[..] else {
        panic!()
    };
    assert_eq!(s.keys, &[0x5b, 0x56]);
    assert!(m.finish_clipboard(id, Ok(String::new())).is_empty());
    let id = request(&mut m, Paste);
    server.permission = Some(0);
    m.update_server(&server);
    assert!(m.finish_clipboard(id, Ok(String::new())).is_empty());
}

#[test]
fn controller_swaps_and_mouse_keyboard_focus_are_independent() {
    let mut m = menu();
    m.select_tab(Page::Options);
    m.activate(Open(Page::Controllers));
    m.activate(SwapXy);
    m.press(B);
    assert_eq!(m.page(), Page::Options);
    m.activate(Open(Page::Controllers));
    m.activate(SwapAb);
    m.press(A);
    m.select_tab(Page::Quick);
    for _ in 0..actions(&m)
        .iter()
        .position(|a| *a == Open(Page::Mouse))
        .unwrap()
    {
        m.press(Down);
    }
    assert_eq!(m.press(B), [Effect::ReleaseInput]);
    assert_eq!(m.page(), Page::Mouse);
    m.press(artemis_input::Button::Back);
    assert!(!m.live().hints);
    let mut mouse = Mouse::default();
    let raw = Pad {
        buttons: [Rb].into(),
        ..Default::default()
    };
    let mut events = Vec::new();
    m.mouse_frame(&mut mouse, raw, 0, |event| {
        events.push(event);
        true
    });
    assert_eq!(
        events,
        [Input::MouseButton {
            button: 1,
            pressed: true
        }]
    );
    assert_eq!(m.press(Y), [Effect::ReleaseInput]);
    assert_eq!(m.page(), Page::Keyboard);
    m.mouse_frame(&mut mouse, Pad::default(), 10, |_| panic!());
    assert_eq!(m.press(Lb), [Effect::Key(0x25)]);
    assert_eq!(m.press(Rb), [Effect::Key(0x27)]);
    assert_eq!(m.press(X), [Effect::Key(32)]);
    assert_eq!(m.press(Y), [Effect::Key(8)]);
    assert_eq!(m.press(A), [Effect::ReleaseInput]);
    assert_eq!(m.page(), Page::Mouse);
    assert_eq!(
        m.press(artemis_input::Button::Start),
        [Effect::ReleaseInput, Effect::Dismiss]
    );
    m.show(Page::Quick);
    assert_eq!(m.page(), Page::Quick);
    m.select_tab(Page::Quick);
    for _ in 0..8 {
        if m.focused() == Some(Open(Page::Keyboard)) {
            break;
        }
        m.press(Up);
    }
    m.press(B);
    assert_eq!(m.page(), Page::Keyboard);
    m.press(A);
    assert_eq!(m.page(), Page::Closed);
}

#[test]
fn reopening_remembers_tabs_across_input_panels_and_checks_availability() {
    let mut s = Settings::default();
    s.global.show_performance_tab = true;
    let mut m = Overlay::new(&s, s.stream.clone(), &host(), Capabilities::default());
    m.select_tab(Page::Performance);
    m.back();
    m.show(Page::Mouse);
    assert_eq!(m.page(), Page::Mouse);
    m.interrupt_input();
    assert_eq!(m.page(), Page::Performance);
    m.back();
    m.disable_performance();
    m.show(Page::Quick);
    assert_eq!(m.page(), Page::Quick);
}

#[test]
fn display_clamps_pan_and_releases_held_input_before_rotation() {
    let mut m = menu();
    m.select_tab(Page::Display);
    assert_eq!(
        m.activate(Rotate),
        [Effect::ReleaseInput, Effect::Changed(Rotate)]
    );
    assert_eq!(m.live().rotation as u16, 90);
    m.activate(Open(Page::ZoomOptions));
    m.slide(Zoom, 1.);
    m.slide(PanX, 1.);
    m.slide(PanY, 0.);
    assert_eq!(
        m.live().zoom,
        ZoomPan {
            zoom: 4.,
            pan_x: 0.75,
            pan_y: -0.75
        }
    );
    m.slide(Zoom, 0.);
    assert_eq!(m.live().zoom, ZoomPan::default());
    m.slide(Zoom, 0.5);
    m.activate(ResetZoom);
    assert_eq!(m.live().zoom, ZoomPan::default());
}

#[test]
fn live_strength_and_speed_use_the_same_whole_steps_as_settings() {
    let mut settings = Settings::default();
    settings.stream.rcas = true;
    let mut overlay = Overlay::new(
        &settings,
        settings.stream.clone(),
        &host(),
        Capabilities::default(),
    );
    overlay.caps.upscaling = true;
    overlay.select_tab(Page::Display);
    overlay.activate(Open(Page::PictureOptions));
    for (input, expected) in [(0.409, 0.40), (0.53, 0.53), (1., 1.)] {
        overlay.slide(RcasStrength, input);
        assert_eq!(overlay.live().profile.rcas_strength, expected);
    }
    overlay.back();
    overlay.select_tab(Page::Options);
    overlay.activate(Open(Page::Controllers));
    overlay.slide(Rumble, 0.409);
    assert_eq!(overlay.live().profile.rumble_force, 0.40);
    let mut quick = menu();
    quick.select_tab(Page::Options);
    quick.activate(Open(Page::MouseOptions));
    quick.slide(MouseWheelSpeed, 0.);
    assert_eq!(quick.live().mouse_settings().wheel_percent, 1);
    quick.slide(MouseWheelSpeed, 0.75);
    assert_eq!(quick.live().mouse_settings().wheel_percent, 75);
    quick.back();
    quick.slide(MouseSpeed, 0.409);
    assert_eq!(quick.live().profile.mouse_speed_multiplier, 40);
    quick.slide(MouseSpeed, 0.53);
    assert_eq!(quick.live().profile.mouse_speed_multiplier, 53);
}

#[test]
fn live_controls_clear_only_a_conflicting_fsr_preset() {
    let settings = Settings::default();
    let mut profile = settings.stream.clone();
    profile.set_fsr_preset(2);
    let open = || {
        let mut m = Overlay::new(&settings, profile.clone(), &host(), Capabilities::default());
        m.caps.upscaling = true;
        m.select_tab(Page::Display);
        m.activate(Open(Page::PictureOptions));
        m
    };
    let mut m = open();
    m.activate(Dithering);
    assert_eq!(m.live().profile.fsr_preset, 2);
    for mode in [3, 4, 0, 2] {
        assert_eq!(m.activate(Upscaling), [Effect::Changed(Upscaling)]);
        assert_eq!(m.live().profile.upscaling_mode, mode);
        assert_eq!(m.live().profile.fsr_preset, 0);
    }
    let mut m = open();
    assert_eq!(m.activate(Rcas), [Effect::Changed(Rcas)]);
    assert!(!m.live().profile.rcas);
    assert_eq!(m.live().profile.fsr_preset, 0);
    let mut m = open();
    m.slide(RcasStrength, 0.35);
    assert_eq!(m.live().profile.fsr_preset, 2);
    m.slide(RcasStrength, 0.9);
    assert_eq!(m.live().profile.rcas_strength, 0.9);
    assert_eq!(m.live().profile.fsr_preset, 0);
    assert_eq!(profile.fsr_preset, 2);
    assert_eq!(settings.stream.fsr_preset, 0);
}

#[test]
fn options_gate_platform_controls_and_skip_conflicting_system_binding() {
    let mut s = Settings::default();
    s.global.overlay_system_button = 1;
    s.stream.upscaling_mode = 0;
    let mut m = Overlay::new(&s, s.stream.clone(), &host(), Capabilities::default());
    m.select_tab(Page::Display);
    m.activate(Open(Page::PictureOptions));
    assert!(m.activate(Upscaling).is_empty());
    m.back();
    m.select_tab(Page::Options);
    m.activate(Open(Page::Controllers));
    assert!(m.activate(GuideSystem).is_empty());
    m.caps.upscaling = true;
    m.caps.switch_system_buttons = true;
    m.activate(GuideSystem);
    assert_eq!(m.live().guide_system, 2);
    m.back();
    m.activate(Open(Page::MouseOptions));
    assert_eq!(
        m.activate(MouseButtons),
        [Effect::CaptureButtons(MouseButtons)]
    );
    m.set_buttons(MouseButtons, vec![1, 2]);
    assert_eq!(m.live().mouse_buttons, [1, 2]);
    m.back();
    m.select_tab(Page::Display);
    m.activate(Open(Page::PictureOptions));
    assert!(!actions(&m).contains(&Dithering));
    m.activate(Upscaling);
    assert_eq!(m.live().profile.upscaling_mode, 2);
    if !m.live().profile.dithering {
        m.activate(Dithering);
    }
    m.slide(DitherStrength, 1.);
    assert_eq!(m.live().profile.dithering_strength, 10.);
    m.back();
    m.select_tab(Page::Options);
    m.activate(Open(Page::Controllers));
    m.connected = 23;
    assert_eq!(m.activate(Connected), [Effect::ConnectedPlayers(5)]);
    m.activate(Open(Page::Diagnostics));
    m.activate(Slot);
    assert_eq!(
        m.activate(RumbleTest),
        [Effect::Rumble {
            slot: Some(1),
            strength: 32767,
            duration_ms: 250
        }]
    );
    m.connected = 0;
    assert!(m.activate(RumbleAll).is_empty());
}

#[test]
fn performance_without_developer_options_keeps_benchmarks_and_rejects_debug_actions() {
    let mut s = Settings::default();
    s.global.show_performance_tab = true;
    s.global.write_log = true;
    s.stream.fps = 60;
    let mut m = Overlay::new(&s, s.stream.clone(), &host(), Capabilities::default());
    m.caps.benchmark_export = true;
    m.select_tab(Page::Performance);
    m.caps.drain_test = true;
    assert_eq!(
        actions(&m),
        [LowLatency, StatsDetail, ShowFps, Open(Page::Benchmark)]
    );
    m.activate(Open(Page::Benchmark));
    assert_eq!(
        actions(&m),
        [StartBenchmark, ComparePacing, BenchmarkHistory, Results]
    );
    for a in [
        Logs,
        Debug,
        DrainTest,
        RecoveryTest,
        BacklogProbe,
        BacklogSearch,
    ] {
        assert!(!actions(&m).contains(&a));
        assert!(m.activate(a).is_empty());
    }
    assert!(!m.live().logs && !m.live().debug);
}

#[test]
fn diagnostics_require_video_export_a_capable_frontend_and_60_fps() {
    let mut settings = Settings::default();
    settings.global.show_developer_options = true;
    for (fps, benchmark_export, drain_test) in [
        (30, true, true),
        (120, true, true),
        (60, false, true),
        (60, true, false),
    ] {
        settings.stream.fps = fps;
        let caps = Capabilities {
            benchmark_export,
            drain_test,
            ..Default::default()
        };
        let mut m = Overlay::new(&settings, settings.stream.clone(), &host(), caps);
        m.select_tab(Page::Performance);
        m.activate(Open(Page::Benchmark));
        for action in [DrainTest, RecoveryTest] {
            assert!(!actions(&m).contains(&action));
            assert!(m.activate(action).is_empty());
        }
    }
}

#[test]
fn diagnostics_are_one_shot_and_share_the_comparison_cancel_action() {
    check_diagnostic(DrainTest, Effect::DrainTest, "Cancel drain / refill");
    check_diagnostic(
        RecoveryTest,
        Effect::RecoveryTest,
        "Cancel recovery + phase",
    );
}

fn check_diagnostic(action: Action, effect: Effect, cancel_title: &str) {
    let mut settings = Settings::default();
    settings.global.show_developer_options = true;
    settings.stream.fps = 60;
    let caps = Capabilities {
        benchmark_export: true,
        drain_test: true,
        ..Default::default()
    };
    let mut m = Overlay::new(&settings, settings.stream.clone(), &host(), caps);
    m.select_tab(Page::Performance);
    m.activate(Open(Page::Benchmark));
    m.activate(StartBenchmark);
    assert!(m.activate(DrainTest).is_empty());
    assert!(m.activate(RecoveryTest).is_empty());
    m.activate(StopBenchmark);
    m.comparison_status = ComparisonStatus::Saving;
    assert!(m.activate(DrainTest).is_empty());
    assert!(m.activate(RecoveryTest).is_empty());
    m.comparison_status = ComparisonStatus::Idle;
    let rows = m.rows();
    let compare = rows.iter().position(|r| r.action == ComparePacing).unwrap();
    assert_eq!(rows[compare + 3].action, DrainTest);
    assert_eq!(rows[compare + 3].title, "Drain / refill test");
    assert_eq!(rows[compare + 3].detail, "2m 40s · Skips + repeats");
    assert_eq!(rows[compare + 4].action, RecoveryTest);
    assert_eq!(rows[compare + 4].title, "Recovery + phase test");
    assert_eq!(rows[compare + 4].detail, "2m 40s · May skip frames");
    assert_eq!(rows[compare].detail, "2m 20s");
    let title = rows
        .iter()
        .find(|r| r.action == action)
        .unwrap()
        .title
        .clone();
    assert_eq!(m.activate(action), [Effect::ReleaseInput, effect]);
    assert_eq!(m.page(), Page::Closed);
    assert_eq!(m.live().profile, settings.stream);

    m.comparison_status = ComparisonStatus::DrainRunning {
        recovery: action == RecoveryTest,
        index: 3,
        preset: artemis_settings::PacingPreset::LowLatency,
        warmup: false,
        seconds: 15,
        remaining: 55,
    };
    m.show(Page::Quick);
    assert_eq!(m.page(), Page::Performance);
    assert!(m.activate(DrainTest).is_empty());
    assert!(m.activate(RecoveryTest).is_empty());
    let cancel = m
        .rows()
        .into_iter()
        .find(|r| r.action == ComparePacing)
        .unwrap();
    assert_eq!(cancel.title, cancel_title);
    if action == RecoveryTest {
        assert_eq!(cancel.detail, "3/4 Post 15s");
    } else {
        assert_eq!(cancel.detail, "3/4 Low Latency 15s");
    }
    assert_eq!(m.activate(ComparePacing), [Effect::ComparePacing]);
    assert_eq!(m.page(), Page::Performance);

    m.comparison_status = ComparisonStatus::DrainSaving;
    m.activate(Open(Page::Benchmark));
    assert!(m.activate(DrainTest).is_empty());
    assert!(m.activate(RecoveryTest).is_empty());
    let saving = m.rows().into_iter().find(|row| row.title == title).unwrap();
    assert_eq!(saving.detail, "Saving...");
    assert!(!saving.enabled);
    m.comparison_status = ComparisonStatus::DrainSaved;
    assert_eq!(m.comparison_status.detail(), "Diagnostic saved");
    let rows = m.rows();
    assert_eq!(rows[compare].detail, ComparisonStatus::Idle.detail());
    for row in &rows[compare + 3..=compare + 4] {
        let status = if row.action == action {
            "Saved"
        } else {
            "2m 40s"
        };
        if row.action == RecoveryTest {
            assert_eq!(row.detail, format!("{status} · May skip frames"));
        } else {
            assert_eq!(row.detail, format!("{status} · Skips + repeats"));
        }
    }
}

#[test]
fn displayed_rows_keep_focus_when_actions_change() {
    let mut m = menu();
    m.caps.benchmark_export = true;
    m.select_tab(Page::Performance);
    m.activate(Open(Page::Benchmark));
    let check = |m: &Overlay, action| {
        let rows = m.rows();
        assert_eq!(m.focused_in(&rows), Some(action));
        assert_eq!(m.focused_in(&rows), m.focused());
    };
    check(&m, StartBenchmark);
    m.press(Up);
    m.press(Up);
    check(&m, BenchmarkHistory);
    let mut rows = m.rows();
    for row in &mut rows {
        if row.action == BenchmarkHistory {
            row.enabled = false;
        }
    }
    assert_eq!(m.focused_in(&rows), Some(StartBenchmark));
    assert_eq!(m.focused_in(&[]), None);
    m.caps.benchmark_export = false;
    check(&m, StartBenchmark);
    m.press(A);
    check(&m, StopBenchmark);
}

#[test]
fn performance_skips_read_only_rows_and_gates_benchmark_export() {
    let mut s = Settings::default();
    s.global.show_developer_options = true;
    let mut m = Overlay::new(&s, s.stream.clone(), &host(), Capabilities::default());
    m.caps.benchmark_export = true;
    m.select_tab(Page::Performance);
    assert_eq!(m.focused(), Some(LowLatency));
    m.activate(Open(Page::Benchmark));
    assert_eq!(m.focused(), Some(StartBenchmark));
    m.press(A);
    assert!(m.benchmark.running());
    assert_eq!(m.focused(), Some(StopBenchmark));
    let mut snapshot = artemis_benchmark::StreamSnapshot::default();
    snapshot.pipeline.first_present = Some(std::time::Duration::ZERO);
    snapshot.delivery = Some(Default::default());
    m.benchmark.tick(1, Some(&snapshot));
    snapshot.queue.empty = 7;
    snapshot.queue.recoveries.within_2_ms = 3;
    snapshot.queue.recoveries.later = 1;
    snapshot.queue.recoveries.quick_runs = 2;
    m.benchmark.tick(251, Some(&snapshot));
    assert!(!m
        .rows()
        .iter()
        .any(|r| r.title == "Empty queue checks" || r.title == "Benchmark"));
    assert!(m.activate(ViewBenchmark).is_empty());
    assert!(m.activate(SaveBenchmark).is_empty());
    assert!(m.activate(ResetBenchmark).is_empty());
    m.press(A);
    assert_eq!(
        m.activate(ViewBenchmark),
        [Effect::LoadBenchmark { current: true }]
    );
    assert_eq!(m.activate(SaveBenchmark), [Effect::SaveBenchmark]);
    m.activate(ResetBenchmark);
    assert_eq!(m.benchmark.sample_count(), 0);
    m.press(Down);
    assert_eq!(m.focused(), Some(ComparePacing));
    m.press(Down);
    assert_eq!(m.focused(), Some(BenchmarkHistory));
    assert_eq!(m.press(A), [Effect::LoadBenchmark { current: false }]);
    m.press(Down);
    assert_eq!(m.focused(), Some(Results));
    assert_eq!(m.press(A), [Effect::LoadResults(0)]);
    m.back();
    assert_eq!(m.focused(), Some(Open(Page::Benchmark)));
    m.press(Up);
    assert_eq!(m.focused(), Some(ShowFps));
    m.press(A);
    assert!(m.live().show_fps);
    m.press(Down);
    assert_eq!(m.focused(), Some(FpsPosition));
    m.press(Left);
    assert_eq!(m.live().fps_position, 8);
    m.press(Right);
    assert_eq!(m.live().fps_position, 0);
    m.press(A);
    assert_eq!(m.live().fps_position, 1);
    m.press(Down);
    assert_eq!(m.focused(), Some(Open(Page::Benchmark)));
    m.press(Down);
    assert_eq!(m.focused(), Some(Logs));
    m.press(Down);
    m.press(A);
    assert!(m.live().debug);
}

#[test]
fn close_window_sends_the_displayed_keys_directly() {
    for (os, label, keys) in [
        (HostDeviceOs::Windows, "Alt+F4", [0xa4, 0x73]),
        (HostDeviceOs::Linux, "Alt+F4", [0xa4, 0x73]),
        (HostDeviceOs::MacOs, "Command+Q", [0x5b, 0x51]),
    ] {
        let mut s = Settings::default();
        s.global.host_device_os = os;
        let mut m = Overlay::new(&s, s.stream.clone(), &host(), Capabilities::default());
        let action = m
            .rows()
            .into_iter()
            .find(|r| r.detail == label)
            .unwrap()
            .action;
        assert!(matches!(m.activate(action).as_slice(), [Effect::Shortcut(s)] if s.keys == keys));
        assert_eq!(m.page(), Page::Quick);
    }
}

#[test]
fn disconnect_confirms_only_when_it_also_ends_the_pc_session() {
    for allowed in [false, true] {
        let mut s = Settings::default();
        s.global.show_performance_tab = false;
        s.stream.terminate_app_on_disconnect = true;
        let mut m = Overlay::new(&s, s.stream.clone(), &host(), Capabilities::default());
        m.select_tab(Page::Display);
        m.press(Rb);
        assert_eq!(m.tabs(), [Page::Quick, Page::Options, Page::Display]);
        assert_eq!(m.page(), Page::Quick);
        assert!(actions(&m).contains(&Confirm { quit: false }));
        m.caps.can_quit = allowed;
        assert!(m.activate(Confirm { quit: !allowed }).is_empty());
        for _ in 0..6 {
            m.press(Down);
        }
        if allowed {
            assert!(m.press(A).is_empty());
            assert_eq!(m.page(), Page::ConfirmQuit);
            // This profile always quits, so start on Cancel.
            assert_eq!(m.focused(), Some(Action::Back));
            m.press(Down);
        }
        assert_eq!(
            m.press(A),
            [Effect::ReleaseInput, Effect::Disconnect { quit: allowed }]
        );
        assert_eq!(m.page(), Page::Closed);
        assert!(m.press(A).is_empty());
    }
}

#[test]
fn explicit_quit_is_distinct_from_detaching() {
    let mut m = menu();
    m.caps.can_quit = true;
    let quit = Open(Page::ConfirmQuit);
    assert!(actions(&m).contains(&quit));
    assert!(m.activate(Confirm { quit: true }).is_empty());
    m.activate(quit);
    // One more press leaves the game running. Ending it is the last row.
    assert_eq!(
        actions(&m),
        [
            Confirm { quit: false },
            Action::Back,
            Confirm { quit: true }
        ]
    );
    assert_eq!(m.focused(), Some(Confirm { quit: false }));
    m.press(Down);
    m.press(A);
    assert_eq!(m.page(), Page::Quick);
    assert_eq!(m.focused(), Some(quit));
    m.press(A);
    m.press(Down);
    m.caps.can_quit = false;
    assert!(m.activate(Confirm { quit: true }).is_empty());
    m.press(A);
    assert_eq!(m.page(), Page::Quick);
    assert!(!actions(&m).contains(&quit));
    m.caps.can_quit = true;
    m.activate(quit);
    assert_eq!(
        m.activate(Confirm { quit: true }),
        [Effect::ReleaseInput, Effect::Disconnect { quit: true }]
    );
}

#[test]
fn controller_battery_rows_distinguish_unavailable_empty_and_charging() {
    use artemis_input::{Battery, BatteryState::*, Diagnostics};
    let mut m = menu();
    m.connected = 1;
    m.select_tab(Page::Options);
    m.activate(Open(Page::Controllers));
    m.activate(Open(Page::Diagnostics));
    assert_eq!(m.page(), Page::Diagnostics);
    for (state, percentage, label) in [
        (Unknown, 0xff, "Unknown"),
        (Charging, 0xff, "Unknown"),
        (NotPresent, 0xff, "No battery"),
        (Discharging, 0, "0%"),
        (NotCharging, 25, "25%"),
        (Charging, 75, "75% · Charging"),
        (Full, 100, "100% · Full"),
    ] {
        m.diagnostics = Some(Diagnostics {
            battery: Battery { state, percentage },
            ..Default::default()
        });
        let rows = m.rows();
        assert!(rows
            .iter()
            .any(|r| r.title == "Battery" && r.detail == label));
        assert!(rows.iter().all(|r| !r.detail.contains("255%")));
    }
}

#[test]
fn performance_is_shown_by_default_and_respects_a_saved_choice() {
    let mut s = Settings::default();
    let open = |s: &Settings| Overlay::new(s, s.stream.clone(), &host(), Capabilities::default());
    assert!(open(&s).tabs().contains(&Page::Performance));
    assert!(!open(&s).live().show_fps);
    assert!(!open(&s).live().detailed_stats);
    s.global.show_performance_tab = false;
    let mut m = open(&s);
    assert!(!m.tabs().contains(&Page::Performance));
    // Frame pacing stays reachable without its usual page.
    m.select_tab(Page::Options);
    assert!(actions(&m).contains(&LowLatency));
}

#[test]
fn the_dashboard_adds_recovery_and_detail_rows_without_losing_focus() {
    let s = Settings::default();
    let mut m = Overlay::new(&s, s.stream.clone(), &host(), Capabilities::default());
    m.select_tab(Page::Performance);
    m.dashboard_details = Some(vec![("Host FPS", "60".into())]);
    m.recovery = Some("Watching");
    let titles = |m: &Overlay| m.rows().into_iter().map(|r| r.title).collect::<Vec<_>>();
    assert_eq!(
        titles(&m),
        [
            "Frame pacing",
            "Stats detail",
            "Mini overlay",
            "Delay recovery",
            "Test my stream"
        ]
    );
    let status = m.rows().remove(3);
    assert!(!status.enabled && status.detail == "Watching");
    for (status, omitted, detail) in [
        ("Watching", Some(0), "Watching · Skipped 0"),
        (
            "Waiting to retry",
            Some(1234),
            "Waiting to retry · Skipped 1234",
        ),
        // Losing the detector does not erase earlier omissions.
        ("Unavailable", Some(2), "Unavailable · Skipped 2"),
        ("Off", Some(0), "Off"),
        ("Off", Some(2), "Off · Skipped 2"),
        ("Off", None, "Off"),
    ] {
        m.recovery = Some(status);
        m.recovery_omitted = omitted;
        assert_eq!(m.rows()[3].detail, detail);
    }
    assert_eq!(m.activate(StatsDetail), [Effect::Changed(StatsDetail)]);
    assert!(m.live().detailed_stats);
    assert_eq!(titles(&m).last().unwrap(), "Host FPS");
    assert_eq!(m.focused(), Some(StatsDetail));
    // A running benchmark can be stopped from either page.
    m.activate(Open(Page::Benchmark));
    m.activate(StartBenchmark);
    assert_eq!(m.focused(), Some(StopBenchmark));
    m.back();
    assert_eq!(m.rows()[0].action, StopBenchmark);
}

#[test]
fn pan_buttons_share_a_row_and_change_one_axis() {
    let mut m = menu();
    m.select_tab(Page::Display);
    m.activate(Open(Page::ZoomOptions));
    m.slide(Zoom, 1.);
    for (vertical, slider, page) in [
        (false, PanX, Page::HorizontalPan),
        (true, PanY, Page::VerticalPan),
    ] {
        let (steps, reset) = (PanSteps { vertical }, ResetPan { vertical });
        let pan = |m: &Overlay| {
            let z = m.live().zoom;
            if vertical {
                (z.pan_y, z.pan_x)
            } else {
                (z.pan_x, z.pan_y)
            }
        };
        m.slide(slider, 0.5);
        let before = pan(&m).1;
        // Out of reach until its page is open.
        assert!(m.press_step(steps, 2).is_empty());
        // The slider still adjusts in place on the parent page.
        assert_eq!(m.press(Right), [Effect::Changed(slider)]);
        assert_eq!(pan(&m), (0.05, before));
        m.press(Left);
        assert!(m.press(A).is_empty());
        assert_eq!((m.page(), m.focused()), (page, Some(slider)));
        let actions: Vec<_> = m.rows().iter().map(|r| r.action).collect();
        assert_eq!(actions, [slider, steps, reset]);
        assert_eq!(m.rows()[0].detail, "0.00");

        // Left and Right choose a button and stop at the ends.
        m.press(Down);
        assert_eq!(m.focused(), Some(steps));
        for (key, expected) in [(Left, [1, 0, 0, 0]), (Right, [1, 2, 3, 3])] {
            for button in expected {
                assert!(m.press(key).is_empty());
                assert_eq!(m.rows()[1].button, Some(button));
            }
        }
        assert_eq!(pan(&m), (0., before));
        m.press(A);
        let coarse = pan(&m);
        assert_eq!(coarse, (0.1, before));
        m.press(Down);
        assert_eq!(m.press(A), [Effect::Changed(slider)]);
        assert_eq!(pan(&m), (0., before));
        m.press(Up);
        m.press(Left);
        for _ in 0..10 {
            assert_eq!(m.press(A), [Effect::Changed(slider)]);
            assert_eq!(m.focused(), Some(steps));
        }
        assert_eq!(pan(&m), coarse);
        for (button, limit) in [(0, "-0.75"), (3, "0.75")] {
            for _ in 0..20 {
                m.press_step(steps, button);
            }
            assert_eq!(m.rows()[0].detail, limit);
        }
        assert!(m.press_step(steps, 4).is_empty());
        assert!(m.press_step(reset, 0).is_empty());
        // The other axis's buttons stay out of reach here.
        let other = PanSteps {
            vertical: !vertical,
        };
        assert!(m.press_step(other, 1).is_empty());
        assert_eq!(pan(&m), (0.75, before));
        m.press_step(steps, 2);
        m.press(B);
        assert_eq!((m.page(), m.focused()), (Page::ZoomOptions, Some(slider)));
    }
    assert_eq!((m.live().zoom.pan_x, m.live().zoom.pan_y), (0.75, 0.75));
    m.activate(ResetZoom);
    assert_eq!(m.live().zoom, ZoomPan::default());
    m.activate(PanX);
    assert_eq!(
        m.rows().last().unwrap().title,
        "Zoom in to move the picture"
    );
}
