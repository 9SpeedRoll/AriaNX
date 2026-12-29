use super::*;

fn sample(i: i64, lead: i64) -> Sample {
    let selected_ns = (100 + i) * PERIOD;
    Sample {
        decoded_ns: selected_ns - lead,
        selected_ns,
        acquire_us: 5_000,
        rtp: (i as u32).wrapping_mul(1500).wrapping_sub(3000),
    }
}

fn feed(f: &mut Feedback, mut make: impl FnMut(i64) -> Sample) -> Vec<Message> {
    (0..=210).filter_map(|i| f.observe(make(i))).collect()
}

#[test]
fn restrict_to_latency_profiles_at_sixty() {
    for fps in [30, 45, 60, 90, 120, 144] {
        for p in [
            Pacing::Extreme,
            Pacing::LowLatency,
            Pacing::Balanced,
            Pacing::Adaptive,
        ] {
            assert_eq!(
                Feedback::eligible(p, fps),
                fps == 60 && matches!(p, Pacing::Extreme | Pacing::LowLatency)
            );
        }
    }
}

#[test]
fn sixty_fps_feedback_requalifies_after_a_stall_and_sparse_updates() {
    // A 60 fps stream on a 60 Hz display can report even if the host
    // has no faster source pictures to choose from.
    assert!(Feedback::eligible(Pacing::Extreme, 60));
    let qualify = |f: &mut Feedback, start| {
        for i in start..start + 180 {
            assert_eq!(f.observe(sample(i, 11_500_000)), None);
        }
        assert!(matches!(
            f.observe(sample(start + 180, 11_500_000)),
            Some(Message::Report { samples: 30, .. })
        ));
    };
    let mut f = Feedback::new();
    qualify(&mut f, 0);
    // Five skipped pictures, then one update per second. The return
    // to smooth motion must earn all six windows again.
    assert_eq!(f.observe(sample(186, 11_500_000)), Some(Message::Release));
    assert_eq!(f.observe(sample(246, 11_500_000)), None);
    assert_eq!(f.observe(sample(306, 11_500_000)), None);
    qualify(&mut f, 307);
}

#[test]
fn report_twice_per_second_across_rtp_wrap_and_release_once() {
    let mut f = Feedback::new();
    for lead in [10_000_000, PERIOD - 3_000_000] {
        let reports = feed(&mut f, |i| sample(i, lead));
        assert_eq!(
            reports,
            vec![
                Message::Report {
                    samples: 30,
                    lead_ns: if lead > 10_000_000 {
                        -5_000_000
                    } else {
                        8_000_000
                    },
                    spread_ns: 0,
                };
                2
            ]
        );
        assert_eq!(f.reset(), Some(Message::Release));
        assert_eq!(f.reset(), None);
    }
}

#[test]
fn retain_late_samples_and_cluster_across_the_refresh_boundary() {
    let mut f = Feedback::new();
    f.active = true;
    f.slow_windows = START_WINDOWS;
    let reports = feed(&mut f, |i| {
        let mut s = sample(
            i,
            if i % 2 == 0 {
                PERIOD - 1_000_000
            } else {
                1_000_000
            },
        );
        s.selected_ns += if i % 3 == 0 { -25_000 } else { 25_000 };
        if i % 2 == 0 {
            s.acquire_us = 0;
        }
        s
    });
    assert_eq!(
        reports,
        vec![
            Message::Report {
                samples: 30,
                lead_ns: -3_475_000,
                spread_ns: 2_000_000,
            };
            7
        ]
    );
}

#[test]
fn reject_free_images_unstable_anchors_excess_jitter_and_mixed_rates() {
    for case in 0..6 {
        let mut f = Feedback::new();
        assert!(feed(&mut f, |i| {
            let mut s = sample(i, 14_000_000);
            match case {
                0 => s.acquire_us = 100,
                1 => s.selected_ns += (i % 3) * 2_000_000,
                2 => s.decoded_ns += (i % 2) * 7_000_000,
                3 => s.rtp = i as u32 * 2000,
                4 => s.rtp = i as u32 * 625,
                _ => s.decoded_ns = s.selected_ns - 5_000_000,
            }
            s
        })
        .is_empty());
    }
}

#[test]
fn stalls_reordered_frames_and_stale_windows_drop_the_old_lock() {
    for case in 0..5 {
        let mut f = Feedback::new();
        assert_eq!(feed(&mut f, |i| sample(i, 11_000_000)).len(), 2);
        let mut s = sample(211, 4_000_000);
        match case {
            0 => s = sample(242, 4_000_000),
            1 => s.rtp = sample(210, 0).rtp,
            2 => s.rtp = sample(209, 0).rtp,
            3 => s.decoded_ns -= 5 * PERIOD,
            _ => s.decoded_ns = s.selected_ns + 1,
        }
        assert_eq!(f.observe(s), Some(Message::Release));
        assert_eq!(f.observe(sample(212, 4_000_000)), None);
    }
}

#[test]
fn require_consecutive_slow_windows_and_only_tolerate_brief_loss_of_reference() {
    let mut f = Feedback::new();
    for i in 0..360 {
        let wait = if (151..=180).contains(&i) {
            5_000_000
        } else {
            11_000_000
        };
        assert_eq!(f.observe(sample(i, wait)), None);
    }
    assert!(matches!(
        f.observe(sample(360, 11_000_000)),
        Some(Message::Report { .. })
    ));
    for i in 361..=570 {
        let mut s = sample(i, 5_000_000);
        if !(421..=450).contains(&i) {
            s.acquire_us = 0;
        }
        match i {
            450 => assert!(matches!(f.observe(s), Some(Message::Report { .. }))),
            540 => assert_eq!(f.observe(s), Some(Message::Release)),
            _ => assert_eq!(f.observe(s), None),
        }
    }
}

// Captures contain local timing data and stay out of the repository.
#[test]
#[ignore = "Set ARTEMIS_PHASE_TRACES to Compare 4 JSON paths"]
fn replay_phase_reports() {
    use std::collections::HashMap;
    for path in std::env::split_paths(&std::env::var_os("ARTEMIS_PHASE_TRACES").unwrap()) {
        let data: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        for run in data["runs"].as_array().unwrap() {
            let name = run["preset"].as_str().unwrap();
            if !matches!(name, "Extreme" | "Low Latency") {
                continue;
            }
            let rtp: HashMap<_, _> = run["network_frames"]
                .as_array()
                .unwrap()
                .iter()
                .map(|row| (row[0].as_i64().unwrap(), row[1].as_u64().unwrap() as u32))
                .collect();
            let mut observer = Feedback::new();
            let mut counts = [0; 2];
            for row in run["presented"].as_array().unwrap() {
                let get = |i: usize| row[i].as_i64().unwrap();
                let msg = match rtp.get(&get(0)) {
                    Some(&stamp) if get(8) == 0 => observer.observe(Sample {
                        rtp: stamp,
                        decoded_ns: get(2) * 1000,
                        selected_ns: get(3) * 1000,
                        acquire_us: get(5) as u64,
                    }),
                    _ => observer.reset(),
                };
                match msg {
                    Some(Message::Report {
                        samples,
                        lead_ns,
                        spread_ns,
                    }) => {
                        counts[0] += 1;
                        println!("PHASE,{name},{},{samples},{lead_ns},{spread_ns}", get(3));
                    }
                    Some(Message::Release) => {
                        counts[1] += 1;
                        println!("PHASE,{name},{},0,0,0", get(3));
                    }
                    None => {}
                }
            }
            println!(
                "RESULT,{},{name},{},{}",
                path.display(),
                counts[0],
                counts[1]
            );
        }
    }
}
