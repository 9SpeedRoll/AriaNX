use artemis_benchmark::*;

fn frame(i: i64, presented: i64, stages: [i64; 3]) -> FrameRow {
    let start = presented - stages.iter().sum::<i64>();
    [
        i,
        start,
        start + stages[0],
        start + stages[0] + stages[1],
        presented,
    ]
}

#[test]
fn stages_add_up_and_a_freeze_covers_every_slice_it_spans() {
    let mut rows = Vec::new();
    let mut at = 1_000_000;
    for i in 0..600 {
        at += if i == 300 { 2_000_000 } else { 16_667 };
        rows.push(frame(i, at, [2000, 3000 + i % 3 * 1000, 500]));
    }
    let a = Analysis::new(&rows, 60).unwrap();
    assert_eq!(a.frames, 600);
    let stages: f64 = a.stages.iter().map(|d| d.mean).sum();
    assert!((a.latency.mean - stages).abs() < 1e-9);
    assert_eq!(a.latency.median, 6.5);
    assert_eq!(a.hitches.count, 1);
    assert_eq!(a.hitches.worst_ms, 2000.);
    assert_eq!(a.hitches.over_100_ms, 1);
    assert!((a.hitches.late_ms - 1983.333).abs() < 0.01);
    // Two seconds of a twelve-second run.
    let frozen = a.slices.iter().filter(|s| s.gap_ms == 2000.).count();
    assert!((19..=22).contains(&frozen), "{frozen}");
    assert!(a.slices.iter().any(|s| s.frames == 0 && s.gap_ms == 2000.));
    assert_eq!(a.slices.iter().map(|s| s.frames).sum::<u32>(), 600);
    assert_eq!(a.bins.iter().sum::<u32>() + a.beyond, 600);
}

#[test]
fn untimed_and_unusable_rows_never_become_latency() {
    assert_eq!(Analysis::new(&[], 60), None);
    assert_eq!(Analysis::new(&[[1, 1, 2, 3, 4]], 60), None);
    assert_eq!(
        Analysis::new(&[[1, 1, 2, 3, 9000], [2, 1, 2, 3, 4]], 60),
        None
    );
    let mut rows: Vec<_> = (0..10)
        .map(|i| frame(i, 100_000 + i * 16_667, [2000, 1000, 500]))
        .collect();
    rows[4][0] = -1;
    rows[5][1] = 0;
    rows[6][2] = rows[6][4] + 1;
    let a = Analysis::new(&rows, 0).unwrap();
    assert_eq!(a.frames, 7);
    assert_eq!(a.latency.max, 3.5);
    assert_eq!(a.slices.iter().map(|s| s.frames).sum::<u32>(), 10);
    assert_eq!(a.target_ms, 1000.);
}

#[test]
fn histogram_keeps_rare_outliers_countable() {
    let mut rows: Vec<_> = (0..1000)
        .map(|i| frame(i, 1_000_000 + i * 16_667, [2000, 3000, 500]))
        .collect();
    rows[999] = frame(999, 1_000_000 + 999 * 16_667, [2000, 300_000, 500]);
    let a = Analysis::new(&rows, 60).unwrap();
    assert_eq!(a.beyond, 1);
    assert_eq!(a.bin_ms, 0.25);
    assert_eq!(a.bins[22], 999);
}

#[test]
fn a_hitch_behind_a_taller_bar_is_counted_but_not_pointed_at() {
    // Both share a slice of a 20 second run. Only one arrived on time.
    let mut rows = Vec::new();
    let mut at = 1_000_000;
    for i in 0..1200 {
        at += match i {
            600 => 40_000,
            602 => 90_000,
            900 => 60_000,
            _ => 16_667,
        };
        let local = if i == 600 { 26_000 } else { 2000 };
        rows.push(frame(i, at, [local, 1000, 500]));
    }
    let a = Analysis::new(&rows, 60).unwrap();
    assert_eq!(a.hitches.count, 3);
    assert_eq!(a.causes[Cause::Processing as usize], 1);
    assert_eq!(a.causes[Cause::Waiting as usize], 2);
    for hitch in &a.longest {
        let Some(at) = a.visible(hitch) else {
            assert_eq!(hitch.cause, Cause::Processing);
            continue;
        };
        assert_eq!(hitch.cause, Cause::Waiting);
        // The bar under the pointer belongs to this hitch.
        let bar = &a.slices[(at * SLICES as f64) as usize];
        assert_eq!((bar.gap_ms, bar.cause), (hitch.gap_ms, Some(hitch.cause)));
    }
    let hidden = a.longest.iter().filter(|h| a.visible(h).is_none());
    assert_eq!(hidden.count(), 1);
}
