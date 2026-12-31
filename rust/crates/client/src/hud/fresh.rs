use super::{events::Event, Hud};
use artemis_benchmark::{Cause, Origin};
use artemis_playback::telemetry::Transport;
use std::{collections::VecDeque, time::Duration};

// Inspired by Nightjar's DisplayedIntervals. This window measures fresh owner
// returns, not panel scanout.
// One column per fresh owner return, with its preceding interval. The
// first return anchors the clock but has no interval.
pub(super) const WINDOW: usize = 600;

pub(super) fn hitch_limit(fps: i32) -> u64 {
    // Same strict threshold as the Switch benchmark, including 90/120 Hz input.
    1_500_000 / fps.clamp(1, 60) as u64
}

pub(super) struct GapStats {
    pub count: usize,
    pub p99: f64,
    pub max: u64,
    pub hitches: usize,
    pub span: u64,
}

// Durations in path order. None means unavailable, including zero host reports.
// A reported RTT of zero, by contrast, is a valid sample.
const PARTS: usize = 8;
// Pack the stage breakdown only. Keep full-width gaps and pipeline totals.
const MISSING: u32 = u32::MAX;
type Path = [u32; PARTS];

// Round up in stable steps. A spike stays in scale until it leaves the chart.
fn ceiling_ms(peak_us: u64) -> u64 {
    let need = peak_us.div_ceil(1000).max(1);
    let mut step = 5;
    while need > step * 10 {
        if need <= step * 20 {
            step *= 2;
            break;
        }
        step *= 10;
    }
    need.div_ceil(step) * step
}

struct Sample {
    // Only missing Moonlight timings can be filled by a later control report.
    #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
    missing_host_frame: Option<u32>,
    pipeline: Option<u64>,
    estimate: Option<u64>,
    gap: Option<u64>,
    /// Only for a gap over the hitch limit.
    late: Option<Event>,
    waits: [u64; 2],
    path: Path,
    #[cfg_attr(
        not(any(test, all(target_os = "horizon", feature = "switch-media"))),
        allow(dead_code)
    )]
    number: Option<i32>,
    /// Submit to GPU start. Only sampled frames have one.
    gpu_wait: Option<u32>,
}

pub(super) struct History {
    frames: VecDeque<Sample>,
    /// The last estimates that existed. A still screen sends frames without host
    /// timing, and the reading should not vanish with them.
    estimates: VecDeque<u64>,
    scratch: Vec<u64>,
    last: Option<Duration>,
}

impl Default for History {
    fn default() -> Self {
        Self {
            frames: VecDeque::with_capacity(WINDOW),
            estimates: VecDeque::with_capacity(WINDOW),
            scratch: Vec::with_capacity(WINDOW),
            last: None,
        }
    }
}

impl Hud {
    /// Keep historic estimates and the last fresh gap inside a single arm.
    /// Reuse the existing buffers on both entry and exit.
    #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
    pub(crate) fn diagnostic_boundary(&mut self) {
        self.fresh.frames.clear();
        self.fresh.estimates.clear();
        self.gpu_latest = None;
        self.gpu_recent = None;
        self.fresh.last = None;
    }

    /// A late picture here has no evidence, as in a client without it.
    #[cfg(test)]
    pub fn fresh(
        &mut self,
        at: Duration,
        unit: Option<Transport>,
        rtt_ms: Option<u32>,
        waits: [u64; 3],
        marks: [Duration; 3],
    ) {
        self.shown(at, unit, rtt_ms, waits, marks, None);
    }

