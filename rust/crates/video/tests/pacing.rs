use artemis_video::pacing::*;
use std::time::Duration;
fn ms(t: u64) -> Duration {
    Duration::from_millis(t)
}

#[test]
fn low_pair_only_counts_an_extra_skip_when_stock_would_hold() {
    for (mode, fps, now, expected, changed) in [
        (Pacing::LowLatency, 60, 23, 2, true),
        (Pacing::LowLatency, 60, 30, 2, false),
        (Pacing::LowLatency, 30, 23, 2, false),
        (Pacing::Extreme, 60, 23, 2, false),
        (Pacing::Balanced, 60, 23, 1, false),
    ] {
        let mut q = FrameQueue::new(3, fps, mode).with_steady_low_latency(true);
        for (id, at) in [(1, 1), (2, 18)] {
            assert!(q.pair().is_none());
            q.push(
                id,
                ms(at + 3),
                Some(FrameTiming {
                    network_complete: ms(at),
                    decode_done: ms(at + 3),
                }),
            );
        }
        assert_eq!(q.pair(), Some((&1, &2)));
        let (selected, _, corrected) = q.draw_low_pair(ms(now), None).unwrap();
        assert_eq!((selected, corrected), (expected, changed));
        assert_eq!(q.stats().selected, 1);
        assert_eq!(q.stats().skipped, u64::from(expected == 2));
        assert!(q.pair().is_none());
    }
}

#[test]
fn low_latency_pair_keeps_one_successor_only_inside_the_assembly_budget() {
    for (depth, fps, complete, draw, expected) in [
        (2, 60, 1, 25, 1),
        (3, 60, 1, 26, 2),
        (3, 60, 0, 27, 2),
        (1, 60, 1, 27, 2),
        (3, 30, 1, 27, 2),
    ] {
        let mut q = FrameQueue::new(depth, fps, Pacing::LowLatency);
        for (id, received, done) in [(1, complete, 6), (2, 20, 23)] {
            q.push(
                id,
                ms(done),
                Some(FrameTiming {
                    network_complete: ms(received),
                    decode_done: ms(done),
                }),
            );
        }
        assert_eq!(q.draw(ms(draw), None).unwrap().0, expected);
        if expected == 1 {
            assert_eq!(q.stats().skipped, 0);
            assert_eq!(q.draw(ms(44), None).unwrap().0, 2);
        } else {
            assert_eq!(q.stats().skipped, 1);
        }
        assert!(q.newest().is_none());
    }
}

#[test]
fn switch_low_latency_retires_an_older_pair_only_after_steady_delivery() {
    for fps in [30, 60] {
        assert!(!FrameQueue::<u32>::new(3, fps, Pacing::LowLatency)
            .with_steady_low_latency(true)
            .with_playout(true)
            .has_playout());
    }
    // Retain the penultimate picture at 18 ms. At 19 ms the most recent
    // decoder output is already ready. Exercise RTP wrap during warmup.
    let pick = |switch, intervals: u32, age, jitter, last_stamp: Option<u32>| {
        let mut q = FrameQueue::new(3, 60, Pacing::LowLatency).with_steady_low_latency(switch);
        let mut draw = Duration::ZERO;
        for i in 0..=intervals {
            let mut received = ms(1000) + Duration::from_micros(u64::from(i) * 1_000_000 / 60);
            if i == intervals - 3 {
                received += ms(jitter);
            }
            let ready = received + ms(1);
            let ticks = (u32::MAX - 6000).wrapping_add(i * 1500);
            let stamp = if i == intervals {
                last_stamp
            } else {
                Some(ticks)
            };
            q.push_stamped(
                i,
                ready,
                Some(FrameTiming {
                    network_complete: received,
                    decode_done: ready,
                }),
                Arrival::Unknown,
                stamp,
            );
            if i + 1 < intervals {
                assert_eq!(q.draw(ready, None).unwrap().0, i);
            } else if i + 1 == intervals {
                draw = received + ms(age);
            }
        }
        q.draw(draw, None).unwrap().0
    };
    let stamp = |i: u32| Some((u32::MAX - 6000).wrapping_add(i * 1500));
    assert_eq!(pick(true, 119, 19, 0, stamp(119)), 118);
    assert_eq!(pick(true, 120, 18, 0, stamp(120)), 119);
    assert_eq!(pick(true, 120, 19, 0, stamp(120)), 120);
    assert_eq!(pick(false, 120, 19, 0, stamp(120)), 119);
    assert_eq!(pick(true, 500, 19, 0, stamp(500)), 500);
    assert_eq!(pick(true, 500, 19, 4, stamp(500)), 499);
    for stamp in [None, stamp(119), stamp(121), stamp(2)] {
        assert_eq!(pick(true, 120, 19, 0, stamp), 119);
    }
}

