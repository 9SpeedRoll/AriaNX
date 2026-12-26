use super::Hud;
use artemis_playback::telemetry::Transport;
use std::{collections::VecDeque, time::Duration};

pub(super) const WINDOW: usize = 240;

// Three nominal frame periods fill the chart at every source rate.
pub(super) fn ceiling_ms(fps: i32) -> f32 {
    3000.0 / fps.max(1) as f32
}

struct Sample {
    pipeline: Option<u64>,
    estimate: Option<u64>,
    gap: Option<u64>,
    waits: [u64; 3],
}

pub(super) struct History {
    frames: VecDeque<Sample>,
    /// The last estimates that existed. A still screen sends frames without host
    /// timing, and the reading should not vanish with them.
    estimates: VecDeque<u64>,
    last: Option<Duration>,
}

impl Default for History {
    fn default() -> Self {
        Self {
            frames: VecDeque::with_capacity(WINDOW),
            estimates: VecDeque::with_capacity(WINDOW),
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
        self.fresh.last = None;
    }

    /// Fresh commits only. Retained redraws never enter the window.
    pub fn fresh(
        &mut self,
        at: Duration,
        unit: Option<Transport>,
        rtt_ms: Option<u32>,
        waits: [u64; 3],
    ) {
        let h = &mut self.fresh;
        let gap = h.last.replace(at).and_then(|p| at.checked_sub(p)).map(us);
        let pipeline = unit.and_then(|u| at.checked_sub(u.submitted)).map(us);
        // Estimate host processing + symmetric transit + reassembly + client.
        // Transport timestamps share a clock only with each other. Input,
        // panel scanout and any delay after present returns are unmeasured.
        let estimate = (|| {
            let u = unit?;
            if u.host_latency_tenths_ms == 0 || u.receive_us == 0 {
                return None;
            }
            let receive = u.enqueue_us.checked_sub(u.receive_us)?;
            let network = u64::from(rtt_ms?) * 500;
            let host = u64::from(u.host_latency_tenths_ms) * 100;
            receive.checked_add(network + host)?.checked_add(pipeline?)
        })();
        if let Some(estimate) = estimate {
            if h.estimates.len() == WINDOW {
                h.estimates.pop_front();
            }
            h.estimates.push_back(estimate);
        }
        if h.frames.len() == WINDOW {
            h.frames.pop_front();
        }
        h.frames.push_back(Sample {
            pipeline,
            estimate,
            gap,
            waits,
        });
    }
}

fn us(d: Duration) -> u64 {
    d.as_micros() as u64
}

fn stats(values: &mut [u64], max: bool) -> String {
    if values.is_empty() {
        return "–".into();
    }
    values.sort_unstable();
    let n = values.len();
    let mean = values.iter().map(|&x| x as f64).sum::<f64>() / n as f64;
    let p99 = values[(99 * n).div_ceil(100) - 1];
    let mut text = format!("{:.1} / {:.1}", mean / 1000., p99 as f64 / 1000.);
    if max {
        text.push_str(&format!(" / {:.1}", values[n - 1] as f64 / 1000.));
    }
    text
}

impl History {
    // Reuse commit samples. The compact view needs no copies or sorting.
    pub(super) fn gpu_peaks(&self, count: usize) -> [u64; 2] {
        self.frames
            .iter()
            .rev()
            .take(count)
            .fold([0, 0], |[a, f], s| [a.max(s.waits[0]), f.max(s.waits[1])])
    }

    pub(super) fn levels(&self, fps: i32) -> impl ExactSizeIterator<Item = f32> + '_ {
        let top = ceiling_ms(fps) * 1000.;
        self.frames
            .iter()
            .map(move |f| (f.gap.unwrap_or(0) as f32 / top).min(1.))
    }

    // Display the last point at dashboard refresh time. The graph clips
    // stalls to its ceiling, but the number must keep the actual interval.
    pub(super) fn latest_gap(&self) -> String {
        self.frames
            .back()
            .and_then(|s| s.gap)
            .map_or_else(|| "–".into(), |us| format!("{:.1} ms", us as f64 / 1000.))
    }

