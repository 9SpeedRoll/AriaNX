use super::*;
use crate::controls::{drain::Trial, Search};

const FIRST: i64 = 182;
const RECHECK: i64 = FIRST + 600;

fn sweep(arm: Arm) -> Sweep {
    Sweep {
        arm,
        ..Sweep::pass(0, 1).unwrap()
    }
}

fn candidate(frame: i64) -> Candidate {
    let selected_us = frame * 1_000_000 / 60;
    Candidate {
        frame,
        submitted_us: selected_us - 8_000,
        decoded_us: selected_us - 5_000,
        selected_us,
        prepared: true,
    }
}

fn shown(next: i64) -> Vec<[i64; 9]> {
    (1..next)
        .map(|f| {
            let c = candidate(f);
            let t = c.selected_us;
            [f, c.submitted_us, c.decoded_us, t, t + 300, 0, 0, 0, 0]
        })
        .collect()
}

fn gpu(frame: i64) -> [i64; 20] {
    let mut row = [0; 20];
    row[1] = frame;
    row[2] = 1;
    row[4] = frame % 2;
    row
}

// Retire the last 60 alternating draws with a three-frame reporting delay.
fn qualify(s: &mut Sweep, next: i64) {
    for f in next - 62..=next - 3 {
        s.observe(&gpu(f));
    }
}

#[test]
fn natural_reserve_then_one_reproducible_shuffle_of_all_reset_arms() {
    let order = |id| {
        (2..=18)
            .map(|i| Sweep::pass(id, i).unwrap().arm)
            .collect::<Vec<_>>()
    };
    for id in [0, 1, u64::MAX] {
        assert!(Sweep::pass(id, 0).is_none());
        assert_eq!(Sweep::pass(id, 1).unwrap().arm, Reserve);
        let reset = order(id);
        assert_eq!(reset, order(id));
        assert!(ARMS.iter().all(|arm| reset.contains(arm)));
        assert!(Sweep::pass(id, 19).is_none());
    }
    assert_ne!(order(0), order(1));
}

#[test]
fn requires_a_recent_unbroken_pair_and_a_prepared_on_time_picture() {
    let c = candidate(FIRST);
    let history = shown(FIRST);
    for fault in 0..10 {
        let mut s = sweep(Reserve);
        let mut next = c;
        let mut rows = history.clone();
        for f in FIRST - 62..=FIRST - 3 {
            let mut r = gpu(f);
            if f == FIRST - 10 {
                match fault {
                    0 => continue,
                    1 => r[2] = 8,
                    2 => r[4] ^= 1,
                    _ => {}
                }
            }
            if fault == 3 && f > FIRST - 7 {
                continue;
            }
            s.observe(&r);
        }
        match fault {
            4 => next.prepared = false,
            5 => next.frame += 1,
            6 => next.selected_us += 20_000,
            7 => next.selected_us -= 12_000,
            8 => rows.last_mut().unwrap()[8] = 1,
            9 => rows.last_mut().unwrap()[4] = next.selected_us - 1_000,
            _ => {}
        }
        assert!(!s.choose(&rows, next, None));
        assert!(s.events.is_empty(), "fault {fault}");
    }
}

#[test]
fn third_image_or_expired_window_cancels_even_after_alternation_returns() {
    for arm in [Reserve, Double, DrainRedraw] {
        let mut s = sweep(arm);
        let mut third = gpu(10);
        third[4] = 2;
        s.observe(&third);
        qualify(&mut s, FIRST);
        assert!(!s.choose(&shown(FIRST), candidate(FIRST), Some([32_000; 12])));
        assert_eq!(s.status, "third_image");
        assert!(s.events.is_empty());
    }
    let mut s = sweep(Redraw);
    qualify(&mut s, 550);
    assert!(!s.choose(&shown(550), candidate(550), None));
    assert_eq!(s.status, "no_stable_window");
    assert_eq!(s.redraw_count(550), 0);
}

