use super::*;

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
        rig.menu.start_display_monitor();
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
