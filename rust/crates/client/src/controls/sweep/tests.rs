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
        (2..=11)
            .map(|i| Sweep::pass(id, i).unwrap().arm)
            .collect::<Vec<_>>()
    };
    for id in [0, 1, u64::MAX] {
        assert!(Sweep::pass(id, 0).is_none());
        assert_eq!(Sweep::pass(id, 1).unwrap().arm, Reserve);
        let reset = order(id);
        assert_eq!(reset, order(id));
        assert!(ARMS.iter().all(|arm| reset.contains(arm)));
        assert!(Sweep::pass(id, 12).is_none());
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
fn recheck_requires_a_new_window_and_gain_before_any_followup() {
    for (lag, status) in [(24_001, "insufficient_gain"), (9_000, "cleared")] {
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
