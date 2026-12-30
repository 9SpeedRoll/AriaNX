use super::Probe;
use crate::controls::{
    drain::Candidate,
    sweep::{Arm, Baseline, Sweep},
    Search,
};

fn probe(count: u64) -> Probe {
    let mut search = Search::first();
    search.rotation = true;
    search.sweep = Some(Sweep::adaptive([count; 3]));
    let mut p = Probe::new();
    p.search = Some(search);
    p
}

fn sweep(p: &Probe) -> &Sweep {
    p.search.as_ref().unwrap().sweep.as_ref().unwrap()
}

#[test]
#[ignore = "Requires the two Alpha 23 severe USB and two Alpha 28 Wi-Fi captures"]
fn display_sweep_repeat_starts_hardware_replay() {
    let dist = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../dist");
    for (file, expected) in [
        (
            "a23test4/backlog_search_1798365349497_1_1798365396827.json",
            true,
        ),
        (
            "a23test4/backlog_search_1798365426809_1_1798365474009.json",
            true,
        ),
        // Stock redraw at 70. The 32 ms wait is in the startup prefix.
        (
            "a28t4/ftp122/display_sweep_1798527019360_1_1798527081013.json",
            true,
        ),
        (
            "a28t4/ftp122/display_sweep_1798527410011_1_1798527469870.json",
            false,
        ),
    ] {
        let data: serde_json::Value =
            serde_json::from_slice(&std::fs::read(dist.join(file)).unwrap()).unwrap();
        let d = &data["runs"][0]["drain"];
        let mut p = probe(0);
        p.search.as_mut().unwrap().sweep = Some(Sweep::starts(1, 0));
        let mut origin = None;
        let intervention = d["probe"]["events"][0]["frame"]
            .as_i64()
            .unwrap_or(i64::MAX);
        for row in [&d["probe"]["search"]["startup_gpu"], &d["gpu"]]
            .into_iter()
            .filter_map(|v| v.as_array())
            .flatten()
        {
            let g: [i64; 20] = serde_json::from_value(row.clone()).unwrap();
            if g[1] >= intervention || g[13] - *origin.get_or_insert(g[8]) > 15 * 19_200_000 {
                break;
            }
            p.observe(&g);
        }
        let s = sweep(&p);
        println!(
            "{} {:?} {} {}",
            file,
            s.baseline,
            s.status,
            serde_json::to_string(&s.starts).unwrap()
        );
        assert_eq!(s.duration_ms(), if expected { 60_000 } else { 15_000 });
        if expected {
            assert_eq!(s.baseline, Baseline::Severe);
        }
    }
}

#[test]
fn sweep_end_requires_twelve_recent_matched_returns_and_valid_retirement() {
    let mut p = probe(0);
    let mut shown = Vec::new();
    for i in 1..=14 {
        let frame = i * 6;
        let t = i * 100_000;
        let mut g = [0; 20];
        g[1] = frame;
        g[2] = 1;
        g[8] = t * 192 / 10;
        g[11] = g[8] + 9_600; // 500 us from submission to Present return
        g[13] = g[8] + if i == 14 { 614_400 } else { 652_800 }; // 32 or 34 ms
        g[16] = g[8] - 10;
        g[17] = g[8] * 32 + 12_345;
        g[18] = g[8] + 10;
        g[14] = g[17] + 19_660_800; // 32 ms wait
        g[15] = g[14] + 614_400; // 1 ms draw
        p.observe(&g);
        shown.push([frame, t - 7000, t - 5000, t - 800, t, 0, 0, 0, 0]);
        let expected = matches!(i, 12 | 13).then_some([39_500; 12]);
        assert_eq!(p.state.end_window(&shown, t + 20_000), expected);
        if i == 13 {
            assert!(p.state.end_window(&shown, t + 1_000_000).is_none());
            let mut missing = shown.clone();
            missing.remove(4);
            assert!(p.state.end_window(&missing, t + 20_000).is_none());
            shown[4][8] = 1;
            assert!(p.state.end_window(&shown, t + 20_000).is_none());
            shown[4][8] = 0;
        }
    }
}

struct Capture {
    shown: Vec<[i64; 9]>,
    gpu: Vec<[i64; 20]>,
    events: Vec<serde_json::Value>,
}

impl Capture {
    fn open(file: &str) -> Self {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../dist")
            .join(file);
        let mut data: serde_json::Value =
            serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        let run = &mut data["runs"][0];
        Self {
            shown: serde_json::from_value(run["presented"].take()).unwrap(),
            gpu: serde_json::from_value(run["drain"]["gpu"].take()).unwrap(),
            events: serde_json::from_value(run["drain"]["probe"]["events"].take()).unwrap(),
        }
    }
}