#[test]
fn reserve_and_bursts_are_bound_to_one_frame_and_the_right_draw() {
    for (arm, count) in [
        (Control, 0),
        (Reserve, 0),
        (Redraw, 1),
        (Double, 2),
        (Triple, 3),
        (DoubleReserve, 2),
    ] {
        let mut s = sweep(arm);
        qualify(&mut s, FIRST);
        let history = shown(FIRST);
        assert!(!s.choose(&history, candidate(FIRST), None));
        assert_eq!(s.redraw_count(FIRST), count);
        assert_eq!(s.redraw_count(FIRST + 1), 0);
        assert!(!s.reserve_due(FIRST + 1, false));
        assert!(!s.reserve_due(FIRST, true));
        assert_eq!(s.reserve_due(FIRST, false), arm == Reserve);
        if arm == Reserve {
            s.reserved(2);
        }
        s.redrawn(FIRST + 1);
        for i in 1..=count {
            s.redrawn(FIRST);
            let reserve = arm == DoubleReserve && i == 1;
            assert_eq!(s.reserve_due(FIRST, true), reserve);
            if reserve {
                s.reserved(2);
                assert!(!s.reserve_due(FIRST, true));
            }
        }
        assert!(!s.reserve_due(FIRST, false));
        assert_eq!(s.redraw_count(FIRST), 0);
        s.redrawn(FIRST);
        assert!(!s.choose(&history, candidate(FIRST), None));
        assert_eq!(s.events.len(), 1);
        assert_eq!(s.events[0].draws, count);
        assert!(s.events[0].completed);
        assert_eq!(s.status, "completed");
    }
}

#[test]
fn drain_needs_ten_slow_marks_and_a_full_second_of_steady_returns() {
    let mut s = sweep(Drain);
    s.set_end_us(Some([25000; 12]));
    qualify(&mut s, FIRST);
    let c = candidate(FIRST);
    let rows = shown(FIRST);
    let mut lag = [11_000; 12];
    lag[2] = 0;
    lag[5] = 0;
    lag[8] = 0;
    for samples in [None, Some([10_000; 12]), Some(lag)] {
        assert!(!s.choose(&rows, c, samples));
    }
    lag[8] = 11_000;
    for field in [0, 4, 8] {
        let mut broken = rows.clone();
        broken[150][field] += if field == 4 { 20_000 } else { 1 };
        assert!(!s.choose(&broken, c, Some(lag)));
    }
    assert!(s.events.is_empty());
    assert!(s.choose(&rows, c, Some(lag)));
    assert_eq!(s.events[0].median_submit_to_gpu_us, Some(11_000));
    assert!(!s.choose(&rows, c, Some(lag)));
}

#[test]
fn probe_rejects_missing_stale_and_uncalibrated_samples() {
    for (marks, age, calibrated, expected) in [
        (11, 3, true, false),
        (12, 25, true, false),
        (12, 3, false, false),
        (12, 3, true, true),
    ] {
        let mut search = Search::first();
        search.sweep = Some(sweep(Drain));
        let mut trial = Trial::probe();
        let p = trial.probe.as_mut().unwrap();
        p.search = Some(search);
        for f in 1..=FIRST - 3 {
            let mut r = gpu(f);
            let cpu = f * 320_000;
            r[8] = cpu;
            r[11] = cpu + 3840;
            r[13] = cpu + 768000;
            if calibrated && f % 60 == 0 {
                r[16] = cpu;
                r[17] = cpu * 32;
                r[18] = cpu + 2;
            }
            let delta = FIRST - age - f;
            if delta >= 0 && delta % 6 == 0 && delta / 6 < marks {
                r[14] = cpu * 32 + 19_660_800; // 32 ms
                r[15] = r[14] + 614_400;
            }
            p.observe(&r);
        }
        assert_eq!(p.choose(&shown(FIRST), candidate(FIRST)), expected);
    }
}

fn measure(s: &mut Sweep, next: i64, lag: i64) -> bool {
    s.set_end_us(Some([lag + 10_000; 12]));
    qualify(s, next);
    let mut history = shown(next);
    history.retain(|row| {
        !s.events
            .iter()
            .any(|e| e.action.ends_with("drain") && row[0] == e.frame)
    });
    s.choose(&history, candidate(next), Some([lag; 12]))
}

#[test]
fn monitor_never_intervenes_even_at_severe_wait() {
    for lag in [400, 21_000, 32_000] {
        let mut s = Sweep::monitor(123);
        assert!(!measure(&mut s, FIRST, lag));
        assert!(!measure(&mut s, RECHECK, lag));
        assert_eq!(s.status, "observed");
        assert_eq!(s.arm, Observe);
        assert!(s.events.is_empty());
        assert!(!s.reserve_due(FIRST, false));
        assert_eq!(s.redraw_count(FIRST), 0);
        assert!(s.next(1).is_none());
    }
}