#[test]
fn switch_low_latency_skips_an_old_picture_when_its_successor_has_waited() {
    let pick = |enabled, steps: u32, age: u64, spacing: u64, waited, last_step: Option<u32>| {
        let mut q = FrameQueue::new(3, 60, Pacing::LowLatency).with_steady_low_latency(enabled);
        let now = ms(1000 + age);
        let mut stamp = u32::MAX - 4500;
        for i in 0..=steps {
            let (received, done, ticks) = if i < steps {
                let handoff = ms(1000 - u64::from(steps - 1 - i) * 17);
                stamp = stamp.wrapping_add(1500);
                (handoff, handoff + ms(2), Some(stamp))
            } else {
                (
                    ms(1000 + spacing),
                    now - ms(waited),
                    last_step.map(|s| stamp.wrapping_add(s)),
                )
            };
            q.push_stamped(
                i,
                done,
                Some(FrameTiming {
                    network_complete: received,
                    decode_done: done,
                }),
                Arrival::Unknown,
                ticks,
            );
            if i + 1 < steps {
                assert_eq!(q.draw(done, None).unwrap().0, i);
            }
        }
        q.draw(now, None).unwrap().0 == steps
    };
    let full = Some(1500);
    assert!(pick(true, 12, 19, 4, 4, full));
    assert!(pick(true, 12, 19, 10, 4, Some(1545)));
    assert!(!pick(false, 12, 19, 10, 4, full));
    assert!(!pick(true, 11, 19, 10, 4, full));
    assert!(!pick(true, 12, 18, 10, 4, full));
    assert!(!pick(true, 12, 19, 3, 4, full));
    assert!(!pick(true, 12, 19, 10, 3, full));
    // After a burst, an already decoded successor need not wait a
    // second turn. Keep a spare on bunched delivery or a short streak.
    assert!(pick(true, 4, 16, 4, 5, full));
    assert!(pick(true, 4, 16, 4, 5, Some(1455)));
    assert!(!pick(false, 4, 16, 4, 5, full));
    assert!(!pick(true, 3, 16, 4, 5, full));
    assert!(!pick(true, 4, 16, 3, 5, full));
    assert!(!pick(true, 4, 16, 4, 4, full));
    for step in [None, Some(0), Some(1454), Some(1546), Some(3000)] {
        assert!(!pick(true, 12, 19, 10, 4, step));
        assert!(!pick(true, 4, 16, 4, 5, step));
    }
}

#[test]
fn balanced_limits_age_and_retains_at_most_two_successors() {
    for (mode, draw, expected) in [
        (Pacing::Extreme, 60, 4),
        (Pacing::LowLatency, 60, 4),
        (Pacing::Balanced, 60, 2),
        (Pacing::Balanced, 65, 2),
        (Pacing::Balanced, 66, 3),
        (Pacing::Balanced, 86, 4),
    ] {
        let mut q = FrameQueue::new(2, 60, mode);
        for (id, received) in [(1, 15), (2, 21), (3, 41), (4, 55)] {
            let timing = FrameTiming {
                network_complete: ms(received),
                decode_done: ms(received + 2),
            };
            q.push(id, timing.decode_done, Some(timing));
        }
        assert_eq!(q.draw(ms(draw), None).unwrap().0, expected);
        assert_eq!(q.stats().depth, 4 - expected);
    }
}

#[test]
fn balanced_flushes_a_burst_without_timestamps() {
    let mut q = FrameQueue::new(3, 60, Pacing::Balanced);
    for id in 1..=3 {
        q.push(id, ms(id), None);
    }
    assert_eq!(q.draw(ms(8), None).unwrap().0, 3);
    assert_eq!(q.stats().skipped, 2);
    assert!(q.newest().is_none());
}

#[test]
fn skips_keep_the_discarded_pictures_arrival_not_the_replacements() {
    let mut q = FrameQueue::new(2, 60, Pacing::LowLatency);
    for (id, arrival) in [
        Arrival::AssemblyLate,
        Arrival::FirstPacketLate,
        Arrival::OnTime,
        Arrival::Unknown,
    ]
    .into_iter()
    .enumerate()
    {
        q.push_with_arrival(id, ms(id as u64 + 1), None, arrival);
    }
    assert_eq!(q.draw(ms(20), None).unwrap().0, 3);
    assert_eq!(
        q.stats().skip_timing,
        SkipTiming {
            first: 1,
            assembly: 1,
            on_time: 1,
            unknown: 0
        }
    );
    assert_eq!(q.stats().skipped, 3);
}

#[test]
fn variable_reserve_respects_depth_and_recovers_one_step_at_a_time() {
    for depth in 1..=5 {
        let mut q = FrameQueue::new(depth, 60, Pacing::Adaptive).with_adaptive_reserve(true);
        let step = Duration::from_nanos(16_666_667);
        let mut now = step;
        let mut tick = |now| {
            q.push(now, now, None);
            let _ = q.draw(now, None);
            q.target_depth()
        };
        let floor = usize::from(depth >= 3);
        assert_eq!(tick(now), floor);
        now += step + ms(5);
        assert_eq!(tick(now), (depth - 1).min(1));
        now += step + ms(10);
        let peak = (depth - 1).min(2);
        assert_eq!(tick(now), peak);
        for i in 1..=240 {
            now += step;
            assert_eq!(tick(now), peak.saturating_sub(i / 120).max(floor));
        }
        now += ms(500);
        assert_eq!(tick(now), 0);
        assert_eq!(q.capacity(), depth + 5);
    }
}

#[test]
fn variable_reserve_keeps_steady_motion_and_isolated_updates_in_order() {
    for fps in [30, 60] {
        let mut q = FrameQueue::new(3, fps, Pacing::Adaptive).with_adaptive_reserve(true);
        let mut pushed = Vec::new();
        let mut selected = Vec::new();
        for tick in 0u32..600 {
            let now = Duration::from_nanos(16_666_667 * u64::from(tick));
            if (tick < 300 && tick % (60 / fps) == 0) || matches!(tick, 360 | 420 | 510) {
                pushed.push(tick);
                q.push(tick, now, None);
            }
            if let Some((id, _)) = q.draw(now, None) {
                selected.push(id);
            }
        }
        assert_eq!(selected, pushed);
        assert_eq!(q.target_depth(), 0);
    }
    assert_eq!(
        FrameQueue::<u32>::new(3, 24, Pacing::Adaptive)
            .with_adaptive_reserve(true)
            .target_depth(),
        2
    );
    assert_eq!(
        FrameQueue::<u32>::new(3, 60, Pacing::LowLatency)
            .with_adaptive_reserve(true)
            .target_depth(),
        1
    );
}

