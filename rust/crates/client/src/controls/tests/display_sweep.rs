use super::*;

#[test]
fn extreme_pair_records_for_four_minutes_per_stream_and_saves_while_hidden() {
    use ComparisonStatus::*;
    let size = Size::new(1280, 720);
    let runtime = RuntimeMetadata::switch(bench::OperationMode::Handheld);
    let mut choice = sweep::Launch::ExtremeRecovery;
    let mut arms = Vec::new();
    for run in [1, 2] {
        let dir =
            std::env::temp_dir().join(format!("artemis-extreme-{}-{run}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let mut settings = Settings::default();
        choice.apply(&mut settings.stream);
        settings.show_fps = run == 2;
        settings.global.show_performance_tab = false;
        let mut r = Rig::new(settings);
        let plan = choice.extreme_run().unwrap().unwrap();
        assert_eq!(plan.number, run);
        r.menu.arm_extreme(run, plan.control);
        r.menu.configure("App", &dir, (1280, 720));
        let mut snapshot = StreamSnapshot::default();
        r.menu.observe_dashboard(0, &snapshot, &runtime);
        r.menu.renderer_opened(true, false, size, size);
        r.menu.observe_dashboard(3000, &snapshot, &runtime);
        assert_eq!(r.menu.model.comparison_status, ExtremeWaiting { run });
        assert!(!r.menu.model.benchmark.running());
        snapshot.pipeline.first_present = Some(Duration::from_millis(3500));
        snapshot.queue.pacing = Some(r.menu.effective_pacing());
        let delay = crate::presentation_delay::PresentationDelay::new(60, 6000);
        for tick in 0..960 {
            let now = 3500 + tick * 250;
            r.menu.observe_dashboard(now, &snapshot, &runtime);
            assert_eq!(
                r.menu.model.comparison_status,
                ExtremeRunning {
                    run,
                    remaining: 240 - tick / 4
                }
            );
            assert!(!r.menu.visible() && !r.menu.suppress_overlay());
            assert!(r.menu.passive_recording() && !r.menu.drain_active());
            assert_eq!(r.menu.trace_pump(), Some(tick == 0));
            assert!(r.menu.extreme_trial().is_some());
            r.menu.capture_route(Some("Wi-Fi at launch | 11000 kbps"));
            r.menu.capture_delay_evidence(&delay);
            for i in 0..15 {
                let id = tick as i64 * 15 + i;
                r.menu
                    .extreme_trial()
                    .unwrap()
                    .after_present::<()>(true, || {
                        assert!(!plan.control);
                        Ok((id % 3) as u8)
                    })
                    .unwrap();
                let us = 3_500_000 + id * 1_000_000 / 60;
                r.menu.capture_present(
                    [id, us, us + 1000, us + 2000, us + 3000, 100, 0, 100, 0],
                    Some(false),
                    true,
                    None,
                    None,
                    &Default::default(),
                );
            }
        }
        r.menu.observe_dashboard(243_500, &snapshot, &runtime);
        assert_eq!(r.menu.model.comparison_status, ExtremeSaving { run });
        assert_eq!(plan.resume(r.menu.model.comparison_status), None);
        assert_eq!(r.menu.trace_pump(), None);
        assert_eq!(r.menu.model.benchmark.sample_count(), 960);
        // No owner-side input samples while the gameplay lane has the pad.
        for i in 1..=2500 {
            r.menu
                .observe_dashboard(243_500 + 250 * i, &snapshot, &runtime);
            if r.menu.worker.is_none() {
                break;
            }
            thread::sleep(Duration::from_millis(2));
        }
        let status = r.menu.overlay().comparison_status;
        assert_eq!(status, ExtremeSaved { run });
        let path = dir.join("benchmarks");
        let files: Vec<_> = std::fs::read_dir(&path)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        assert_eq!(files.len(), 2);
        let json = files
            .iter()
            .find(|p| p.extension().unwrap() == "json")
            .unwrap();
        assert!(json.with_extension("csv").metadata().unwrap().len() > 0);
        let data: serde_json::Value =
            serde_json::from_slice(&std::fs::read(json).unwrap()).unwrap();
        assert_eq!(data["extreme_run"], run);
        assert_eq!(data["elapsed_ms"], 240_000);
        assert_eq!(data["fresh"]["menu_frames"], 0);
        assert_eq!(data["presented"].as_array().unwrap().len(), 14_400);
        assert_eq!(data["presented_dropped_rows"], 0);
        assert_eq!(data["route_sample"], "Wi-Fi at launch | 11000 kbps");
        let trial = &data["gpu_recovery"]["renderer_history"]["reservation_trial"];
        assert_eq!(trial["window_us"], 240_000_000);
        assert_eq!(trial["status"], "recording");
        assert_eq!(trial["continuous"]["eligible"], 14_400);
        let n = if plan.control { 0 } else { 4800 };
        assert_eq!(trial["continuous"]["reserved"], n * 3);
        assert_eq!(trial["continuous"]["images"], serde_json::json!([n, n, n]));
        arms.push(trial["mode"].as_str().unwrap().to_owned());
        if run == 1 {
            choice = plan.resume(status).unwrap();
        } else {
            assert_eq!(plan.resume(status), None);
            r.open();
            assert_eq!(r.menu.overlay().comparison_status, Idle);
        }
        for file in files {
            std::fs::remove_file(file).unwrap();
        }
        std::fs::remove_dir(path).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }
    arms.sort();
    assert_eq!(arms, ["always_reserve", "normal_acquire"]);
}

#[test]
fn extreme_menu_cancels_before_or_during_capture_and_failed_save_never_reconnects() {
    use ComparisonStatus::*;
    let size = Size::new(1280, 720);
    let mut snapshot = StreamSnapshot::default();
    snapshot.pipeline.first_present = Some(Duration::ZERO);
    let runtime = RuntimeMetadata::switch(bench::OperationMode::Handheld);
    for cancel_at in [Some(0), Some(1), None] {
        let mut settings = Settings::default();
        sweep::Launch::ExtremeRecovery.apply(&mut settings.stream);
        let mut r = Rig::new(settings);
        // A regular file cannot contain the benchmarks directory.
        r.menu
            .configure("App", &std::env::current_exe().unwrap(), (1280, 720));
        r.menu.renderer_opened(true, false, size, size);
        r.menu.arm_extreme(1, false);
        if cancel_at != Some(0) {
            r.menu.observe_dashboard(0, &snapshot, &runtime);
            r.menu
                .capture_present([0; 9], Some(false), true, None, None, &Default::default());
            r.menu
                .capture_delay_evidence(&crate::presentation_delay::PresentationDelay::new(
                    60, 6000,
                ));
            r.menu.observe_dashboard(19_650, &snapshot, &runtime);
            assert_eq!(
                r.menu.overlay().comparison_status,
                ExtremeRunning {
                    run: 1,
                    remaining: 221
                }
            );
        }
        if cancel_at.is_some() {
            r.open();
            r.press(B);
            r.menu.observe_dashboard(241_000, &snapshot, &runtime);
            assert_eq!(
                r.menu.overlay().comparison_status,
                ExtremeCancelled { run: 1 }
            );
            assert!(r.menu.worker.is_none());
            assert!(!r.menu.model.benchmark.running());
            assert!(r.menu.capture.active.is_none());
        } else {
            r.menu.observe_dashboard(240_000, &snapshot, &runtime);
            assert_eq!(r.menu.overlay().comparison_status, ExtremeSaving { run: 1 });
            r.wait_job();
            assert_eq!(r.menu.overlay().comparison_status, ExtremeFailed { run: 1 });
        }
        assert!(r.menu.extreme_trial().is_none());
    }
}

#[test]
fn display_sweep_twenty_starts_measure_video_and_persist_before_reset() {
    use sweep::Launch::*;
    for (choice, expected) in [
        (
            Starts40,
            ComparisonStatus::StartsSaved {
                saved: 20,
                delayed: 2,
            },
        ),
        (
            RecoveryReference,
            ComparisonStatus::StartsSaved {
                saved: 20,
                delayed: 3,
            },
        ),
        (
            Recovery40,
            ComparisonStatus::StartsSaved {
                saved: 20,
                delayed: 3,
            },
        ),
        (
            Requested,
            ComparisonStatus::StartsSaved {
                saved: 20,
                delayed: 2,
            },
        ),
        (
            RequestedResume(2),
            ComparisonStatus::BothSaved {
                reference: 2,
                stress: 2,
            },
        ),
    ] {
        run_bank(choice, expected);
    }
}

fn run_bank(choice: sweep::Launch, expected: ComparisonStatus) {
    let mut settings = Settings::default();
    choice.apply(&mut settings.stream);
    settings.show_fps = true;
    settings.fps_position = Some(1);
    let mut rig = Rig::new(settings);
    let dir = std::env::temp_dir().join(format!(
        "aria-repeat-{}-{}",
        std::process::id(),
        Search::first().id
    ));
    rig.menu.configure("App", &dir, (1280, 720));
    // The picker must work even when private Performance rows are absent.
    rig.menu.model.caps.drain_test = !cfg!(feature = "switch-display-sweep");
    assert!(rig.menu.image_wakeup_allowed());
    let wakeup = choice != sweep::Launch::RecoveryReference;
    rig.menu.start_display_monitor(choice);
    assert_eq!(rig.menu.image_wakeup_allowed(), wakeup);
    let mut snapshot = StreamSnapshot::default();
    snapshot.pipeline.first_present = Some(Duration::ZERO);
    snapshot.queue.pacing = Some(rig.menu.effective_pacing());
    for pass in 1..=20 {
        let base = pass * 90_000;
        let frame = pass as i32 * 10000;
        let late = pass == 3;
        let early = pass == 2;
        let controller_only = choice.recovery_test() && pass == 4;
        let extended = early || late || controller_only;
        // The previous session-wide first_present must not start this clock.
        assert_eq!(rig.menu.image_wakeup_allowed(), wakeup);
        rig.menu.observe(base, &snapshot, &Default::default());
        rig.menu
            .observe(base + 6000, &snapshot, &Default::default());
        assert!(!rig.menu.drain_recording());
        rig.menu
            .renderer_opened(true, false, Size::new(1280, 720), Size::new(1280, 720));
        assert!(!rig.menu.search_boundary(frame, (base + 6250) * 1000));
        let start = base + 6500;
        rig.menu.observe(start, &snapshot, &Default::default());
        assert_eq!(rig.menu.image_wakeup_allowed(), wakeup);
        assert_eq!(rig.menu.testing_recovery(), choice.recovery_test());
        assert_eq!(rig.menu.recovery_trace_clean(), choice.recovery_test());
        if choice == sweep::Launch::RecoveryReference {
            use crate::presentation_delay::{PresentationDelay, ReserveTrial};
            let mut detector = PresentationDelay::new(60, 6000);
            detector.evidence.reservation_trial = Some(ReserveTrial::new(false).report());
            rig.menu.capture_delay_evidence(&detector);
        }
        assert!(rig.menu.drain_recording());
        assert!(!rig.menu.suppress_overlay());
        assert!(matches!(rig.menu.overlay().comparison_status,
        ComparisonStatus::StartsRunning { attempt, bank, remaining: 15, .. } if attempt as u64 == pass && bank == match choice {
            sweep::Launch::Requested => 1,
            sweep::Launch::RequestedResume(_) => 2,
            _ => 0,
        }));
        let mut hud = crate::hud::Hud::default();
        let mode = artemis_display::Mode::Handheld;
        assert!(hud.update_video(mode, rig.menu.overlay(), 0, true));
        assert!(hud.draw(None).is_some());
        let [_, _, width, height] = hud.standalone_region().unwrap();
        assert!(width <= 360 && height <= 148);
        assert!(!hud.update_video(mode, rig.menu.overlay(), 0, true));
        assert_eq!(rig.menu.trace_pump(), Some(true));
        let rows = |delayed: bool, offset: i64| {
            (0..180i64)
                .map(move |n| {
                    let mut r = [0i64; 20];
                    r[0] = n + 1 + offset;
                    r[1] = i64::from(frame) + n + offset;
                    r[2] = 1;
                    // Pair 1/2 must qualify even though image 2 appeared.
                    r[4] = if delayed { 1 + n % 2 } else { n % 3 };
                    r[8] = 1_000_000 + (n + offset) * 320_000;
                    if n % 60 == 0 {
                        r[16] = r[8];
                        r[17] = r[8] * 32;
                        r[18] = r[8];
                    }
                    if n % 6 == 1 {
                        r[14] = r[8] * 32 + if delayed { 19_660_800 } else { 245_760 };
                        r[15] = r[14] + 614400;
                    }
                    r
                })
                .collect::<Vec<_>>()
        };
        rig.menu.capture_startup(0, &rows(early, 0));
        for row in rows(late, 180) {
            rig.menu.capture_gpu(row);
        }
        let omission_id = frame + 360;
        let omission_us = (start + 6000) * 1000;
        if controller_only {
            rig.menu.capture_auto_omission(omission_id, omission_us);
        }
        // Only the two new modes keep recovery data. A controller-only
        // trigger still extends the pass without editing the passive marks.
        rig.menu.capture_recovery_stats(
            crate::presentation_delay::Stats {
                detected: controller_only,
                skipped: u8::from(controller_only),
                baseline_us: controller_only.then_some(46_000),
                recent_us: controller_only.then_some(29_000),
                reason: if controller_only {
                    "first_skip"
                } else {
                    "watching"
                },
            },
            true,
        );
        rig.menu
            .observe(start + 14750, &snapshot, &Default::default());
        assert!(rig.menu.drain_recording());
        rig.menu
            .observe(start + 15000, &snapshot, &Default::default());
        assert_eq!(rig.menu.drain_recording(), extended);
        let elapsed = if extended {
            rig.menu
                .observe(start + 60000, &snapshot, &Default::default());
            60000
        } else {
            15000
        };
        assert!(!rig.menu.suppress_overlay());
        rig.now = start + elapsed;
        rig.wait_job();
        let saved = std::fs::read_dir(dir.join("benchmarks"))
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect::<Vec<_>>();
        assert_eq!(saved.len(), pass as usize);
        let path = saved
            .iter()
            .find(|p| {
                p.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .contains(&format!("_{pass}_"))
            })
            .unwrap();
        let json: serde_json::Value =
            serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        assert_eq!(json["capture_ms"], elapsed);
        assert_eq!(json["warmup_ms"], 0);
        let search = &json["runs"][0]["drain"]["probe"]["search"];
        assert_eq!(search["attempt"], pass);
        assert_eq!(search["sweep"]["starts"]["delayed"], early || late);
        assert_eq!(search["sweep"]["events"].as_array().unwrap().len(), 0);
        let trial = &json["runs"][0]["gpu_recovery"]["renderer_history"]["reservation_trial"];
        if choice == sweep::Launch::RecoveryReference {
            assert_eq!(trial["mode"], "phase_reserve");
            assert_eq!(trial["status"], "waiting_for_failed_verification");
            assert!(trial["image"].is_null());
        } else {
            assert!(trial.is_null());
        }
        let watch = &search["sweep"]["starts"];
        if choice.recovery_test() {
            assert_eq!(
                watch["bank"],
                if choice == sweep::Launch::RecoveryReference {
                    "recovery_reference"
                } else {
                    "recovery_40"
                }
            );
            let recovery = &watch["recovery"];
            assert_eq!(recovery["startup_animation_enabled"], true);
            assert_eq!(recovery["image_wakeup_enabled"], wakeup);
            assert_eq!(recovery["skipped"], u8::from(controller_only));
            assert_eq!(recovery["detected"], controller_only);
            if controller_only {
                assert_eq!(recovery["baseline_us"], 46_000);
                assert_eq!(recovery["recent_us"], 29_000);
                assert_eq!(recovery["reason"], "first_skip");
                assert_eq!(
                    json["runs"][0]["auto_omissions"],
                    serde_json::json!([[omission_id, omission_us]])
                );
            }
        } else {
            assert!(watch.get("recovery").is_none());
        }
        assert_eq!(
            rig.menu.search_boundary(frame + 4700, rig.now * 1000),
            pass < 20
        );
    }
    assert!(!rig.menu.suppress_overlay());
    assert_eq!(rig.menu.overlay().comparison_status, expected);
    assert!(rig.menu.image_wakeup_allowed());
    let mut hud = crate::hud::Hud::default();
    for t in [0, 30_000] {
        hud.observe(t, &Default::default());
        hud.update_video(artemis_display::Mode::Handheld, rig.menu.overlay(), 0, true);
        assert!(hud.draw(None).is_some());
    }
    rig.menu.show(Page::Quick);
    assert_eq!(rig.menu.overlay().comparison_status, ComparisonStatus::Idle);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn display_sweep_reconnect_requires_fresh_video_and_saved_results() {
    use sweep::Launch::*;
    for (choice, valid, expected) in [
        (Check, false, ComparisonStatus::CheckFailed),
        (
            Check,
            true,
            ComparisonStatus::StartsSaved {
                saved: 1,
                delayed: 0,
            },
        ),
        (CheckResume, true, ComparisonStatus::Reconnected),
    ] {
        let mut settings = Settings::default();
        choice.apply(&mut settings.stream);
        assert_eq!(
            settings.stream.bitrate_kbps,
            if choice == Check { 12_500 } else { 40_000 }
        );
        let mut rig = Rig::new(settings);
        let dir = std::env::temp_dir().join(format!(
            "aria-check-{}-{}",
            std::process::id(),
            Search::first().id
        ));
        rig.menu.configure("App", &dir, (1280, 720));
        rig.menu.model.caps.drain_test = true;
        rig.menu.start_display_monitor(choice);
        let mut snapshot = StreamSnapshot::default();
        snapshot.pipeline.first_present = Some(Duration::ZERO);
        snapshot.queue.pacing = Some(rig.menu.effective_pacing());
        rig.menu
            .renderer_opened(true, false, Size::new(1280, 720), Size::new(1280, 720));
        assert!(!rig.menu.search_boundary(1, 0));
        rig.menu.observe(100, &snapshot, &Default::default());
        if valid {
            for i in 1..=900 {
                let mut row = [0; 9];
                row[0] = i;
                row[4] = i * 16_666;
                rig.menu
                    .capture_present(row, Some(false), true, None, None, &Default::default());
            }
        }
        rig.menu.observe(15100, &snapshot, &Default::default());
        rig.now = 15100;
        rig.wait_job();
        assert_eq!(rig.menu.overlay().comparison_status, expected);
        assert!(!rig.menu.search_boundary(901, 15_100_000));
        assert_eq!(
            choice.resume(expected),
            (choice == Check && valid).then_some(CheckResume)
        );
        assert_eq!(
            std::fs::read_dir(dir.join("benchmarks")).unwrap().count(),
            1
        );
        std::fs::remove_dir_all(dir).unwrap();
    }
    for status in [
        ComparisonStatus::Failed,
        ComparisonStatus::Cancelled,
        ComparisonStatus::DrainSaving,
        ComparisonStatus::StartsSaved {
            saved: 19,
            delayed: 1,
        },
    ] {
        assert_eq!(Requested.resume(status), None);
        assert_eq!(Check.resume(status), None);
    }
    assert_eq!(
        Requested.resume(ComparisonStatus::StartsSaved {
            saved: 20,
            delayed: 7
        }),
        Some(RequestedResume(7))
    );
}

#[test]
fn display_sweep_passive_pair_has_no_resets_or_experimental_actions() {
    for choice in [sweep::Launch::Reproduce, sweep::Launch::Reference] {
        let mut settings = Settings::default();
        settings.global.show_performance_tab = true;
        choice.apply(&mut settings.stream);
        let mut rig = Rig::new(settings);
        rig.menu
            .configure("App", &std::env::temp_dir(), (1280, 720));
        rig.menu.model.caps.drain_test = true;
        rig.menu.start_display_monitor(choice);
        let s = rig.menu.display_sweep().unwrap();
        assert_eq!(s.mode, "baseline");
        assert_eq!(s.duration_ms(), 54_000);
        assert!(s.next(1).is_none());
        assert!(choice.passive());
        assert_eq!(s.arm, sweep::Arm::Observe);
    }
}

#[test]
fn display_sweep_serializes_adaptive_start_and_seventeen_resets() {
    let mut settings = Settings::default();
    settings.global.show_performance_tab = true;
    settings.stream.fps = 60;
    let mut rig = Rig::new(settings);
    let dir = std::env::temp_dir().join(format!(
        "aria-display-sweep-{}-{}",
        std::process::id(),
        Search::first().id
    ));
    rig.menu.configure("App", &dir, (1280, 720));
    rig.menu.model.caps.drain_test = true;
    rig.menu.start_display_sweep(Default::default(), true);
    let mut counts = Vec::new();
    for pass in 0..18i64 {
        let mut arm = rig.menu.display_sweep().unwrap().arm;
        if pass == 0 {
            assert_eq!(arm, sweep::Arm::Observe);
        }
        let duration = rig.menu.display_sweep().unwrap().duration_ms();
        rig.menu
            .renderer_opened(true, false, Size::new(1280, 720), Size::new(1280, 720));
        let mut s = StreamSnapshot::default();
        s.pipeline.first_present = Some(Duration::ZERO);
        s.queue.pacing = Some(rig.menu.effective_pacing());
        let mut skips = 0;
        let mut draws = 0;
        let mut reservations = 0;
        let mut paced = 0;
        let mut rows = 0;
        let mut last_skip = 0;
        for step in 0..=(duration + 5000) / 250 {
            assert!(rig.menu.suppress_overlay() && !rig.menu.visible());
            rig.now = pass as u64 * 80_000 + step * 250;
            rig.menu.observe(rig.now, &s, &Default::default());
            if step == (duration + 5000) / 250 {
                break;
            }
            for j in 0..15 {
                let frame = pass * 10000 + step as i64 * 15 + j + 1;
                let t = frame * 1_000_000 / 60;
                if step < 20 {
                    let sweep = rig.menu.display_sweep().unwrap();
                    if frame % 10000 == 1 && sweep.first_offset().is_some() {
                        sweep.delayed(frame, t, 8333, true);
                    }
                    sweep.pace_start(|| {
                        paced += 1;
                        8000
                    });
                    sweep.startup_draw(frame, t);
                    for _ in 0..sweep.redraw_count(frame) {
                        sweep.redrawn(frame);
                        draws += 1;
                    }
                    sweep.startup_presented(frame, t);
                    if sweep.reserve_due(frame, false) {
                        sweep.reserved(2);
                        reservations += 1;
                    }
                    rig.menu.search_boundary(frame as i32, (t + 300) as u64);
                    continue;
                }
                let mut r = [0; 20];
                r[0] = frame;
                r[1] = frame - 3;
                r[2] = 1;
                r[4] = frame % 2;
                r[8] = 1_000_000 + frame * 320_000;
                r[11] = r[8] + 3840;
                r[13] = r[8] + 768000;
                if frame % 60 == 0 {
                    r[16] = r[8];
                    r[17] = r[8] * 32;
                    r[18] = r[8] + 2;
                }
                if frame % 6 == 1 {
                    let lag = [32000, 21000, 5000][skips];
                    r[14] = r[8] * 32 + lag * 6144 / 10;
                    r[15] = r[14] + 614400;
                }
                rig.menu.capture_gpu(r);
                let c = drain::Candidate {
                    frame,
                    submitted_us: t - 8000,
                    decoded_us: t - 5000,
                    selected_us: t,
                    prepared: true,
                };
                if rig.menu.drain_selection(c, || (150, 50)) {
                    assert!(t - last_skip >= 10_000_000);
                    last_skip = t;
                    skips += 1;
                    continue;
                }
                let sweep = rig.menu.display_sweep().unwrap();
                for _ in 0..sweep.redraw_count(frame) {
                    sweep.redrawn(frame);
                    draws += 1;
                    if sweep.reserve_due(frame, true) {
                        sweep.reserved(2);
                        reservations += 1;
                    }
                }
                sweep.burst(frame, t);
                if sweep.reserve_due(frame, false) {
                    sweep.reserved(2);
                    reservations += 1;
                }
                arm = sweep.arm;
                rig.menu.capture_present(
                    [frame, t - 8000, t - 5000, t, t + 300, 0, 0, 0, 0],
                    Some(false),
                    true,
                    None,
                    Some(3),
                    &Default::default(),
                );
                rows += 1;
                assert!(rig.menu.drain_repeat().is_none());
            }
        }
        let result = (skips, draws, reservations, paced);
        use sweep::Arm::*;
        if pass == 0 {
            assert_eq!(arm, Reserve);
        }
        assert_eq!(
            result,
            match arm {
                Reserve if pass == 0 => (2, 1, 1, 0),
                Reserve => (0, 0, 1, 0),
                Reserve3 => (0, 0, 3, 0),
                Reserve10 => (0, 0, 10, 0),
                Reserve60 => (0, 0, 60, 0),
                StartupReserve => (0, 0, 8, 0),
                Control | DelayedStart => (0, 0, 0, 0),
                Observe => panic!("missed baseline"),
                Redraw | StartupRedraw => (0, 1, 0, 0),
                Double => (0, 2, 0, 0),
                Triple => (0, 3, 0, 0),
                DoubleReserve => (0, 2, 1, 0),
                RedrawReserve => (0, 1, 1, 0),
                Drain => (2, 0, 0, 0),
                DrainRedraw => (2, 1, 0, 0),
                DrainReserve => (2, 0, 1, 0),
                PacedStart => (0, 0, 0, 7),
            },
            "{arm:?}"
        );
        counts.push((rows, arm));
        rig.wait_job();
        assert_eq!(
            rig.menu
                .search_boundary((pass * 10000 + 5000) as i32, rig.now * 1000),
            pass < 17
        );
    }
    assert!(!rig.menu.drain_active() && !rig.menu.suppress_overlay());
    let files = std::fs::read_dir(dir.join("benchmarks"))
        .unwrap()
        .filter(|f| f.as_ref().unwrap().path().extension().unwrap() == "json")
        .collect::<Vec<_>>();
    assert_eq!(files.len(), 18);
    for file in files {
        let path = file.unwrap().path();
        assert!(path
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("display_sweep_"));
        let data: serde_json::Value =
            serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        let run = &data["runs"][0];
        let search = &run["drain"]["probe"]["search"];
        let idx = search["attempt"].as_u64().unwrap() as usize - 1;
        let (rows, arm) = counts[idx];
        assert_eq!(run["presented"].as_array().unwrap().len(), rows);
        assert_eq!(search["sweep"]["arm"], serde_json::to_value(arm).unwrap());
        assert!(search["sweep"]["events"]
            .as_array()
            .unwrap()
            .iter()
            .all(|e| e["completed"] == true));
        if idx > 0 {
            assert_eq!(search["transition"].as_array().unwrap().len(), 6);
        }
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn extreme_repeated_starts_require_twelve_confirmed_exports() {
    use ComparisonStatus::*;
    let mut launch = sweep::Launch::ExtremeStarts;
    let mut controls = 0;
    for number in 1..=12 {
        let plan = launch.extreme_run().unwrap().unwrap();
        assert_eq!((plan.number, plan.total, plan.seconds), (number, 12, 240));
        controls += u8::from(plan.control);
        assert_eq!(plan.resume(ExtremeFailed { run: number }), None);
        assert_eq!(plan.resume(ExtremeCancelled { run: number }), None);
        assert_eq!(plan.resume(ExtremeSaved { run: number + 1 }), None);
        let next = plan.resume(ExtremeSaved { run: number });
        if number == 12 {
            assert_eq!(next, None);
        } else {
            launch = next.unwrap();
            assert_ne!(launch.extreme_run().unwrap().unwrap().control, plan.control);
            assert!(launch.countdown(Duration::ZERO).unwrap().rows[0]
                .label
                .contains(&format!("{}/12", number + 1)));
        }
    }
    assert_eq!(controls, 6);
}

#[test]
fn extreme_endurance_keeps_one_renderer_across_ten_confirmed_exports() {
    check_endurance(sweep::Launch::ExtremeEndurance, 10, "extreme");
}

#[test]
fn low_endurance_saves_four_segments_before_restarting_without_a_reservation_trial() {
    let plan = sweep::ExtremeRun::low_endurance().unwrap();
    check_endurance(sweep::Launch::ExtremeResume(plan), 4, "low");
}

fn check_endurance(launch: sweep::Launch, parts: u64, kind: &str) {
    use ComparisonStatus::*;
    let size = Size::new(1280, 720);
    let mut snapshot = StreamSnapshot::default();
    snapshot.pipeline.first_present = Some(Duration::ZERO);
    let runtime = RuntimeMetadata::switch(bench::OperationMode::Handheld);
    let plan = launch.extreme_run().unwrap().unwrap();
    let mut settings = Settings::default();
    launch.apply(&mut settings.stream);
    let mut r = Rig::new(settings);
    let dir = std::env::temp_dir().join(format!("artemis-endurance-{kind}-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    r.menu.configure("App", &dir, (1280, 720));
    r.menu.renderer_opened(true, false, size, size);
    r.menu.arm_extreme_plan(plan);
    r.menu.capture_queue(
        3,
        Default::default(),
        true,
        plan.startup_override().unwrap_or(false),
    );
    r.menu.observe_dashboard(0, &snapshot, &runtime);
    let delay = crate::presentation_delay::PresentationDelay::new(60, 6000);
    for part in 1..=parts {
        let end = part * 180_000;
        assert_eq!(r.menu.trace_pump(), Some(part == 1));
        r.menu.capture_delay_evidence(&delay);
        r.menu.capture_present(
            [part as i64; 9],
            Some(false),
            true,
            None,
            None,
            &Default::default(),
        );
        r.menu.observe_dashboard(end - 250, &snapshot, &runtime);
        r.menu.observe_dashboard(end, &snapshot, &runtime);
        for _ in 0..2500 {
            r.menu.observe_dashboard(end, &snapshot, &runtime);
            if r.menu.worker.is_none() {
                break;
            }
            thread::sleep(Duration::from_millis(2));
        }
        assert!(r.menu.worker.is_none());
        if part < parts {
            assert_eq!(
                r.menu.model.comparison_status,
                ExtremeRunning {
                    run: 1,
                    remaining: parts * 180 - end / 1000
                }
            );
        } else {
            assert_eq!(r.menu.model.comparison_status, ExtremeSaved { run: 1 });
            let next = plan
                .resume(r.menu.model.comparison_status)
                .unwrap()
                .extreme_run()
                .unwrap()
                .unwrap();
            assert_eq!(
                (next.number, next.seconds, next.control),
                (2, parts * 180, !plan.control)
            );
        }
        let path = dir.join("benchmarks");
        let files: Vec<_> = std::fs::read_dir(&path)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        assert_eq!(files.len(), 2);
        let json = files
            .iter()
            .find(|p| p.extension().unwrap() == "json")
            .unwrap();
        let data: serde_json::Value =
            serde_json::from_slice(&std::fs::read(json).unwrap()).unwrap();
        assert_eq!(data[format!("{kind}_segment")], part);
        assert_eq!(data["elapsed_ms"], 180_000);
        assert_eq!(data[format!("{kind}_seconds")], parts * 180);
        if kind == "low" {
            assert_eq!(data["low_run"], 1);
            assert_eq!(data["low_total"], 4);
            assert_eq!(
                data["queue_settings"]["early_image_acquisition"],
                !plan.control
            );
            assert!(data["gpu_recovery"]["renderer_history"]["reservation_trial"].is_null());
            assert!(data["extreme_run"].is_null());
        }
        for f in files {
            std::fs::remove_file(f).unwrap();
        }
    }
    std::fs::remove_dir(dir.join("benchmarks")).unwrap();
    std::fs::remove_dir(dir).unwrap();
}