    /// Fresh commits only. Retained redraws never enter the window.
    pub fn shown(
        &mut self,
        at: Duration,
        unit: Option<Transport>,
        rtt_ms: Option<u32>,
        waits: [u64; 3],
        // Start of the decode invocation, decode completion and selection.
        marks: [Duration; 3],
        origin: Option<Origin>,
    ) {
        let h = &mut self.fresh;
        // Match the exported integer timestamps even at a hitch boundary.
        let gap = h.last.replace(at).and_then(|p| us(at).checked_sub(us(p)));
        let late = gap
            .filter(|&us| us > hitch_limit(self.target_fps))
            .map(|us| self.causes.event(us, origin));
        if let Some(event) = late {
            self.recent_seconds.hitch(event);
        }
        let pipeline = unit.and_then(|u| at.checked_sub(u.submitted)).map(us);
        // Estimate host processing + symmetric transit + reassembly + client.
        // Transport timestamps share a clock only with each other. Input,
        // panel scanout and any delay after present returns are unmeasured.
        let host = unit
            .filter(|u| u.host_latency_tenths_ms != 0)
            .map(|u| u64::from(u.host_latency_tenths_ms) * 100);
        let network = rtt_ms.map(|v| u64::from(v) * 500);
        let receive = unit
            .filter(|u| u.receive_us != 0)
            .and_then(|u| u.enqueue_us.checked_sub(u.receive_us));
        let estimate = (|| {
            receive?
                .checked_add(network? + host?)?
                .checked_add(pipeline?)
        })();
        // Subtract from the same end to conserve every microsecond, even
        // across sub-microsecond boundaries. Acquisition and prior fences
        // overlap these stages and must never be added to this total.
        let [start, done, selected] = if unit.is_some_and(|u| {
            u.submitted <= marks[0]
                && marks[0] <= marks[1]
                && marks[1] <= marks[2]
                && marks[2] <= at
        }) {
            marks.map(|t| Some(us(at - t)))
        } else {
            [None; 3]
        };
        let span = |a: Option<u64>, b: Option<u64>| a?.checked_sub(b?);
        let present = selected.filter(|&v| v >= waits[2]).map(|_| waits[2]);
        let path = [
            host,
            network,
            receive,
            span(pipeline, start),
            span(start, done),
            span(done, selected),
            span(selected, present),
            present,
        ];
        if let Some(estimate) = estimate {
            remember(&mut h.estimates, estimate);
        }
        if h.frames.len() == WINDOW {
            h.frames.pop_front();
        }
        h.frames.push_back(Sample {
            #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
            missing_host_frame: unit.filter(|_| host.is_none()).map(|u| u.number as u32),
            pipeline,
            estimate,
            gap,
            late,
            waits: [waits[0], waits[1]],
            path: path.map(|v| v.and_then(|us| u32::try_from(us).ok()).unwrap_or(MISSING)),
            number: unit.map(|u| u.number),
            gpu_wait: None,
        });
    }
}

fn remember(estimates: &mut VecDeque<u64>, estimate: u64) {
    if estimates.len() == WINDOW {
        estimates.pop_front();
    }
    estimates.push_back(estimate);
}

fn us(d: Duration) -> u64 {
    d.as_micros() as u64
}

// Interpolate the same two ranks as benchmark::Distribution.
fn p99(values: &mut [u64]) -> f64 {
    let rank = 99 * (values.len() - 1);
    let (_, lo, above) = values.select_nth_unstable(rank / 100);
    let hi = above.iter().min().copied().unwrap_or(*lo);
    *lo as f64 + (hi - *lo) as f64 * (rank % 100) as f64 / 100.
}

fn stats(values: &mut [u64]) -> String {
    let Some(&peak) = values.iter().max() else {
        return "–".into();
    };
    let mean = values.iter().map(|&x| x as f64).sum::<f64>() / values.len() as f64;
    format!(
        "{:.1} / {:.1} / {:.1}",
        mean / 1000.,
        p99(values) / 1000.,
        peak as f64 / 1000.
    )
}