#[test]
fn gate_clamps_cost_before_adding_jitter() {
    let lead = |render_p95_ms, gpu_submit_p95_ms, jitter| {
        present_gate_lead_ms(
            Some(PresentCost {
                render_p95_ms,
                gpu_submit_p95_ms,
            }),
            jitter,
        )
    };
    assert_eq!(present_gate_lead_ms(None, 0.), 3.);
    assert_eq!(lead(0.1, 0.1, 0.), 1.5);
    assert_eq!(lead(20., 20., 0.), 8.);
    assert_eq!(lead(0.8, 0.7, 2.), 5.5);
    assert_eq!(lead(0.8, 0.7, 100.), 14.5);
    assert_eq!(lead(f64::NAN, f64::INFINITY, -1.), 3.);
    assert_eq!(lead(f64::NAN, 1., f64::NAN), 2.);
}

#[test]
fn low_latency_never_waits_for_the_predicted_deadline() {
    let mut q = FrameQueue::new(3, 60, Pacing::LowLatency);
    assert_eq!((q.capacity(), q.target_depth()), (8, 1));
    assert!(q.draw(ms(0), None).is_none());
    q.push(1, ms(1), None);
    assert_eq!(q.draw(ms(1), None).unwrap().0, 1);
    q.push(2, ms(17), None);
    q.push(3, ms(17), None);
    assert_eq!(q.draw(ms(17), None).unwrap().0, 3);
    let s = q.stats();
    assert_eq!(
        (s.skipped, s.early, s.selected, s.max_push_burst),
        (1, 1, 2, 2)
    );
    assert!(s.source_fps <= 72.00001);
    q.push(4, ms(1000), None);
    assert!((q.stats().jitter_ms - 1.0 / 0.6).abs() < 1e-6);
    assert!((q.stats().source_fps - 60.).abs() < 1e-6);
}

#[test]
fn recoveries_count_runs_and_bucket_from_the_last_miss() {
    let mut q = FrameQueue::new(0, 0, Pacing::LowLatency);
    q.push(1, ms(1), None);
    q.draw(ms(1), None);
    q.draw(ms(17), None);
    q.draw(ms(33), None);
    q.push(
        2,
        ms(35),
        Some(FrameTiming {
            network_complete: ms(32),
            decode_done: ms(34),
        }),
    );
    let s = q.stats();
    let r = s.recoveries;
    assert_eq!(
        (s.empty, r.within_2_ms, r.assembled, r.decoded),
        (2, 1, 1, 0)
    );
    assert_eq!(
        (r.quick_runs, r.received_by_first, r.decoded_by_first),
        (0, 0, 0)
    );
    assert!((r.longest_ms - 18.).abs() < 1e-6);
}

#[test]
fn missing_timestamps_do_not_count_as_completed_before_a_miss() {
    let mut q = FrameQueue::new(1, 60, Pacing::LowLatency);
    q.push(1, ms(1), None);
    q.draw(ms(1), None);
    q.draw(ms(17), None);
    q.push(
        2,
        ms(18),
        Some(FrameTiming {
            network_complete: Duration::ZERO,
            decode_done: ms(16),
        }),
    );
    q.draw(ms(18), None);
    q.draw(ms(33), None);
    q.push(
        3,
        ms(34),
        Some(FrameTiming {
            network_complete: ms(32),
            decode_done: Duration::ZERO,
        }),
    );
    let (_, timing) = q.draw(ms(34), None).unwrap();
    assert_eq!(
        (timing.network_complete, timing.decode_done),
        (ms(34), ms(34))
    );
    let r = q.stats().recoveries;
    assert_eq!((r.within_2_ms, r.assembled, r.decoded), (2, 0, 1));
}

#[test]
fn adaptive_startup_trims_backlogs_and_recovers_from_pause() {
    let mut q = FrameQueue::new(4, 60, Pacing::default());
    assert_eq!((q.capacity(), q.target_depth()), (9, 2));
    q.push(1, ms(0), None);
    assert!(q.draw(ms(0), None).is_none());
    for i in 2..=5 {
        q.push(i, ms(i), None);
    }
    assert_eq!(q.draw(ms(16), None).unwrap().0, 3);
    assert_eq!(q.stats().skipped, 2);
    assert!(q.draw(ms(32), None).is_none());
    assert_eq!(q.stats().scheduled_holds, 1);
    assert_eq!(q.draw(ms(400), None).unwrap().0, 4);
    assert_eq!(q.stats().resyncs, 2);
}

#[test]
fn adaptive_releases_a_lone_startup_picture_and_drains_an_idle_tail() {
    let mut q = FrameQueue::new(3, 60, Pacing::Adaptive);
    q.push(1, ms(0), None);
    assert!(q.draw(ms(0), None).is_none());
    assert!(q.draw(ms(49), None).is_none());
    assert_eq!(q.draw(ms(50), None).unwrap().0, 1);
    q.push(2, ms(60), None);
    q.push(3, ms(60), None);
    assert!(q.draw(ms(76), None).is_none());
    assert_eq!(q.draw(ms(160), None).unwrap().0, 2);
    assert_eq!(q.draw(ms(177), None).unwrap().0, 3);
    assert_eq!(q.stats().depth, 0);
}