    // Only called for visible HUD refreshes, outside the decoder lock.
    pub(super) fn lines(&self) -> [String; 3] {
        let mut buf = [0u64; WINDOW];
        let mut collect = |field: fn(&Sample) -> Option<u64>, max| {
            let mut n = 0;
            for x in self.frames.iter().filter_map(field) {
                buf[n] = x;
                n += 1;
            }
            (stats(&mut buf[..n], max), n)
        };
        let (pipe, p) = collect(|s| s.pipeline, true);
        let e = collect(|s| s.estimate, false).1;
        let mut held = 0;
        for &value in &self.estimates {
            buf[held] = value;
            held += 1;
        }
        let end = stats(&mut buf[..held], false);
        let n = self.frames.len();
        let mut peaks = [0; 3];
        let mut count = 0;
        for f in &self.frames {
            for (peak, value) in peaks.iter_mut().zip(f.waits) {
                *peak = (*peak).max(value);
            }
            if let Some(gap) = f.gap {
                buf[count] = gap;
                count += 1;
            }
        }
        let mut low = "–".to_owned();
        if count >= 100 {
            let k = count.div_ceil(100);
            buf[..count].sort_unstable();
            let total = buf[count - k..count].iter().sum::<u64>();
            if total > 0 {
                low = format!("{:.1}", 1e6 * k as f64 / total as f64);
            }
        }
        let [a, f, r] = peaks.map(|v| v as f64 / 1000.);
        let gpu = if n == 0 {
            "–".into()
        } else {
            format!("{a:.1} / {f:.1} / {r:.1}")
        };
        [
            format!("Pipeline avg / p99 / max  {pipe} ms  ({p}/{n})"),
            format!("Est. E2E avg / p99  {end} ms  ({e}/{n})     1% low  {low} FPS"),
            format!("GPU peak acquire / fence / present  {gpu} ms"),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn live_gap_is_the_latest_unclipped_interval() {
        let mut hud = Hud::default();
        assert_eq!(ceiling_ms(60), 50.);
        assert_eq!(ceiling_ms(30), 100.);
        assert_eq!(hud.fresh.latest_gap(), "–");
        hud.fresh(Duration::ZERO, None, None, [0; 3]);
        assert_eq!(hud.fresh.latest_gap(), "–");
        hud.fresh(Duration::from_micros(16_667), None, None, [0; 3]);
        assert_eq!(hud.fresh.latest_gap(), "16.7 ms");
        hud.fresh(Duration::from_micros(91_667), None, None, [0; 3]);
        assert_eq!(hud.fresh.latest_gap(), "75.0 ms");
        assert_eq!(hud.fresh.levels(60).last(), Some(1.0));
        assert_eq!(hud.fresh.levels(30).last(), Some(0.75));
    }
    #[test]
    fn samples_pair_costs_before_percentiles_and_keep_missing_coverage() {
        let mut hud = Hud::default();
        let mut at = Duration::from_secs(1);
        for i in 0..240 {
            at += Duration::from_millis(if i >= 237 { 40 } else { 16 });
            let unit = Transport {
                submitted: at - Duration::from_millis(if i % 2 == 0 { 3 } else { 10 }),
                host_latency_tenths_ms: if i % 2 == 0 { 100 } else { 30 },
                receive_us: 100,
                enqueue_us: 1100,
                ..Default::default()
            };
            hud.fresh(at, Some(unit), (i > 0).then_some(4), [1200, 2500, 3000]);
        }
        let [a, b, c] = hud.fresh.lines();
        assert!(a.contains("6.5 / 10.0 / 10.0"));
        assert!(b.contains("16.0 / 16.0 ms  (239/240)"));
        assert!(b.contains("25.0 FPS"));
        assert!(c.contains("1.2 / 2.5 / 3.0"));
        assert_eq!(hud.fresh.levels(60).len(), WINDOW);
        for _ in 0..WINDOW {
            at += Duration::from_millis(16);
            hud.fresh(at, None, None, [0; 3]);
        }
        // Coverage falls to zero but the last readings stay on screen.
        assert!(hud.fresh.lines()[1].contains("16.0 / 16.0 ms  (0/240)"));
        // A diagnostic boundary must drop both held estimates and the gap anchor.
        hud.diagnostic_boundary();
        hud.fresh(at + Duration::from_secs(1), None, None, [0; 3]);
        assert_eq!(hud.fresh.latest_gap(), "–");
        assert!(!hud.fresh.lines()[1].contains("16.0 / 16.0 ms"));
        assert_eq!(hud.fresh.frames.len(), 1);
    }
}
