//! Chart data from the frames a recording kept. Runs on the file worker only,
//! never while frames are being captured.
use crate::Distribution;

/// Enough for one mark every few pixels on either screen.
pub const SLICES: usize = 120;
pub const BINS: usize = 40;

/// The first five trace columns: frame, assembled, decoded, selected and
/// presented. All times are microseconds on the playback clock.
pub type FrameRow = [i64; 5];

/// An equal share of the run's time.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Slice {
    pub frames: u32,
    /// Time on this console. Both are zero without a timed frame.
    pub median_ms: f64,
    pub worst_ms: f64,
    /// Longest interval between new pictures that touches this slice.
    pub gap_ms: f64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Hitches {
    pub count: u64,
    pub limit_ms: f64,
    /// Total length of those intervals beyond one expected picture each.
    pub late_ms: f64,
    pub worst_ms: f64,
    pub over_100_ms: u64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Analysis {
    pub frames: usize,
    /// From the first to the last recorded picture. A freeze before or after
    /// them, or pictures beyond a full recording, are not in here.
    pub seconds: f64,
    /// New pictures per second over those seconds.
    pub fps: f64,
    /// One expected picture, never below 60 Hz as in the saved hitch count.
    pub target_ms: f64,
    pub latency: Distribution,
    /// Decode, wait and hand-off. Their averages add up to the latency average.
    pub stages: [Distribution; 3],
    pub gaps: Distribution,
    pub hitches: Hitches,
    pub slices: Vec<Slice>,
    pub bin_ms: f64,
    pub bins: Vec<u32>,
    /// Timed frames beyond the last bin.
    pub beyond: u32,
}

impl Analysis {
    /// None if the frames cannot support a chart. Rows out of order or with
    /// missing times count as pictures but never as a latency measurement.
    pub fn new(rows: &[FrameRow], fps: i32) -> Option<Self> {
        let first = rows.first()?[4];
        let span = rows.last()?[4].checked_sub(first).filter(|us| *us > 0)?;
        if rows.windows(2).any(|p| p[1][4] < p[0][4]) {
            return None;
        }
        let ms = |us: i64| us as f64 / 1000.;
        let timed: Vec<_> = rows
            .iter()
            .filter(|r| r[0] >= 0 && r[1] > 0 && r[1..].is_sorted())
            .collect();
        let latency = Distribution::summarize(timed.iter().map(|r| ms(r[4] - r[1])));
        let stage =
            |i: usize| Distribution::summarize(timed.iter().map(|r| ms(r[i + 2] - r[i + 1])));
        let gaps = || rows.windows(2).map(|p| p[1][4] - p[0][4]);

        let fps = i64::from(fps.clamp(1, 60));
        let limit = 1_500_000 / fps;
        let target_ms = 1000. / fps as f64;
        let mut hitches = Hitches {
            limit_ms: ms(limit),
            ..Default::default()
        };
        for gap in gaps().filter(|gap| *gap > limit) {
            hitches.count += 1;
            hitches.late_ms += ms(gap) - target_ms;
            hitches.worst_ms = hitches.worst_ms.max(ms(gap));
            hitches.over_100_ms += u64::from(gap > 100_000);
        }

        let slot = |at: i64| ((at - first) as i128 * SLICES as i128 / span as i128) as usize;
        let slot = |at| slot(at).min(SLICES - 1);
        let mut slices = vec![Slice::default(); SLICES];
        for pair in rows.windows(2) {
            let gap = ms(pair[1][4] - pair[0][4]);
            // A freeze fills every slice it covers, not only its last one.
            for s in &mut slices[slot(pair[0][4])..=slot(pair[1][4])] {
                s.gap_ms = s.gap_ms.max(gap);
            }
        }
        for row in rows {
            slices[slot(row[4])].frames += 1;
        }
        for group in timed.chunk_by(|a, b| slot(a[4]) == slot(b[4])) {
            let d = Distribution::summarize(group.iter().map(|r| ms(r[4] - r[1])));
            let s = &mut slices[slot(group[0][4])];
            (s.median_ms, s.worst_ms) = (d.median, d.max);
        }

        // Fit all but the rarest frames. The caption reports the remainder.
        let bin_ms = [0.25, 0.5, 1., 2., 2.5, 5., 10., 20., 25., 50., 100.]
            .into_iter()
            .find(|step| step * BINS as f64 >= latency.p99 * 1.25)
            .unwrap_or(250.);
        let mut bins = vec![0; BINS];
        let mut beyond = 0;
        for row in &timed {
            let i = (ms(row[4] - row[1]) / bin_ms) as usize;
            *bins.get_mut(i).unwrap_or(&mut beyond) += 1;
        }
        Some(Self {
            frames: timed.len(),
            seconds: span as f64 / 1e6,
            fps: (rows.len() - 1) as f64 * 1e6 / span as f64,
            target_ms,
            latency,
            stages: [stage(0), stage(1), stage(2)],
            gaps: Distribution::summarize(gaps().map(ms)),
            hitches,
            slices,
            bin_ms,
            bins,
            beyond,
        })
    }
}