#[test]
fn adaptive_handles_sparse_desktop_then_resumes_regular_cadence() {
    let period = Duration::from_nanos(16_666_667);
    for step in [1, 2] {
        for gap in [15, 36, 60] {
            let mut q = FrameQueue::new(3, 60, Pacing::Adaptive);
            let mut sparse = Vec::new();
            let mut resumed = Vec::new();
            for tick in 0..600 {
                let now = period * tick;
                if tick < 60
                    || (120..=300).contains(&tick) && (tick - 120) % gap == 0
                    || tick >= 360 && tick % step == 0
                {
                    q.push(tick, now, None);
                }
                if let Some((id, _)) = q.draw(now, None) {
                    if (120..=300).contains(&id) {
                        sparse.push((id, tick - id));
                    }
                    if tick >= 420 {
                        resumed.push((tick, id));
                    }
                }
                if tick == 359 {
                    assert_eq!(q.stats().depth, 0, "stranded after {sparse:?}");
                }
            }
            assert_eq!(sparse.len(), (180 / gap + 1) as usize);
            assert!(sparse.iter().all(|&(_, age)| age == 0), "{sparse:?}");
            assert_eq!(resumed.len(), (180 / step) as usize);
            assert!(resumed
                .windows(2)
                .all(|p| p[1].0 - p[0].0 == step && p[1].1 - p[0].1 == step));
        }
    }
}

#[test]
fn adaptive_limits_wait_when_a_busy_desktop_slows_to_ten_fps() {
    for enabled in [false, true] {
        check_ten_fps(FrameQueue::new(3, 60, Pacing::Adaptive).with_adaptive_reserve(enabled));
    }
}

fn check_ten_fps(mut q: FrameQueue<u64>) {
    let mut slow = 0;
    // A 60 Hz display, with the source 4 ms behind the refresh clock.
    // Switch from 60 to 10 fps for three seconds, then resume 60 fps.
    // New frames arrive just often enough to keep the newest age below
    // 100 ms at every draw, even while older pictures wait in the queue.
    let tick = |i: u64| Duration::from_nanos(i * 1_000_000_000 / 60);
    let mut previous = None;
    for i in 1..=480 {
        let source = i - 1;
        if source < 420 && (!(120..300).contains(&source) || source % 6 == 0) {
            q.push(source, tick(source) + ms(4), None);
        }
        let now = tick(i);
        if let Some((frame, timing)) = q.draw(now, None) {
            assert!(previous.is_none_or(|last| frame > last));
            previous = Some(frame);
            if (120..300).contains(&frame) {
                let age = now - timing.decode_done;
                assert!(age < ms(117), "frame {frame} waited {age:?}");
                slow += 1;
            }
        }
    }
    assert_eq!(slow, 30);
    assert_eq!(previous, Some(419));
    assert_eq!(q.stats().depth, 0);
}

#[test]
fn sparse_traces_never_strand_the_last_picture() {
    for variable in [false, true] {
        sparse_traces(variable);
    }
}

fn sparse_traces(variable: bool) {
    let period = Duration::from_nanos(16_666_667);
    let mut seed = 12987u64;
    let mut random = || {
        seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (seed >> 32) as u32
    };
    for depth in [1, 2, 3, 4, 8] {
        for _ in 0..1000 {
            let mut q =
                FrameQueue::new(depth, 60, Pacing::Adaptive).with_adaptive_reserve(variable);
            let mut next = 0;
            let mut latest = None;
            let mut shown = None;
            for tick in 0..660 {
                let now = period * tick;
                if tick == next && tick < 600 {
                    q.push(tick, now, None);
                    latest = Some(tick);
                    next += if tick < 60 || random() & 3 != 0 {
                        1 + random() % 2
                    } else {
                        3 + random() % 118
                    };
                }
                if let Some((id, _)) = q.draw(now, None) {
                    assert!(shown.is_none_or(|prev| id > prev));
                    shown = Some(id);
                }
            }
            assert_eq!(shown, latest, "depth {depth}, variable={variable}");
            assert_eq!(q.stats().depth, 0);
        }
    }
}

#[test]
fn overflow_and_paced_drops_are_counted_separately() {
    for mode in [Pacing::Adaptive, Pacing::LowLatency] {
        let mut q = FrameQueue::new(2, 60, mode);
        for i in 1..=8 {
            q.push(i, ms(i), None);
        }
        assert_eq!((q.stats().depth, q.stats().overflow), (2, 6));
        let selected = q.draw(ms(10), None).unwrap().0;
        assert_eq!(selected, if mode == Pacing::Adaptive { 7 } else { 8 });
        assert_eq!(q.stats().dropped(), selected - 1);
    }
}

#[test]
fn thirty_on_sixty_locks_to_alternate_draws_after_rate_estimation() {
    let mut q = FrameQueue::new(2, 30, Pacing::Adaptive);
    let mut ticks = Vec::new();
    for i in 0..120 {
        let now = Duration::from_nanos(i * 16_666_667);
        if i % 2 == 0 {
            q.push(i, now, None);
        }
        if q.draw(now, None).is_some() && i > 24 {
            ticks.push(i);
        }
    }
    assert!(ticks.len() >= 47 && ticks.windows(2).all(|p| p[1] - p[0] == 2));
    let s = q.stats();
    assert!((s.source_fps - 30.0).abs() < 1e-5);
    assert_eq!((s.dropped(), s.empty), (0, 0));
}

