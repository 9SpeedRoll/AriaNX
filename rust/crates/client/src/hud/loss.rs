//! Count finalized packets, not frames or averages of percentages. No traffic
//! supplies no denominator. The session totals outlive an empty rolling window.
#[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
use std::collections::VecDeque;

#[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
const WINDOW_MS: u64 = 5000;

#[derive(Default, Copy, Clone)]
struct Counts {
    expected: u64,
    lost: u64,
    data: u64,
    repaired: u64,
    missing: u64,
}

impl Counts {
    #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
    fn add(&mut self, rhs: Self) {
        self.expected = self.expected.saturating_add(rhs.expected);
        self.lost = self.lost.saturating_add(rhs.lost);
        self.data = self.data.saturating_add(rhs.data);
        self.repaired = self.repaired.saturating_add(rhs.repaired);
        self.missing = self.missing.saturating_add(rhs.missing);
    }

    fn rate(self, rtp: bool) -> (u64, u64) {
        if rtp {
            (self.lost, self.expected)
        } else {
            (self.missing.saturating_add(self.repaired), self.data)
        }
    }
}

// Format directly into the summary. The HUD uses decimal units, logs keep integers.
struct PacketCount {
    value: u64,
    compact: bool,
}

impl std::fmt::Display for PacketCount {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut n = self.value;
        if !self.compact || n < 1000 {
            return write!(f, "{n}");
        }
        for suffix in ['k', 'M', 'G', 'T', 'P', 'E'] {
            // Promote before rounding would give 1000.0 of the smaller unit.
            if n < 999_950 {
                let tenths = (n + 50) / 100;
                return write!(f, "{}.{}{suffix}", tenths / 10, tenths % 10);
            }
            n /= 1000;
        }
        unreachable!("a u64 fits in exa units")
    }
}

pub(super) fn percent((lost, total): (u64, u64)) -> String {
    if total == 0 {
        return "n/a".into();
    }
    let p = 100. * lost as f64 / total as f64;
    if lost > 0 && p < 0.01 {
        "<0.01%".into()
    } else {
        format!("{p:.2}%")
    }
}

#[derive(Default)]
pub(crate) struct Loss {
    #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
    buckets: VecDeque<(u64, Counts)>,
    recent: Counts,
    session: Counts,
    last: Option<u64>,
    now: u64,
}

impl Loss {
    // A video session uses a single transport. Only clear RTP exposes every
    // sequence number (including parity). Encrypted sessions have data blocks.
    #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
    pub(crate) fn observe(&mut self, now: u64, batch: [u32; 7]) {
        let [_, _, data, repaired, missing, expected, lost] = batch.map(u64::from);
        let c = Counts {
            expected,
            lost,
            data,
            repaired,
            missing,
        };
        self.now = now;
        self.session.add(c);
        if c.rate(self.rtp()).1 > 0 {
            self.last = Some(now);
        }
        if data != 0 || expected != 0 {
            self.buckets.push_back((now, c));
        }
        while self
            .buckets
            .front()
            .is_some_and(|(t, _)| now.saturating_sub(*t) >= WINDOW_MS)
        {
            self.buckets.pop_front();
        }
        self.recent = Counts::default();
        for (_, c) in &self.buckets {
            self.recent.add(*c);
        }
    }

