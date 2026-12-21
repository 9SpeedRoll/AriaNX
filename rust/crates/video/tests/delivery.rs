use artemis_video::delivery::Delivery;

#[test]
fn wraps_clocks_and_separates_assembly_jitter_from_source_rate() {
    let mut d = Delivery::default();
    for i in 0u32..=120 {
        let ticks = (i * 90_000 + 29) / 58;
        let late = if i == 75 { 8_000 } else { 0 };
        d.record(
            i.wrapping_sub(15),
            ticks.wrapping_sub(30_000),
            1_000 + u64::from(ticks) * 100 / 9 + late,
        );
    }
    let s = d.stats();
    assert!((s.steady_fps.unwrap() - 58.).abs() < 0.01);
    assert_eq!((s.intervals, s.compared, s.delayed), (120, 120, 1));
}

#[test]
fn sparse_repeated_missing_and_reordered_frames_require_fresh_evidence() {
    for (number, stamp) in [(61, 90_000), (62, 93_000), (59, 88_500), (61, 99_000)] {
        let mut d = Delivery::default();
        for i in 0..=60 {
            d.record(i, i * 1500, 0);
            if i < 60 {
                assert_eq!(d.stats().steady_fps, None);
            }
        }
        assert_eq!(d.stats().steady_fps, Some(60.));
        d.record(number, stamp, 0);
        assert_eq!(d.stats().steady_fps, None);
        assert_eq!(d.stats().intervals, 60);
        assert_eq!(d.stats().compared, 0);
        for i in 1..=30 {
            d.record(number + i, stamp + i * 3000, 0);
        }
        assert_eq!(d.stats().steady_fps, Some(30.));
    }
}

#[test]
fn irregular_or_missing_source_timestamps_are_not_steady() {
    for scale in [0, 1] {
        let mut d = Delivery::default();
        for i in 0..120 {
            d.record(
                i,
                scale * (1500 * i + 500 * (i % 2)),
                1_000 + u64::from(i) * 17_000,
            );
        }
        assert_eq!(d.stats().steady_fps, None);
        d.reset_window();
        d.record(1, 100, 100);
        assert_eq!(d.stats().intervals, 119 * scale as u64);
    }
}

#[test]
fn sustained_rate_change_relearns_without_a_new_session() {
    let mut d = Delivery::default();
    let mut ticks = 0;
    let mut id = 0;
    d.record(id, ticks, 1);
    for step in [1500, 1800, 3000, 1500] {
        for i in 1..=90_000 / step {
            id += 1;
            ticks += step;
            d.record(id, ticks, 1 + u64::from(ticks) * 100 / 9);
            if i == 45_000 / step {
                assert_eq!(d.stats().steady_fps, None);
            }
        }
        assert_eq!(d.stats().steady_fps, Some(90_000. / step as f64));
    }
    assert_eq!(d.stats().delayed, 0);
}

#[test]
fn reversed_assembly_time_does_not_inflate_the_next_delay() {
    let mut d = Delivery::default();
    for (i, ready) in [100_000, 50_000, 133_333, 150_000].into_iter().enumerate() {
        d.record(i as u32, i as u32 * 1500, ready);
    }
    let s = d.stats();
    assert_eq!((s.intervals, s.compared, s.delayed), (3, 1, 0));
}