#[test]
fn sixty_on_sixty_detects_a_starved_draw_and_resyncs() {
    let mut q = FrameQueue::new(1, 60, Pacing::Adaptive);
    for i in 0..20 {
        let now = Duration::from_nanos(i * 16_666_667);
        q.push(i, now, None);
        assert_eq!(q.draw(now, None).unwrap().0, i);
    }
    assert!(q.draw(ms(333), None).is_none());
    assert_eq!((q.stats().empty, q.stats().source_fps), (1, 0.));
    q.push(21, ms(334), None);
    assert_eq!(q.draw(ms(350), None).unwrap().0, 21);
    assert_eq!(q.stats().resyncs, 2);
}

#[test]
fn recovery_attributes_the_first_empty_check_without_replaying_it() {
    let mut q = FrameQueue::new(3, 60, Pacing::LowLatency);
    q.push(1, ms(1), None);
    q.draw(ms(1), None);
    for (tick, received, decoded, pushed) in [(17, 15, 22, 28), (40, 36, 39, 47), (58, 60, 65, 65)]
    {
        assert!(q.draw(ms(tick), None).is_none());
        q.push(
            tick,
            ms(pushed),
            Some(FrameTiming {
                network_complete: ms(received),
                decode_done: ms(decoded),
            }),
        );
        assert_eq!(q.draw(ms(pushed), None).unwrap().0, tick);
    }
    let r = q.stats().recoveries;
    assert_eq!(
        (r.quick_runs, r.received_by_first, r.decoded_by_first),
        (2, 2, 1)
    );
}

#[test]
fn transport_reserve_tracks_rtp_wrap_spikes_decay_and_discontinuities() {
    let mut q = FrameQueue::new(3, 60, Pacing::Adaptive).with_tuning(FrameTuning {
        jitter_buffer: true,
        spike_buffer: true,
        gradual_release: true,
        preallocate_frames: true,
    });
    let mut us = 1000;
    for i in 0..=242i32 {
        let gap = if i == 1 { 36667 } else { 16667 };
        us += gap;
        q.observe_transport(Some((i, (i as u32 * 1500).wrapping_sub(750), us)));
        q.push(i, Duration::from_micros(us), None);
        match i {
            1 => {
                assert_eq!(q.target_depth(), 2);
                assert_eq!(q.stats().jitter_ms, 1.25);
            }
            120 => assert_eq!(q.target_depth(), 2),
            121 => assert_eq!(q.target_depth(), 1),
            242 => assert_eq!(q.target_depth(), 0),
            _ => {}
        }
    }
    q.observe_transport(Some((243, 243 * 1500 - 750, us + 40000)));
    assert_eq!(q.target_depth(), 2);
    q.observe_transport(Some((244, 244 * 1500 - 750, us + 200000)));
    assert_eq!(q.target_depth(), 0);
    q.observe_transport(Some((246, 246 * 1500 - 750, us + 230000)));
    assert_eq!(q.stats().jitter_ms, 0.);
    q.observe_transport(None);
    assert_eq!(q.target_depth(), 0);
}

#[test]
fn tuning_switches_separate_spikes_smoothing_and_release() {
    let make = |jitter_buffer, spike_buffer, gradual_release, preallocate_frames| {
        FrameQueue::<()>::new(3, 60, Pacing::Adaptive).with_tuning(FrameTuning {
            jitter_buffer,
            spike_buffer,
            gradual_release,
            preallocate_frames,
        })
    };
    for reserve in [false, true] {
        assert_eq!(make(false, false, true, reserve).target_depth(), 2);
        let mut spike = make(false, true, false, reserve);
        let mut held = make(false, true, true, reserve);
        let mut average = make(true, false, false, reserve);
        for q in [&mut spike, &mut held, &mut average] {
            q.observe_transport(Some((1, 1500, 1_000)));
            q.observe_transport(Some((2, 3000, 37_667)));
        }
        assert_eq!(spike.target_depth(), 2);
        assert_eq!(spike.stats().jitter_ms, 0.);
        assert_eq!(average.target_depth(), 0);
        assert_eq!(average.stats().jitter_ms, 1.25);
        spike.observe_transport(Some((3, 4500, 54_334)));
        held.observe_transport(Some((3, 4500, 54_334)));
        assert_eq!(spike.target_depth(), 0);
        assert_eq!(held.target_depth(), 2);
        for i in 3..10 {
            average.observe_transport(Some((i, i as u32 * 1500, 37_667 + (i as u64 - 2) * 36_667)));
        }
        assert_eq!(average.target_depth(), 2);
    }
}

const FRAME: Duration = Duration::from_nanos(16_666_667);

fn smooth() -> FrameQueue<u32> {
    FrameQueue::new(3, 60, Pacing::Adaptive).with_adaptive_reserve(true)
}

#[test]
fn empty_reserve_shows_steady_pictures_on_arrival() {
    let mut q = smooth().with_empty_reserve(true);
    for i in 1..=600 {
        q.push(i, FRAME * i, None);
        let shown = q.draw(FRAME * i, None).map(|(id, _)| id);
        assert_eq!(shown, Some(i));
        assert_eq!(q.target_depth(), 0);
    }
}

#[test]
fn empty_reserve_does_not_hold_a_ready_picture_until_it_goes_stale() {
    // A 57 fps game, negotiated at 60, without matching transport stamps.
    // Picture 15 completes the first quarter-second rate sample. Holding it
    // for fractional credit would make it stale when 16 arrives.
    let mut q = smooth().with_empty_reserve(true);
    let mut id = 0;
    for tick in 0..=180 {
        let now = Duration::from_micros(1) + FRAME * tick;
        let done = Duration::from_micros(7500 + (u64::from(id) * 1_000_000 + 28) / 57);
        let ready = (done <= now).then_some(id);
        if ready.is_some() {
            q.push(id, done, None);
            id += 1;
        }
        assert_eq!(q.draw(now, None).map(|p| p.0), ready, "tick {tick}");
    }
    assert_eq!(id, 171);
    assert_eq!(q.stats().dropped(), 0);
}

