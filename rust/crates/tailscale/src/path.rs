pub type TxId = [u8; 12];
use std::{
    collections::VecDeque,
    net::SocketAddrV4,
    time::{Duration, Instant},
};

pub const MAX_CANDIDATES: usize = 16;
const HEARTBEAT: Duration = Duration::from_secs(3);
const TIMEOUT: Duration = Duration::from_secs(5);
const TRUST: Duration = Duration::from_millis(6500);

pub(crate) fn valid(ep: SocketAddrV4) -> bool {
    !ep.ip().is_unspecified() && ep.port() != 0
}
pub fn endpoint(text: &str) -> Option<SocketAddrV4> {
    text.parse().ok().filter(|ep| valid(*ep))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Direct {
    pub endpoint: SocketAddrV4,
    pub rtt_ms: u32,
}

#[derive(Default)]
pub struct DirectPath {
    candidates: VecDeque<(SocketAddrV4, Option<Instant>)>,
    pending: VecDeque<(TxId, SocketAddrV4, Instant)>,
    best: Option<(Direct, Instant)>,
}
impl DirectPath {
    pub fn add(&mut self, ep: SocketAddrV4) {
        if !valid(ep) || self.candidates.iter().any(|(addr, _)| *addr == ep) {
            return;
        }
        if self.candidates.len() == MAX_CANDIDATES {
            self.candidates.pop_front();
        }
        self.candidates.push_back((ep, None));
    }
    pub fn due(&mut self, now: Instant) -> Vec<SocketAddrV4> {
        self.pending
            .retain(|(_, _, sent)| now.duration_since(*sent) <= TIMEOUT);
        self.candidates
            .iter()
            .filter(|(_, sent)| sent.is_none_or(|t| now.duration_since(t) >= HEARTBEAT))
            .map(|(ep, _)| *ep)
            .collect()
    }
    pub fn sent(&mut self, tx: TxId, ep: SocketAddrV4, now: Instant) {
        if !valid(ep) {
            return;
        }
        if let Some((_, last)) = self.candidates.iter_mut().find(|(addr, _)| *addr == ep) {
            *last = Some(now);
        }
        if self.pending.len() == 4 * MAX_CANDIDATES {
            self.pending.pop_front();
        }
        self.pending.push_back((tx, ep, now));
    }
    /// Call only for authenticated disco replies from this peer.
    pub fn pong(&mut self, tx: TxId, from: SocketAddrV4, now: Instant) -> Option<u32> {
        let i = self.pending.iter().position(|(id, _, _)| *id == tx)?;
        let (_, ep, sent) = self.pending.remove(i)?;
        let elapsed = now.checked_duration_since(sent)?;
        if ep != from || elapsed > TIMEOUT {
            return None;
        }
        let rtt_ms = elapsed.as_millis() as u32;
        if self
            .best(now)
            .is_none_or(|old| from == old.endpoint || rtt_ms * 10 < old.rtt_ms * 9)
        {
            self.best = Some((
                Direct {
                    endpoint: from,
                    rtt_ms,
                },
                now,
            ));
        }
        Some(rtt_ms)
    }
    pub fn best(&self, now: Instant) -> Option<Direct> {
        self.best
            .filter(|(_, t)| now.duration_since(*t) <= TRUST)
            .map(|(path, _)| path)
    }
    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

/// Per-peer reporting has a longer freshness window than probe selection.
#[derive(Debug, PartialEq, Eq)]
pub enum Path {
    Direct(Direct),
    Derp(u16),
    Unknown,
}
#[derive(Default)]
pub struct PathState {
    pub derp: Option<u16>,
    direct: Option<(Direct, Instant)>,
    probe: Option<Instant>,
}
impl PathState {
    pub fn begin_probe(&mut self, now: Instant) {
        self.probe = Some(now);
    }
    pub fn probing(&self, now: Instant) -> bool {
        self.probe
            .is_some_and(|t| now.duration_since(t) <= HEARTBEAT)
    }
    pub fn confirmed(&mut self, direct: Direct, now: Instant) {
        self.probe = None;
        self.direct = Some((direct, now));
    }
    pub fn packet(&mut self, now: Instant) {
        if let Some((_, t)) = &mut self.direct {
            *t = now;
        }
    }
    pub fn lost(&mut self) {
        self.direct = None;
        self.probe = None;
    }
    pub fn current(&mut self, now: Instant) -> Path {
        if let Some((path, last)) = self.direct {
            if now.duration_since(last) <= Duration::from_secs(15) {
                return Path::Direct(path);
            }
            self.direct = None;
        }
        self.derp.map_or(Path::Unknown, Path::Derp)
    }
}