#[test]
fn recheck_requires_a_new_window_and_gain_before_any_followup() {
    for (lag, status) in [(24_001, "insufficient_gain"), (9_000, "low_wait")] {
        let mut s = sweep(Drain);
        assert!(measure(&mut s, FIRST, 32_000));
        s.omitted(150, 700);
        assert_eq!(s.events[0].preparation_us, Some([150, 700]));
        assert!(!measure(&mut s, RECHECK - 1, 20_000));
        assert!(!measure(&mut s, RECHECK, lag));
        assert_eq!(s.status, status);
        assert!(!measure(&mut s, RECHECK + 1, 20_000));
        assert_eq!(s.events.len(), 1);
    }
    let mut s = sweep(DrainRedraw);
    assert!(measure(&mut s, FIRST, 32_000));
    s.omitted(0, 0);
    let mut third = gpu(FIRST + 1);
    third[4] = 2;
    s.observe(&third);
    assert!(!measure(&mut s, RECHECK, 20_000));
    assert_eq!(s.status, "third_image");
}

#[test]
fn at_most_two_omissions_and_only_redraw_after_confirmed_clearance() {
    for (second, last_lag) in [(false, 6_000), (true, 6_000), (true, 12_000)] {
        let mut s = sweep(DrainRedraw);
        assert!(measure(&mut s, FIRST, 32_000));
        s.omitted(0, 0);
        assert!(!measure(&mut s, RECHECK, 10_000));
        assert_eq!(s.events.len(), 1);
        let mut next = RECHECK + 1;
        if second {
            assert!(measure(&mut s, next, 24_000));
            assert_eq!(s.events[1].action, "second_drain");
            s.omitted(0, 0);
            next += 600;
        }
        assert!(!measure(&mut s, next, last_lag));
        if last_lag < 9_000 {
            assert_eq!(s.redraw_count(next), 1);
            s.redrawn(next);
            assert_eq!(s.status, "completed");
        } else {
            assert_eq!(s.redraw_count(next), 0);
            assert_eq!(s.status, "residual_delay");
        }
        assert!(!measure(&mut s, next + 1, 12_000));
        assert!(s.events.iter().all(|e| e.completed));
    }
}

#[test]
fn startup_paces_seven_frames_or_redraws_once() {
    for arm in [PacedStart, StartupRedraw] {
        let mut s = sweep(arm);
        for f in 1..=10 {
            let t = candidate(f).selected_us;
            s.pace_start(|| 7_000);
            s.pace_start(|| unreachable!());
            s.startup_draw(f, t);
            assert_eq!(s.redraw_count(f), u8::from(arm == StartupRedraw && f == 2));
            s.redrawn(f);
            s.startup_presented(f, t);
        }
        assert_eq!(s.status, "completed");
        assert_eq!(s.events.len(), if arm == PacedStart { 7 } else { 1 });
        for (i, e) in s.events.iter().enumerate() {
            assert_eq!(e.frame, i as i64 + 2);
            assert_eq!(e.wait_us, (arm == PacedStart).then_some(7_000));
            assert!(e.completed);
        }
    }
}

#[test]
fn adaptive_assigns_once_per_band_and_block_and_never_spends_an_unknown_start() {
    for (lag, group, arms) in [
        (5_000, 0, &[Reserve, Control, Redraw][..]),
        (
            18_000,
            1,
            &[Reserve, Control, Drain, DrainReserve, DrainRedraw][..],
        ),
        (
            32_000,
            2,
            &[Reserve, Control, Drain, DrainReserve, DrainRedraw][..],
        ),
    ] {
        let mut history = History::default();
        history.seed = 12345;
        for block in 0..3 {
            let mut assigned = Vec::new();
            for _ in arms {
                let mut s = Sweep::start(1000, history, false);
                measure(&mut s, FIRST, lag);
                assert_eq!(s.baseline.index(), Some(group));
                assert!(s.next(1).is_none());
                assigned.push(s.arm);
                history = s.progress(1);
            }
            if block == 0 {
                assert_eq!(assigned[0], Reserve);
            }
            assert!(arms.iter().all(|arm| assigned.contains(arm)));
            for (i, n) in history.counts.iter().enumerate() {
                assert_eq!(
                    *n as usize,
                    if i == group {
                        (block + 1) * arms.len()
                    } else {
                        0
                    }
                );
            }
        }
    }
    let mut s = Sweep::adaptive([2; 3]);
    s.set_end_us(Some([30_000; 12]));
    qualify(&mut s, FIRST);
    let mut split = [18_000; 12];
    split[..2].fill(5_000);
    split[10..].fill(32_000);
    for lag in [
        None,
        Some(split),
        Some([10_000; 12]),
        Some([27_000; 12]),
        Some([60_000; 12]),
    ] {
        assert!(!s.choose(&shown(FIRST), candidate(FIRST), lag));
        assert_eq!(s.baseline, Baseline::Unknown);
        assert_eq!(s.arm, Observe);
        assert_eq!(s.progress(1).counts, [2; 3]);
    }
}