#[test]
fn a_brief_pair_at_full_rate_cannot_delay_the_next_quarter_second() {
    // Exercise both resync and ordinary credit after a scheduled hold.
    for extra in [0, 150] {
        for next in [Some(33153), None] {
            let mut q = smooth().with_empty_reserve(true);
            let mut pics: Vec<_> = (0..20u32)
                .map(|i| {
                    (
                        15_000 + (i * 50_000 + 1) / 3,
                        Some(i * 1500 + i.saturating_sub(17) * extra / 2),
                    )
                })
                .collect();
            pics.extend([
                (351_000, Some(30_075 + extra)),
                (365_000, Some(31_650 + extra)),
            ]);
            for i in 1..=40 {
                let stamp = if i == 1 {
                    next
                } else {
                    Some(next.unwrap_or(33_150) + (i - 1) * 1500)
                };
                pics.push((365_000 + (i * 50_000 + 1) / 3, stamp.map(|s| s + extra)));
            }
            let mut cursor = 0;
            for tick in 0..=62 {
                let now = Duration::from_secs_f64(tick as f64 / 60.);
                while cursor < pics.len() {
                    let (us, stamp) = pics[cursor];
                    let done = Duration::from_micros(us.into());
                    if done > now {
                        break;
                    }
                    q.push_stamped(cursor as u32, done, None, Arrival::Unknown, stamp);
                    cursor += 1;
                }
                let shown = q.draw(now, None).map(|p| p.0);
                if tick >= 23 || (extra == 0 && tick == 22) {
                    assert_eq!(shown, Some(tick - 1), "{next:?} tick {tick}");
                }
            }
        }
    }
}

#[test]
fn smooth_follows_early_stamp_noise_and_changes_between_slow_rates() {
    for chain in [false, true] {
        for phase in 0..17 {
            for mut seed in 1..=20u32 {
                let mut q = smooth().with_empty_reserve(true);
                let mut tick = 0;
                let mut last = 0;
                let mut shown = 0;
                let mut source = 0.0_f64;
                let (start, max_gap) = if chain { (590, 2) } else { (360, 3) };
                for id in 0..=720 {
                    let rate = match id {
                        0..=120 => 60.,
                        121..=359 => 54.,
                        360..=509 | 600.. if chain => 45.,
                        _ => 40.,
                    };
                    if id > 0 {
                        source += 90_000. / rate;
                    }
                    seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                    let jitter = if id < 360 {
                        0
                    } else {
                        (u64::from(seed) * 6000) >> 32
                    };
                    // Drain the queue after the final source picture.
                    let done = if id == 720 {
                        Duration::from_secs(18)
                    } else {
                        Duration::from_micros(
                            (source / 0.09).round() as u64 + phase * 1000 + jitter,
                        )
                    };
                    while Duration::from_secs_f64(f64::from(tick) / 60.) < done {
                        if let Some((n, _)) =
                            q.draw(Duration::from_secs_f64(f64::from(tick) / 60.), None)
                        {
                            if n >= start {
                                assert!(
                                    tick - last <= max_gap,
                                    "chain={chain} phase={phase} picture={n}"
                                );
                                shown += 1;
                            }
                            last = tick;
                        }
                        tick += 1;
                    }
                    if id == 720 {
                        break;
                    }
                    let offset = match (chain, id) {
                        (false, 361) => 0,
                        (false, 362) => 4,
                        _ => 2,
                    };
                    q.push_stamped(
                        id,
                        done,
                        None,
                        Arrival::Unknown,
                        Some(source.round() as u32 + offset),
                    );
                }
                assert_eq!(shown, 720 - start);
            }
        }
    }
}

#[test]
fn quiet_54_fps_tolerates_two_ticks_of_rtp_noise() {
    for phase in 0..16 {
        let mut seed = 55u32;
        let mut q = smooth().with_empty_reserve(true);
        let mut id = 0u32;
        let mut shown = 0;
        for tick in 0..3800 {
            let now = Duration::from_secs_f64(tick as f64 / 60.);
            while id < 3360 {
                let t = if id < 120 {
                    f64::from(id) * 1500.
                } else {
                    180000. + f64::from(id - 120) * 90000. / 54.
                };
                let done = Duration::from_micros((t / 0.09).round() as u64 + phase * 1000);
                if done > now {
                    break;
                }
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                q.push_stamped(
                    id,
                    done,
                    None,
                    Arrival::Unknown,
                    Some(t.round() as u32 + 100 + seed % 5 - 2),
                );
                id += 1;
            }
            if q.draw(now, None).is_some_and(|p| p.0 >= 120) {
                shown += 1;
            }
        }
        assert_eq!(shown, 3240, "phase {phase}");
    }
}