#[test]
#[ignore = "Requires local Alpha 23 Test 4 USB recordings"]
fn display_sweep_usb_replay() {
    for file in [
        "a23test4/backlog_search_1798365349497_1_1798365396827.json",
        "a23test4/backlog_search_1798365426809_1_1798365474009.json",
    ] {
        let Capture { shown, gpu, events } = Capture::open(file);
        assert_eq!(events.len(), 2);
        // Replay the two actual decision points. Only include GPU work that
        // retired by the preceding fresh return. The reservation alternative
        // stops at the first decision since the recording contains a skip.
        for (count, arm) in [(0, Arm::Reserve), (2, Arm::Drain)] {
            let mut p = probe(count);
            let mut retired = gpu.iter().peekable();
            let mut previous = None;
            for e in &events {
                let frame = e["frame"].as_i64().unwrap();
                let selected_us = e["selected_us"].as_i64().unwrap();
                let cut = gpu.iter().find(|g| g[1] == frame - 1).unwrap()[11];
                while retired.peek().is_some_and(|g| g[13] <= cut) {
                    p.observe(retired.next().unwrap());
                }
                let before = &shown[..shown.partition_point(|r| r[0] < frame)];
                let mut ages = p.state.end_window(before, selected_us).unwrap();
                ages.sort_unstable();
                let median = (ages[5] + ages[6]) / 2;
                println!("{file} {arm:?} frame {frame} assembly to GPU end {median} us");
                if let Some(first) = previous {
                    assert!((12_000..=20_000).contains(&(first - median)));
                } else {
                    assert!((40_000..=50_000).contains(&median));
                }
                previous = Some(median);
                let c = Candidate {
                    frame,
                    selected_us,
                    submitted_us: 0,
                    decoded_us: 0,
                    prepared: true,
                };
                assert_eq!(p.choose(before, c), arm == Arm::Drain);
                assert_eq!(sweep(&p).baseline, Baseline::Severe);
                assert_eq!(sweep(&p).arm, arm);
                let saved = serde_json::to_value(sweep(&p)).unwrap();
                let last = saved["events"].as_array().unwrap().last().unwrap();
                assert_eq!(last["median_end_us"], median);
                assert_eq!(last["frame"], frame);
                if arm == Arm::Reserve {
                    assert!(sweep(&p).reserve_due(frame, false));
                    break;
                }
                p.omitted(0, 0);
                assert!(p.state.end_window(before, selected_us).is_none());
            }
        }
    }
}

#[test]
#[ignore = "Requires local Alpha 23 Test 5 USB and Test 9 Wi-Fi recordings"]
fn display_sweep_usb_replay_and_wifi_baselines() {
    for (folder, prefix, range) in [
        ("a23test5", "backlog_search_1798366215788", 1..=14),
        ("a23test9", "wifi_rotation_1798368811122", 1..=5),
    ] {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../dist")
            .join(folder);
        for attempt in range {
            let pattern = format!("{prefix}_{attempt}_");
            let path = std::fs::read_dir(&dir)
                .unwrap()
                .map(|e| e.unwrap().file_name().into_string().unwrap())
                .find(|name| name.starts_with(&pattern) && name.ends_with(".json"))
                .unwrap();
            let Capture {
                mut shown,
                gpu,
                events,
            } = Capture::open(&format!("{folder}/{path}"));
            // The original skip has no fresh return. Replay that candidate
            // at its exact selection time, but never feed any later evidence.
            if let Some(e) = events.first().filter(|e| e["action"] == "drain") {
                let frame = e["frame"].as_i64().unwrap();
                shown.truncate(shown.partition_point(|r| r[0] < frame));
                let t = e["selected_us"].as_i64().unwrap();
                shown.push([frame, 0, 0, t, 0, 0, 0, 0, 0]);
            }
            let mut p = probe(0);
            let mut retired = gpu.iter().peekable();
            for (i, r) in shown.iter().enumerate().skip(1) {
                // Test 9's earliest intervention is at 8 seconds.
                if r[3] - shown[0][4] >= 8_000_000 {
                    break;
                }
                let Some(prev) = gpu.iter().find(|g| g[1] == shown[i - 1][0] && g[2] == 1) else {
                    continue;
                };
                while retired.peek().is_some_and(|g| g[13] <= prev[11]) {
                    p.observe(retired.next().unwrap());
                }
                let c = Candidate {
                    frame: r[0],
                    submitted_us: r[1],
                    decoded_us: r[2],
                    selected_us: r[3],
                    prepared: true,
                };
                assert!(!p.choose(&shown[..i], c));
                if sweep(&p).reserve_due(c.frame, false) {
                    break;
                }
            }
            let expected = match (folder, attempt) {
                ("a23test5", 1) => Baseline::Rotating,
                ("a23test5", 7 | 12 | 14) => Baseline::Low,
                ("a23test5", _) | ("a23test9", 3) => Baseline::Moderate,
                _ => Baseline::Low,
            };
            println!("{path} {:?}", sweep(&p).baseline);
            assert_eq!(sweep(&p).baseline, expected);
            let arm = if expected == Baseline::Rotating {
                Arm::Observe
            } else {
                Arm::Reserve
            };
            assert_eq!(sweep(&p).arm, arm);
        }
    }
}