impl History {
    // The control channel can lag video. Match at the normal HUD refresh,
    // never wait for a report on the presentation or decode path.
    #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
    pub(super) fn fill_host(&mut self, lookup: impl Fn(u32) -> u32) -> Option<f64> {
        let (mut sum, mut count) = (0u64, 0u32);
        for sample in &mut self.frames {
            let Some(frame) = sample.missing_host_frame else {
                continue;
            };
            if sample.path[0] == MISSING {
                let host = lookup(frame);
                if host == 0 || host == MISSING {
                    continue;
                }
                sample.path[0] = host;
                let [_, network, receive, ..] = sample.path;
                if let Some(pipeline) = sample
                    .pipeline
                    .filter(|_| network != MISSING && receive != MISSING)
                {
                    let estimate =
                        pipeline + u64::from(host) + u64::from(network) + u64::from(receive);
                    sample.estimate = Some(estimate);
                    remember(&mut self.estimates, estimate);
                }
            }
            sum += u64::from(sample.path[0]);
            count += 1;
        }
        (count > 0).then(|| sum as f64 / f64::from(count) / 1000.)
    }

    pub(super) fn gaps(&self) -> impl ExactSizeIterator<Item = Option<u64>> + Clone + '_ {
        self.frames.iter().map(|f| f.gap)
    }

    pub(super) fn causes(&self) -> impl ExactSizeIterator<Item = Option<Cause>> + Clone + '_ {
        self.frames.iter().map(|f| f.late.map(|e| e.cause))
    }

    /// The GPU finishes a frame or two after its present returns. Put the
    /// reading under its own frame. At most eight submissions can be queued.
    #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
    pub(super) fn gpu_sample(&mut self, number: i64, wait_us: u32) {
        let mut recent = self.frames.iter_mut().rev().take(16);
        if let Some(f) = recent.find(|f| f.number.map(i64::from) == Some(number)) {
            f.gpu_wait = Some(wait_us);
        }
    }

    pub(super) fn gpu_waits(&self) -> impl ExactSizeIterator<Item = Option<u64>> + Clone + '_ {
        self.frames.iter().map(|f| f.gpu_wait.map(u64::from))
    }

    /// Room for two refreshes, so the scale stays put in normal use.
    pub(super) fn gpu_ceiling(&self) -> u64 {
        ceiling_ms(self.gpu_waits().flatten().max().unwrap_or(0)).max(40)
    }

    pub(super) fn gpu_summary(&self) -> String {
        let (count, low, high) = self
            .gpu_waits()
            .flatten()
            .fold((0, u64::MAX, 0), |(n, low, high), us| {
                (n + 1, low.min(us), high.max(us))
            });
        let ms = |us| us as f64 / 1000.;
        match count {
            0 => "No samples".into(),
            1 => format!("1 sample, {:.1} ms", ms(high)),
            _ => format!("{count} samples, {:.1} to {:.1} ms", ms(low), ms(high)),
        }
    }

    /// Some frames have a total but no stage times.
    pub(super) fn has_unsplit(&self) -> bool {
        self.pipeline_samples()
            .flatten()
            .any(|(_, parts)| parts.is_empty())
    }

    #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
    pub(super) fn events(&mut self) -> impl Iterator<Item = &mut Event> {
        self.frames.iter_mut().filter_map(|f| f.late.as_mut())
    }

    // Only a visible dashboard refresh touches scratch. No per-frame sort,
    // allocation, or independent timer for percentiles.
    pub(super) fn gap_stats(&mut self, fps: i32) -> Option<GapStats> {
        let threshold = hitch_limit(fps);
        self.scratch.clear();
        let (mut max, mut span, mut hitches) = (0, 0u64, 0);
        for frame in &self.frames {
            if let Some(gap) = frame.gap {
                self.scratch.push(gap);
                span = span.saturating_add(gap);
                hitches += usize::from(gap > threshold);
                max = max.max(gap);
            }
        }
        let count = self.scratch.len();
        if count == 0 {
            return None;
        }
        let p99 = p99(&mut self.scratch);
        Some(GapStats {
            count,
            p99,
            max,
            hitches,
            span,
        })
    }

    pub(super) fn latest_wait(&self) -> Option<u64> {
        let wait = self.frames.back()?.path[5];
        (wait != MISSING).then_some(u64::from(wait))
    }

    // Reuse commit samples. The compact view needs no copies or sorting.
    pub(super) fn gpu_peaks(&self, count: usize) -> [u64; 2] {
        self.frames
            .iter()
            .rev()
            .take(count)
            .fold([0, 0], |[a, f], s| [a.max(s.waits[0]), f.max(s.waits[1])])
    }

    pub(super) fn pipeline_ceiling(&self) -> u64 {
        ceiling_ms(
            self.frames
                .iter()
                .filter_map(|f| f.pipeline)
                .max()
                .unwrap_or(0),
        )
    }

    // Preserve missing slots instead of drawing a spurious fall to zero.
    pub(super) fn pipeline_samples(
        &self,
    ) -> impl ExactSizeIterator<Item = Option<(u64, &[u32])>> + Clone {
        self.frames.iter().map(|f| {
            let parts = &f.path[3..];
            Some((
                f.pipeline?,
                if parts.contains(&MISSING) { &[] } else { parts },
            ))
        })
    }

    pub(super) fn latest_pipeline(&self) -> String {
        self.frames
            .back()
            .and_then(|s| s.pipeline)
            .map_or_else(|| "–".into(), |us| format!("{:.1} ms", us as f64 / 1000.))
    }

    // Use the same complete frames for the p99 with Present and the stacked bar.
    // If host timing disappears, show available stages on the current
    // window. Never substitute a stale host duration or an invented zero.
    pub(super) fn breakdown(&self) -> ([Option<f64>; PARTS], bool) {
        let paired = self.frames.iter().any(|s| s.estimate.is_some());
        let mut total = [0.0; PARTS];
        let mut count = [0u32; PARTS];
        for sample in &self.frames {
            if paired && sample.estimate.is_none() {
                continue;
            }
            for (i, &part) in sample.path.iter().enumerate() {
                if part != MISSING {
                    total[i] += f64::from(part);
                    count[i] += 1;
                }
            }
        }
        (
            std::array::from_fn(|i| (count[i] > 0).then(|| total[i] / f64::from(count[i]) / 1000.)),
            paired && count.iter().all(|n| *n == count[0]),
        )
    }

    // Only called for visible HUD refreshes, outside the decoder lock.
    pub(super) fn lines(&mut self) -> [String; 2] {
        let n = self.frames.len();
        let buf = &mut self.scratch;
        buf.clear();
        buf.extend(self.frames.iter().filter_map(|s| s.pipeline));
        let coverage = |k| {
            if k == n {
                String::new()
            } else {
                format!("  ({k}/{n})")
            }
        };
        let pipe = format!(
            "Age avg / p99 / max  {} ms{}",
            stats(buf),
            coverage(buf.len())
        );
        buf.clear();
        buf.extend(self.frames.iter().filter_map(|s| s.estimate));
        let e = buf.len();
        let held = e == 0 && !self.estimates.is_empty();
        if held {
            buf.extend(self.estimates.iter().copied());
        }
        let prefix = if held { "Last p99" } else { "p99" };
        // Every frame up to its present return. GPU time is only sampled, so
        // it has no matching percentile to add here.
        let end = if buf.is_empty() {
            "–".into()
        } else {
            format!("{:.1} ms{}", p99(buf) / 1000., coverage(e))
        };
        [pipe, format!("{prefix} with Present {end}")]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn delayed_host_reports_fill_only_matching_missing_frames_once() {
        let mut hud = Hud::default();
        let t = Duration::from_micros;
        for (number, host, rtt) in [
            (-1, 0, Some(2)),
            (0, 0, None),
            (1, 32, Some(2)),
            (2, 0, Some(2)),
        ] {
            let unit = Transport {
                number,
                submitted: t(10_000),
                receive_us: 50_000,
                enqueue_us: 51_100,
                host_latency_tenths_ms: host,
                ..Default::default()
            };
            hud.fresh(
                t(18_400),
                Some(unit),
                rtt,
                [7930, 0, 230],
                [t(10_100), t(13_500), t(18_100)],
            );
        }
        let h = &mut hud.fresh;
        assert_eq!(h.fill_host(|_| 0), None);
        let reports = |frame| match frame {
            u32::MAX => 3500,
            0 => 1500,
            1 => 9999,
            _ => 0,
        };
        for _ in 0..2 {
            assert_eq!(h.fill_host(reports), Some(2.5));
            assert_eq!(h.estimates.len(), 2);
            assert_eq!(h.frames[0].estimate, Some(14_000));
            assert_eq!(h.frames[1].estimate, None); // no RTT
            assert_eq!(h.frames[1].path[0], 1500);
            assert_eq!(h.frames[2].estimate, Some(13_700)); // Moonlight wins
            assert_eq!(h.frames[3].path[0], MISSING);
            assert_eq!(h.breakdown().0[0], Some(3.35));
        }
        hud.diagnostic_boundary();
        assert_eq!(hud.fresh.fill_host(reports), None);
        assert!(hud.fresh.estimates.is_empty());
    }

    #[test]
    fn delayed_host_timing_preserves_the_full_frametime_window() {
        let mut hud = Hud::default();
        let mut at = Duration::ZERO;
        for number in 0..=WINDOW {
            at += Duration::from_micros(if number == 1 { 50_000 } else { 16_667 });
            let unit = Transport {
                number: number as i32,
                submitted: at,
                receive_us: 1000,
                enqueue_us: 1500,
                ..Default::default()
            };
            hud.fresh(at, Some(unit), Some(2), [0; 3], [at; 3]);
        }
        let h = &mut hud.fresh;
        let before = h.gap_stats(60).unwrap();
        assert_eq!(h.fill_host(|_| 3000), Some(3.0));
        assert_eq!(h.estimates.len(), WINDOW);
        assert!(h.breakdown().1);
        let after = h.gap_stats(60).unwrap();
        assert_eq!((after.count, after.max, after.hitches), (WINDOW, 50_000, 1));
        assert_eq!(after.p99, before.p99);
        assert_eq!(after.span, before.span);
    }

    #[test]
    fn pipeline_graph_tracks_latency_independently_of_cadence() {
        let mut hud = Hud::default();
        let t = Duration::from_micros;
        let mut at = t(100_000);
        let mut push = |hud: &mut Hud, elapsed, cost: Option<u64>| {
            at += t(elapsed);
            let unit = cost.map(|us| Transport {
                submitted: at - t(us),
                ..Default::default()
            });
            hud.fresh(at, unit, None, [0; 3], [at; 3]);
        };
        assert_eq!(hud.fresh.latest_pipeline(), "–");
        push(&mut hud, 16_667, Some(3_800));
        push(&mut hud, 75_000, Some(3_800));
        assert_eq!(hud.fresh.latest_pipeline(), "3.8 ms");
        assert_eq!(hud.fresh.pipeline_ceiling(), 5);
        push(&mut hud, 16_667, Some(75_000));
        assert_eq!(hud.fresh.latest_pipeline(), "75.0 ms");
        assert_eq!(hud.fresh.pipeline_ceiling(), 80);
        assert_eq!(
            hud.fresh.pipeline_samples().last().flatten().unwrap().0,
            75_000
        );
        push(&mut hud, 16_667, None);
        assert_eq!(hud.fresh.latest_pipeline(), "–");
        assert_eq!(hud.fresh.pipeline_samples().last(), Some(None));
        for _ in 1..WINDOW {
            push(&mut hud, 16_667, Some(7_000));
        }
        assert_eq!(hud.fresh.pipeline_ceiling(), 10);
        assert!(ceiling_ms(510_001) > 510);
    }

    #[test]
    fn raw_gaps_keep_freezes_and_match_benchmark_percentiles() {
        let mut hud = Hud::default();
        let mut at = Duration::from_nanos(999);
        let push = |h: &mut Hud, t| h.fresh(t, None, None, [0; 3], [t; 3]);
        push(&mut hud, at);
        assert!(hud.fresh.gap_stats(60).is_none());
        let mut gaps = vec![16_667_u64; 600];
        gaps[..8].copy_from_slice(&[
            501_123, 60_000, 50_000, 40_000, 33_333, 30_000, 25_001, 25_000,
        ]);
        for &gap in &gaps {
            at += Duration::from_micros(gap);
            push(&mut hud, at);
        }
        let reference = artemis_benchmark::Distribution::summarize(gaps.iter().map(|&v| v as f64));
        let s = hud.fresh.gap_stats(60).unwrap();
        assert_eq!((s.count, s.max, s.hitches), (600, 501_123, 7));
        assert!((s.p99 - reference.p99).abs() < 0.000001);
        assert_eq!(hud.fresh.gap_stats(30).unwrap().hitches, 2);
        assert_eq!(hud.fresh.gap_stats(40).unwrap().hitches, 4);
        assert_eq!(hud.fresh.gap_stats(120).unwrap().hitches, 7);
        assert_eq!(s.span, gaps.iter().sum::<u64>());
        assert_eq!(hud.fresh.frames.len(), WINDOW);
        at += Duration::from_micros(16_667);
        push(&mut hud, at);
        let s = hud.fresh.gap_stats(60).unwrap();
        assert_eq!((s.count, s.max, s.hitches), (600, 60_000, 6));
        hud.diagnostic_boundary();
        push(&mut hud, at);
        assert!(hud.fresh.gap_stats(60).is_none());
        push(&mut hud, at + Duration::from_nanos(25_000_001));
        assert_eq!(hud.fresh.gap_stats(60).unwrap().max, 25_001);
    }

    #[test]
    fn interval_tail_matches_sorted_reference_during_warmup_and_wrap() {
        let mut hud = Hud::default();
        let mut at = Duration::ZERO;
        let mut gaps = Vec::new();
        for n in 0..=805u64 {
            if n != 0 {
                let gap = if n == 1 {
                    4_000_001
                } else {
                    8000 + (n * 11371 % 21000)
                };
                at += Duration::from_micros(gap);
                gaps.push(gap);
            }
            hud.fresh(at, None, None, [0; 3], [at; 3]);
            let stats = hud.fresh.gap_stats(40);
            if n == 0 {
                assert!(stats.is_none());
                continue;
            }
            let stats = stats.unwrap();
            let mut raw = gaps[gaps.len().saturating_sub(WINDOW)..].to_vec();
            let count = raw.len();
            raw.sort_unstable();
            assert_eq!((stats.count, stats.max), (count, raw[count - 1]));
            let reference =
                artemis_benchmark::Distribution::summarize(raw.iter().map(|&v| v as f64));
            assert!((stats.p99 - reference.p99).abs() < 0.000001);
            assert_eq!(stats.hitches, usize::from(n <= WINDOW as u64));
        }
    }

    #[test]
    fn graph_shows_only_client_stages_and_preserves_totals_without_marks() {
        let mut hud = Hud::default();
        let t = Duration::from_micros;
        let unit = Transport {
            submitted: t(2000),
            receive_us: 1000,
            enqueue_us: 1700,
            host_latency_tenths_ms: 32,
            ..Default::default()
        };
        let waits = [7900, 2, 50];
        hud.fresh(
            t(8000),
            Some(unit),
            Some(4),
            waits,
            [t(2100), t(5100), t(7500)],
        );
        hud.fresh(t(9000), Some(unit), Some(4), waits, [t(0); 3]);
        let mut samples = hud.fresh.pipeline_samples();
        assert_eq!(
            samples.next(),
            Some(Some((6000, &[100, 3000, 2400, 450, 50][..])))
        );
        assert_eq!(samples.next(), Some(Some((7000, &[][..]))));
    }

    #[test]
    fn stage_bar_is_exclusive_and_preserves_unknowns() {
        let mut hud = Hud::default();
        let t = Duration::from_micros;
        let unit = Transport {
            submitted: t(10_000),
            receive_us: 50_000,
            enqueue_us: 51_100,
            host_latency_tenths_ms: 32,
            ..Default::default()
        };
        let marks = [t(10_100), t(13_500), t(18_100)];
        hud.fresh(t(18_400), Some(unit), Some(2), [7930, 0, 230], marks);
        let (parts, paired) = hud.fresh.breakdown();
        assert!(paired);
        assert_eq!(parts, [3.2, 1., 1.1, 0.1, 3.4, 4.6, 0.07, 0.23].map(Some));
        assert_eq!(hud.fresh.frames[0].estimate, Some(13_700));
        hud.diagnostic_boundary();
        let unknown = Transport {
            host_latency_tenths_ms: 0,
            ..unit
        };
        hud.fresh(t(18_400), Some(unknown), Some(0), [7930, 0, 230], marks);
        let (parts, paired) = hud.fresh.breakdown();
        assert!(!paired);
        assert_eq!(parts[0], None);
        assert_eq!(parts[1], Some(0.));
        assert_eq!(parts[5], Some(4.6));
    }
    #[test]
    fn samples_pair_costs_before_percentiles_and_keep_missing_coverage() {
        let mut hud = Hud::default();
        let mut at = Duration::from_secs(1);
        for i in 0..WINDOW {
            at += Duration::from_millis(if i >= WINDOW - 6 { 40 } else { 16 });
            let unit = Transport {
                submitted: at - Duration::from_millis(if i % 2 == 0 { 3 } else { 10 }),
                host_latency_tenths_ms: if i % 2 == 0 { 100 } else { 30 },
                receive_us: 100,
                enqueue_us: 1100,
                ..Default::default()
            };
            hud.fresh(
                at,
                Some(unit),
                (i > 0).then_some(4),
                [1200, 2500, 3000],
                [unit.submitted; 3],
            );
        }
        let [a, b] = hud.fresh.lines();
        assert!(a.contains("6.5 / 10.0 / 10.0"));
        assert_eq!(b, "p99 with Present 16.0 ms  (599/600)");
        assert_eq!(hud.fresh.gap_stats(60).unwrap().hitches, 6);
        assert_eq!(hud.fresh.gpu_peaks(WINDOW), [1200, 2500]);
        let (parts, paired) = hud.fresh.breakdown();
        assert!(paired);
        assert!((parts.into_iter().flatten().sum::<f64>() - 16.).abs() < 1e-9);
        assert_eq!(hud.fresh.pipeline_samples().len(), WINDOW);
        for _ in 0..WINDOW {
            at += Duration::from_millis(16);
            hud.fresh(at, None, None, [0; 3], [Duration::ZERO; 3]);
        }
        // Coverage falls to zero but the last readings stay on screen.
        assert_eq!(
            hud.fresh.lines()[1],
            "Last p99 with Present 16.0 ms  (0/600)"
        );
        // A diagnostic boundary must drop both held estimates and the gap anchor.
        hud.diagnostic_boundary();
        hud.fresh(
            at + Duration::from_secs(1),
            None,
            None,
            [0; 3],
            [Duration::ZERO; 3],
        );
        assert_eq!(hud.fresh.latest_pipeline(), "–");
        assert_eq!(hud.fresh.lines()[1], "p99 with Present –");
        assert_eq!(hud.fresh.frames.len(), 1);
    }
}