#[test]
fn a_partial_return_interval_does_not_refill_on_degraded_timestamps() {
    for mode in ["none", "rounded", "missing before", "missing after"] {
        for phase in 0..17 {
            let mut q = smooth().with_empty_reserve(true);
            let mut id = 0;
            let mut last = 0;
            for tick in 0..550 {
                let now = Duration::from_secs_f64(tick as f64 / 60.);
                while id < 480 {
                    let t = match id {
                        0..120 => f64::from(id) * 1500.,
                        120..360 => 180000. + f64::from(id - 120) * 90000. / 54.,
                        _ => 180000. + 239. * 90000. / 54. + 2260. + f64::from(id - 360) * 1500.,
                    };
                    let done = Duration::from_micros((t / 0.09).round() as u64 + phase * 1000);
                    if done > now {
                        break;
                    }
                    let stamp = match mode {
                        "none" => None,
                        "rounded" => Some((t / 90.).round() as u32 * 90),
                        "missing before" if id == 359 => None,
                        "missing after" if id == 360 => None,
                        _ => Some(t.round() as u32),
                    };
                    q.push_stamped(id, done, None, Arrival::Unknown, stamp);
                    id += 1;
                }
                if let Some((n, _)) = q.draw(now, None) {
                    if n >= 360 {
                        assert!(tick - last <= 2, "{mode} phase {phase} id {n}");
                    }
                    last = tick;
                }
            }
            assert_eq!(q.newest(), None);
            assert_eq!(id, 480);
        }
    }
}

#[test]
fn switch_smooth_distinguishes_a_partial_source_interval_from_late_delivery() {
    let target = |step, gap| {
        let mut q = smooth().with_empty_reserve(true);
        let mut stamp = u32::MAX - 11_000;
        let mut now = ms(5);
        for (i, delta) in [1500, 1500, 1500, 1500, 1500, 1666, 1667, step]
            .into_iter()
            .enumerate()
        {
            stamp = stamp.wrapping_add(delta);
            now += if i == 7 {
                ms(gap)
            } else {
                Duration::from_secs_f64(f64::from(delta) / 90_000.)
            };
            q.push_stamped(i as u32, now, None, Arrival::Unknown, Some(stamp));
            if i < 7 {
                assert!(q.draw(now, None).is_some());
            }
        }
        q.target_depth()
    };
    assert_eq!(target(2333, 26), 0);
    assert_eq!(target(2333, 35), 2);
    assert_eq!(target(1500, 26), 2);
    assert_eq!(target(3000, 33), 2);
    assert_eq!(target(0, 26), 2);
}

#[test]
fn switch_smooth_counts_only_delivery_slip_on_a_regular_slow_source() {
    // The third picture takes 21.2 ms to arrive. That is 4.53 ms late on
    // a 60 Hz clock but less than 3.1 ms late on a 54 or 55 fps clock.
    let target = |steps: Option<(u32, u32)>, gap_us: u64| {
        let mut q = smooth().with_empty_reserve(true);
        let start = u32::MAX - 2000;
        for (i, us) in [5000, 23_500, 23_500 + gap_us].into_iter().enumerate() {
            let stamp = steps.map(|(a, b)| start.wrapping_add([0, a, a + b][i]));
            let now = Duration::from_micros(us);
            q.push_stamped(i as u32, now, None, Arrival::Unknown, stamp);
            q.draw(now, None);
        }
        q.target_depth()
    };
    for steps in [(1666, 1667), (1667, 1666), (1636, 1637)] {
        assert_eq!(target(Some(steps), 21_200), 0);
        assert_eq!(target(Some(steps), 23_000), 1);
        assert_eq!(target(Some(steps), 25_100), 2);
        assert_eq!(target(Some(steps), 8_000), 2);
    }
    // No evidence of a regular slower clock. Keep the usual protection.
    for steps in [
        None,
        Some((1500, 1500)),
        Some((1500, 1667)),
        Some((3000, 3000)),
    ] {
        assert_eq!(target(steps, 21_200), 1);
    }
}

#[test]
fn switch_smooth_accepts_both_rounded_rtp_steps_at_54_fps() {
    let mut q = smooth().with_empty_reserve(true);
    // After four 60 fps steps, adjacent pairs span 3334 and 3333 ticks.
    // Do not hold the first slower pair just to discard it on the next draw.
    for (i, stamp) in [0, 1500, 3000, 4500, 6000, 7667, 9334, 11000]
        .into_iter()
        .enumerate()
    {
        let id = i as u32;
        let done = ms(5) + Duration::from_secs_f64(f64::from(stamp) / 90_000.);
        q.push_stamped(id, done, None, Arrival::Unknown, Some(stamp));
        assert_eq!(q.draw(FRAME * (id + 1), None).map(|p| p.0), Some(id));
    }
}

#[test]
fn switch_smooth_uses_a_ready_picture_when_delivery_slows_but_the_stream_does_not() {
    // The late arrival raises the reserve to two before the arrival rate
    // estimate has settled. There is a real picture at the next refresh.
    let first = u32::MAX - 1000;
    let pick = |step: Option<u32>, switch| {
        let mut q = smooth().with_empty_reserve(switch);
        for i in 0..4u32 {
            let stamp = step.map(|d| first.wrapping_add(i.wrapping_mul(d)));
            q.push_stamped(i, ms(10) + FRAME * i, None, Arrival::Unknown, stamp);
            let _ = q.draw(FRAME * (i + 1), None);
        }
        let _ = q.draw(FRAME * 5, None);
        let stamp = step.map(|d| first.wrapping_add(4u32.wrapping_mul(d)));
        q.push_stamped(4, ms(38) + FRAME * 3, None, Arrival::Unknown, stamp);
        assert_eq!(q.target_depth(), 2);
        q.draw(FRAME * 6, None).map(|(id, _)| id)
    };
    // Wrapping RTP is valid. Desktop holds through this startup burst
    // regardless of whether the timestamps are present.
    assert_eq!(pick(Some(1500), true), Some(4));
    assert_eq!(pick(Some(750), true), Some(4));
    assert_eq!(pick(Some(749), true), None);
    assert_eq!(pick(Some(1500), false), None);
    assert_eq!(pick(None, false), None);
    for delta in [0, 1, 1552, 2250, 3000, u32::MAX] {
        assert_eq!(pick(Some(delta), true), None);
    }
    assert_eq!(pick(None, true), None);
}

