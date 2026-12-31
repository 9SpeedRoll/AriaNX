//! Say where a late picture was held up, or that nobody can tell. The live
//! panel and saved recordings share this, so both reach the same answer.
//!
//! The interval between two shown pictures is the interval between their
//! arrivals plus the change in time spent on this console. Whichever part
//! holds at least half of the excess explains it. A gap in arrival alone never
//! blames the PC or the network: a still scene sends no pictures either.

const RTP_CLOCK_HZ: i64 = 90_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cause {
    /// A picture was ready here but shown late.
    Processing,
    /// No new picture arrived. Why is not known from here.
    Waiting,
    /// Pictures arrived later than they were sent, with ping or repair to match.
    Network,
    /// The PC reported spending that much longer on the picture.
    Host,
    /// Packets never arrived and a picture is missing because of it.
    Loss,
    Unknown,
}

impl Cause {
    pub const ALL: [Self; 6] = [
        Self::Processing,
        Self::Waiting,
        Self::Network,
        Self::Host,
        Self::Loss,
        Self::Unknown,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::Processing => "Processing delay",
            Self::Waiting => "Waiting for video",
            Self::Network => "Network delay",
            Self::Host => "Host delay",
            Self::Loss => "Network loss",
            Self::Unknown => "Unknown",
        }
    }
}

/// One shown picture. Both times are on the playback clock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Shown {
    pub number: i64,
    pub ready_us: i64,
    pub at_us: i64,
}

/// One complete picture from the network, shown or not.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Arrived {
    pub number: i64,
    /// Only differences are used, so any steady clock will do.
    pub ready_us: i64,
    pub rtp: u32,
    /// Zero if the PC sent no timing, as for a repeated picture.
    pub host_us: i64,
    pub repaired: bool,
}

/// Packet counts since the previous sample, and the ping at its end.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LinkSample {
    /// Playback clock, like `Shown`.
    pub at_us: i64,
    pub span_us: i64,
    pub repaired: i64,
    /// Video packets that repair could not bring back.
    pub missing: i64,
    /// Gaps in the packet sequence before repair. Zero when encrypted.
    pub lost: i64,
    /// Negative without a reading.
    pub ping_ms: i64,
    pub ping_variance_ms: i64,
}

/// Column names of `LinkSample::row` in a recording.
pub const LINK_COLUMNS: [&str; 7] = [
    "sampled_us",
    "span_us",
    "repaired_packets",
    "missing_packets",
    "lost_packets",
    "ping_ms",
    "ping_variance_ms",
];

impl LinkSample {
    pub fn row(self) -> [i64; LINK_COLUMNS.len()] {
        [
            self.at_us,
            self.span_us,
            self.repaired,
            self.missing,
            self.lost,
            self.ping_ms,
            self.ping_variance_ms,
        ]
    }
}

impl From<[i64; LINK_COLUMNS.len()]> for LinkSample {
    fn from(
        [at_us, span_us, repaired, missing, lost, ping_ms, ping_variance_ms]: [i64; 7],
    ) -> Self {
        Self {
            at_us,
            span_us,
            repaired,
            missing,
            lost,
            ping_ms,
            ping_variance_ms,
        }
    }
}

/// The longest wait for a picture inside one late interval.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Wait {
    from_us: i64,
    to_us: i64,
    excess_us: i64,
    /// Picture numbers were skipped.
    skipped: bool,
    /// Arrived this much later than the sender's clock explains.
    late_us: Option<i64>,
    host_change_us: Option<i64>,
    repaired: bool,
}

/// What the picture times alone say. Fixed size, so it can be kept per picture.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Origin {
    #[default]
    Unknown,
    Ready,
    Incoming(Wait),
}

/// Smaller changes are ordinary jitter, as in the arrival statistics.
const MARGIN_US: i64 = 5_000;
/// The control channel can report a ping a little after the gap it explains.
const PING_LAG_US: i64 = 1_000_000;
const PING_BASE_US: i64 = 10_000_000;
const PING_RISE_MS: i64 = 10;
/// Readings needed before a rise means anything, and the most that are used.
const PING_READINGS: usize = 4;
const PING_WINDOW: usize = 40;

impl Origin {
    /// `arrivals` must be in order and reach from `previous` to `next`. Without
    /// them, two consecutive pictures still carry their own arrival times.
    pub fn find(
        period_us: i64,
        previous: Shown,
        next: Shown,
        arrivals: impl IntoIterator<Item = Arrived>,
    ) -> Self {
        let timed = |s: Shown| s.number >= 0 && s.ready_us > 0 && s.ready_us <= s.at_us;
        if !timed(previous) || !timed(next) || next.number <= previous.number {
            return Self::Unknown;
        }
        let excess = next
            .at_us
            .saturating_sub(previous.at_us)
            .saturating_sub(period_us);
        let half = |us: i64| us.saturating_mul(2) >= excess;

        let mut last: Option<Arrived> = None;
        let mut shift = 0;
        let mut longest: Option<Wait> = None;
        for a in arrivals {
            let Some(p) = last else {
                if a.number == previous.number {
                    shift = previous.ready_us.saturating_sub(a.ready_us);
                    last = Some(a);
                }
                continue;
            };
            if a.number <= p.number || a.number > next.number || a.ready_us < p.ready_us {
                break;
            }
            let wait = Wait::between(p, a, shift, period_us);
            if longest.is_none_or(|w| wait.excess_us > w.excess_us) {
                longest = Some(wait);
            }
            last = Some(a);
            if a.number == next.number {
                break;
            }
        }
        if last.is_none_or(|a| a.number != next.number) {
            if next.number != previous.number + 1 || next.ready_us < previous.ready_us {
                return Self::Unknown;
            }
            let bare = |s: Shown| Arrived {
                number: s.number,
                ready_us: s.ready_us,
                ..Default::default()
            };
            longest = Some(Wait::between(bare(previous), bare(next), 0, period_us));
        }
        match longest {
            Some(wait) if half(wait.excess_us) => Self::Incoming(wait),
            // Every arrival took less than half, so the rest passed in here.
            Some(_) => Self::Ready,
            None => Self::Unknown,
        }
    }