#[test]
fn only_a_persistent_severe_extended_launch_gets_a_separate_rescue() {
    for (count, extended, later, rescue) in [
        (0, true, 32_000, true),
        (1, true, 32_000, true),
        (0, false, 32_000, false),
        (1, true, 21_000, false),
        (0, true, 5_000, false),
    ] {
        let mut s = Sweep::adaptive([count; 3]);
        s.continue_extended = extended;
        assert!(!measure(&mut s, FIRST, 32_000));
        if count == 0 {
            s.reserved(0);
        }
        assert!(!measure(&mut s, RECHECK - 1, later));
        assert_eq!(measure(&mut s, RECHECK, later), rescue);
        assert_eq!(s.rescue, rescue);
        if rescue {
            s.omitted(0, 0);
            assert!(measure(&mut s, RECHECK + 600, 21_000));
            s.omitted(0, 0);
            assert!(!measure(&mut s, RECHECK + 1200, 5_000));
            assert_eq!(s.redraw_count(RECHECK + 1200), 1);
        }
    }
}

#[test]
fn use_total_age_when_wait_migrates_between_fences() {
    for (wait, end, second) in [(25_000, 29_000, true), (16_000, 42_000, false)] {
        let mut s = sweep(Drain);
        qualify(&mut s, FIRST);
        s.set_end_us(Some([46_000; 12]));
        assert!(s.choose(&shown(FIRST), candidate(FIRST), Some([32_000; 12])));
        s.omitted(100, 500);
        qualify(&mut s, RECHECK);
        s.set_end_us(Some([end; 12]));
        assert_eq!(
            s.choose(&shown(RECHECK), candidate(RECHECK), Some([wait; 12])),
            second
        );
    }
    let mut s = sweep(Drain);
    assert!(measure(&mut s, FIRST, 24_000));
    s.omitted(0, 0);
    assert!(!measure(&mut s, RECHECK, 13_000));
    assert_eq!(s.status, "residual_delay");
}

#[test]
fn interrupted_bursts_never_restart() {
    let mut s = sweep(Reserve60);
    assert!(!measure(&mut s, FIRST, 5_000));
    s.reserved(0);
    for f in FIRST + 2..FIRST + 65 {
        s.burst(f, candidate(f).selected_us);
        assert!(!s.reserve_due(f, false));
    }
    assert_eq!(s.status, "burst_interrupted");
    assert_eq!(s.events.len(), 1);
}

#[test]
fn saved_checkpoint_resumes_reset_order_and_survives_a_torn_write() {
    let home = std::env::temp_dir().join(format!(
        "aria-sweep-state-{}-{}",
        std::process::id(),
        Search::first().id
    ));
    let dir = home.join("benchmarks");
    std::fs::create_dir_all(&dir).unwrap();
    let load = || History::load(&home, "usb".into(), 123);
    let mut s = Sweep::start(100, load(), true);
    measure(&mut s, FIRST, 32_000);
    s.reserved(1);
    s.progress(1).save(&dir).unwrap();
    let (pass, first) = s.next(1).unwrap();
    assert_eq!(pass, 2);
    assert_eq!(load().counts, [0, 0, 1]);
    assert_eq!(History::load(&home, "wifi".into(), 123).counts, [0; 3]);
    first.progress(2).save(&dir).unwrap();
    let (_, expected) = first.next(2).unwrap();
    let resumed = Sweep::start(200, load(), true);
    let (pass, next) = resumed.next(1).unwrap();
    assert_eq!((pass, next.arm, next.series), (3, expected.arm, 100));
    std::fs::write(dir.join("display_t3_usb_1.state"), "{").unwrap();
    assert_eq!(Sweep::start(300, load(), true).next(1).unwrap().0, 3);
    let h = next.progress(18);
    assert_eq!(Sweep::start(400, h, true).next(1).unwrap().0, 2);
    std::fs::remove_dir_all(home).unwrap();
}