#[test]
fn switch_smooth_discards_a_stale_burst_picture_only_with_frames_to_spare() {
    let pick = |count, draw, measured| {
        let mut q = smooth().with_empty_reserve(true);
        q.push_stamped(0, ms(10), None, Arrival::Unknown, Some(0));
        assert_eq!(q.draw(FRAME, None).unwrap().0, 0);
        for i in 1..=count {
            let received = ms(50 + u64::from(i - 1) * 16);
            let ready = received + ms(1);
            let timing = FrameTiming {
                network_complete: received,
                decode_done: ready,
            };
            q.push_stamped(
                i,
                ready,
                if measured { Some(timing) } else { None },
                Arrival::Unknown,
                Some(i * 1500),
            );
        }
        assert_eq!(q.target_depth(), 2);
        let id = q.draw(ms(draw), None).unwrap().0;
        (id, q.depth())
    };
    assert_eq!(pick(4, 109, true), (1, 3));
    assert_eq!(pick(4, 110, true), (2, 2));
    assert_eq!(pick(3, 117, true), (1, 2));
    assert_eq!(pick(5, 117, true), (2, 3));
    assert_eq!(pick(5, 117, false), (1, 4));
}

#[test]
fn switch_smooth_keeps_burst_pictures_only_while_stalls_recur() {
    // Hold delivery for 80 ms every four seconds, then resume normally.
    // Each draw can use only pictures that have finished serial decode.
    for stalls in [1, 4] {
        let mut q = smooth().with_empty_reserve(true);
        let mut cursor = 0u32;
        let mut done = Duration::ZERO;
        let mut last = Duration::ZERO;
        let mut gaps = Vec::new();
        let mut age = Duration::ZERO;
        for tick in 0..(stalls * 4 + 11) * 60u64 {
            let now = ms(1000) + Duration::from_micros(tick * 1_000_000 / 60);
            loop {
                let t = u64::from(cursor) * 1_000_000 / 60;
                let hold = if (1..=stalls).contains(&(t / 4_000_000)) {
                    80_000u64.saturating_sub(t % 4_000_000)
                } else {
                    0
                };
                let received = ms(1000) + Duration::from_micros(t + hold);
                let ready = done.max(received) + Duration::from_micros(2500);
                if ready > now {
                    break;
                }
                q.push_stamped(
                    cursor,
                    ready,
                    Some(FrameTiming {
                        network_complete: received,
                        decode_done: ready,
                    }),
                    Arrival::Unknown,
                    Some(cursor * 1500),
                );
                cursor += 1;
                done = ready;
            }
            if let Some((_, timing)) = q.draw(now, None) {
                if tick >= 120 && now - last > ms(25) {
                    gaps.push((now - last).as_millis());
                }
                last = now;
                age = now - timing.network_complete;
            }
            // One isolated stall should follow the ordinary release path.
            if tick == 7 * 60 {
                assert_eq!(q.target_depth(), 1);
            }
        }
        assert_eq!(gaps.len(), stalls as usize);
        assert_eq!(gaps[0], 83);
        if stalls > 1 {
            assert_eq!(&gaps[2..], &[33, 33]);
        }
        assert_eq!(q.target_depth(), 0);
        assert!(
            age <= ms(17),
            "still holding a spare after recovery: {age:?}"
        );
    }
}

#[test]
fn smooth_on_a_faster_screen_follows_stream_time() {
    let mut q = FrameQueue::new(3, 60, Pacing::Adaptive)
        .with_adaptive_reserve(true)
        .with_playout(true);
    assert!(q.has_playout());
    // Every tenth picture is 30 ms late, more than Balanced will cover.
    let mut ready = Duration::ZERO;
    let arrivals: Vec<_> = (1..=900u32)
        .map(|i| {
            let late = Duration::from_millis(if i % 10 == 0 { 30 } else { 0 });
            ready = ready.max(FRAME * i + late);
            (i, ready)
        })
        .collect();
    let (mut next, mut shown) = (0, Vec::new());
    for step in 0..151_000u32 {
        let now = Duration::from_micros(100) * step;
        while arrivals.get(next).is_some_and(|a| a.1 <= now) {
            let (i, at) = arrivals[next];
            q.push_stamped(i, at, None, Arrival::Unknown, Some(i * 1500));
            next += 1;
        }
        if q.playout_due().is_some_and(|due| due <= now) {
            if let Some((id, _)) = q.draw(now, None) {
                shown.push((id, now));
            }
        }
    }
    for pair in shown.windows(2).filter(|p| p[0].0 > 300) {
        let gap = pair[1].1 - pair[0].1;
        assert!(pair[1].0 == pair[0].0 + 1, "{pair:?}");
        assert!(gap.abs_diff(FRAME) < Duration::from_millis(1), "{pair:?}");
    }
    assert!(shown.len() > 880, "{}", shown.len());

    // Without a stream time nothing is held.
    let mut q = FrameQueue::new(3, 60, Pacing::Adaptive).with_playout(true);
    q.push(1, FRAME, None);
    assert_eq!(q.draw(FRAME, None).map(|(id, _)| id), Some(1));
    assert!(q.draw(FRAME * 2, None).is_none());
    assert!(!smooth().with_playout(false).has_playout());
}