    /// Settle the cause with the packet and ping samples around the gap.
    pub fn cause<'a>(self, samples: impl Iterator<Item = &'a LinkSample> + Clone) -> Cause {
        let wait = match self {
            Self::Unknown => return Cause::Unknown,
            Self::Ready => return Cause::Processing,
            Self::Incoming(wait) => wait,
        };
        let during = samples
            .clone()
            .filter(|s| s.at_us > wait.from_us && s.at_us.saturating_sub(s.span_us) < wait.to_us);
        // A skipped number alone can also follow a decoder restart here. Only
        // `missing` counts video data that stayed lost. `lost` includes parity
        // and can follow the repair of the same packets by a tick or more.
        if wait.skipped && during.clone().any(|s| s.missing > 0) {
            return Cause::Loss;
        }
        let explains = |us: i64| us >= MARGIN_US && us.saturating_mul(2) >= wait.excess_us;
        let host = wait.host_change_us.unwrap_or(0);
        if explains(host) {
            return Cause::Host;
        }
        let late = wait.late_us.map_or(0, |us| us.saturating_sub(host.max(0)));
        if explains(late)
            && (wait.repaired || during.clone().any(|s| s.repaired > 0) || spike(wait, samples))
        {
            return Cause::Network;
        }
        if wait.skipped {
            Cause::Unknown
        } else {
            Cause::Waiting
        }
    }

    /// No later sample can change the cause.
    pub fn settled(self, now_us: i64) -> bool {
        match self {
            Self::Incoming(wait) => now_us > wait.to_us.saturating_add(PING_LAG_US),
            _ => true,
        }
    }

    /// The samples `cause` can use, as playback times.
    pub(crate) fn window(self) -> Option<[i64; 2]> {
        match self {
            Self::Incoming(w) => Some([
                w.from_us.saturating_sub(PING_BASE_US),
                // The packet count that covers the end can come a tick later.
                w.to_us.saturating_add(PING_LAG_US),
            ]),
            _ => None,
        }
    }
}

impl Wait {
    fn between(a: Arrived, b: Arrived, shift: i64, period_us: i64) -> Self {
        let gap = b.ready_us.saturating_sub(a.ready_us);
        // A repeated picture has no PC timing, and its stream time is not when
        // it was captured. Neither can then show that it was late.
        let timed = a.host_us > 0 && b.host_us > 0;
        let ticks = i64::from(b.rtp.wrapping_sub(a.rtp));
        let sent = (1..=30 * RTP_CLOCK_HZ)
            .contains(&ticks)
            .then_some(ticks * 1_000_000 / RTP_CLOCK_HZ);
        Self {
            from_us: a.ready_us.saturating_add(shift),
            to_us: b.ready_us.saturating_add(shift),
            excess_us: gap.saturating_sub(period_us),
            skipped: b.number != a.number + 1,
            late_us: sent.filter(|_| timed).map(|us| gap.saturating_sub(us)),
            host_change_us: timed.then(|| b.host_us.saturating_sub(a.host_us)),
            repaired: b.repaired,
        }
    }
}

/// Did the ping, or how much it varies, jump above its usual level?
fn spike<'a>(wait: Wait, samples: impl Iterator<Item = &'a LinkSample> + Clone) -> bool {
    let readings = || samples.clone().filter(|s| s.ping_ms >= 0);
    let rose = |value: fn(&LinkSample) -> i64| {
        let mut before = [0; PING_WINDOW];
        let mut n = 0;
        for s in readings().filter(|s| {
            s.at_us <= wait.from_us && s.at_us > wait.from_us.saturating_sub(PING_BASE_US)
        }) {
            before[n % PING_WINDOW] = value(s);
            n += 1;
        }
        let before = &mut before[..n.min(PING_WINDOW)];
        if before.len() < PING_READINGS {
            return false;
        }
        before.sort_unstable();
        let usual = before[before.len() / 2];
        let limit = usual.saturating_add(PING_RISE_MS.max(usual / 2));
        readings().any(|s| {
            s.at_us > wait.from_us
                && s.at_us <= wait.to_us.saturating_add(PING_LAG_US)
                && value(s) >= limit
        })
    };
    rose(|s| s.ping_ms) || rose(|s| s.ping_variance_ms)
}