    pub(super) fn available(&self) -> bool {
        self.last.is_some()
    }
    fn rtp(&self) -> bool {
        self.session.expected != 0
    }
    pub(super) fn title(&self) -> &'static str {
        if self.rtp() {
            "RTP loss 5s"
        } else if self.session.data > 0 {
            "Data loss 5s"
        } else {
            "Packets 5s"
        }
    }
    pub(super) fn value(&self) -> String {
        percent(self.recent.rate(self.rtp()))
    }
    /// Video packets lost for good, repaired, and the total over 5 s.
    pub(super) fn video(&self) -> Option<[u64; 3]> {
        let r = self.recent;
        (r.data > 0).then_some([r.missing, r.repaired, r.data])
    }
    pub(super) fn sampled(&self) -> bool {
        self.recent.rate(self.rtp()).1 != 0
    }
    pub(super) fn high(&self) -> bool {
        let (lost, total) = self.recent.rate(self.rtp());
        total != 0 && lost >= total.div_ceil(100)
    }

    pub(super) fn summary(&self) -> String {
        self.session_summary(true)
    }

    fn session_summary(&self, compact: bool) -> String {
        let rtp = self.rtp();
        let (lost, total) = self.session.rate(rtp);
        let label = if rtp { "RTP loss" } else { "Data loss" };
        let age = self.last.map_or(0, |at| self.now.saturating_sub(at));
        let status = if age >= 500 {
            format!("Last sample {:.1}s ago", age as f64 / 1000.)
        } else if compact {
            // The dashboard already shows what is still lost after repair.
            format!("Before FEC 5s {}", self.value())
        } else {
            format!(
                "After FEC 5s {}",
                percent((self.recent.missing, self.recent.data))
            )
        };
        let count = |value| PacketCount { value, compact };
        format!(
            "{label} session {} ({}/{})  |  {status}",
            percent((lost, total)),
            count(lost),
            count(total),
        )
    }

    #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
    pub(crate) fn log(&self) -> String {
        let rtp = self.rtp();
        let (lost, total) = self.recent.rate(rtp);
        let name = if rtp { "RTP loss" } else { "Data loss" };
        format!("{name} 5s {} ({lost}/{total}) | {} | FEC 5s repaired {} missing {} expected {} | FEC session repaired {} missing {} expected {}",
            self.value(),self.session_summary(false),self.recent.repaired,self.recent.missing,self.recent.data,
            self.session.repaired,self.session.missing,self.session.data)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn weighted_loss_despite_no_frames_and_then_no_traffic() {
        let mut l = Loss::default();
        l.observe(0, [0; 7]);
        assert_eq!(l.value(), "n/a");
        l.observe(250, [90, 70, 80, 6, 4, 100, 10]);
        l.observe(500, [900, 800, 800, 0, 0, 900, 0]);
        assert_eq!(l.value(), "1.00%");
        assert!(l.summary().contains("Before FEC 5s 1.00%"));
        assert!(l.log().contains("After FEC 5s 0.45%"));
        l.observe(1500, [0; 7]);
        assert_eq!(l.value(), "1.00%");
        assert!(l.summary().contains("1.0s ago"));
        l.observe(5250, [0; 7]);
        assert_eq!(l.value(), "0.00%");
        l.observe(5500, [0; 7]);
        assert_eq!(l.value(), "n/a");
        assert!(l.summary().contains("1.00% (10/1.0k)"));
        assert!(l.log().contains("1.00% (10/1000)"));
        assert!(l.summary().contains("5.0s ago"));
        l.observe(5750, [100, 90, 90, 0, 0, 100, 0]);
        assert_eq!(l.value(), "0.00%");
        assert!(l.summary().contains("0.91%"));
    }
    #[test]
    fn block_fallback_separates_repaired_and_missing() {
        let mut l = Loss::default();
        l.observe(500, [100, 90, 100, 8, 2, 0, 0]);
        assert_eq!(l.title(), "Data loss 5s");
        assert_eq!(l.value(), "10.00%");
        assert!(l.summary().contains("Before FEC 5s 10.00%"));
        assert_eq!(percent((1, 100000)), "<0.01%");
    }

    #[test]
    fn session_counts_round_only_for_display() {
        for (value, expected) in [
            (0, "0"),
            (999, "999"),
            (1_000, "1.0k"),
            (1_249, "1.2k"),
            (1_250, "1.3k"),
            (999_949, "999.9k"),
            (999_950, "1.0M"),
            (3_400_000, "3.4M"),
            (999_950_000, "1.0G"),
            (u64::MAX, "18.4E"),
        ] {
            let count = PacketCount {
                value,
                compact: true,
            };
            assert_eq!(count.to_string(), expected);
        }
        let mut l = Loss::default();
        l.observe(250, [0, 0, 0, 0, 0, 10_000, 1_249]);
        assert!(l.summary().contains("12.49% (1.2k/10.0k)"));
        assert!(l.log().contains("12.49% (1249/10000)"));
    }

    #[test]
    fn high_counts_do_not_wrap_or_change_the_warning_threshold() {
        let mut l = Loss::default();
        l.recent.data = u64::MAX;
        l.recent.missing = u64::MAX / 100;
        assert!(!l.high());
        l.recent.repaired = 1;
        assert!(l.high());
        l.recent.missing = u64::MAX;
        let mut counts = l.recent;
        counts.add(l.recent);
        assert_eq!(counts.rate(false), (u64::MAX, u64::MAX));
        assert!(l.high());
    }
}
