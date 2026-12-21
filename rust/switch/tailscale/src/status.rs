//! One bounded, selection-local report. No map, endpoint, peer ID, region,
//! control response or login text crosses this boundary.
use crate::runtime::Driver;
use std::sync::{Arc, Mutex};
use tsnx_core::{engine::Path, time::Instant};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Control {
    #[default]
    Connecting,
    Approval,
    Connected,
    Retrying,
    Offline,
    SignInRequired,
    Stopped,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Transport {
    Direct,
    PeerRelay,
    Derp,
    WaitingForRelay,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Report {
    pub control: Control,
    pub transport: Option<Transport>,
    pub recent: bool,
    pub rtt_ms: Option<u32>,
}

#[derive(Clone, Default)]
pub struct Monitor(
    Arc<Mutex<Report>>,
    Arc<Mutex<Option<(std::time::Instant, crate::UdpReport)>>>,
);
impl Monitor {
    // The presentation loop must never wait for a network thread.
    pub fn stream(&self) -> Option<(Report, crate::UdpReport)> {
        let (at, udp) = self.1.try_lock().ok()?.as_ref().copied()?;
        let route = *self.0.try_lock().ok()?;
        (!route.recent && at.elapsed() < std::time::Duration::from_secs(3)).then_some((route, udp))
    }
    pub(super) fn publish_udp(&self, report: Option<crate::UdpReport>) {
        *self.1.lock().unwrap() = report.map(|r| (std::time::Instant::now(), r));
    }
    pub fn read(&self) -> Report {
        *self.0.lock().unwrap()
    }
}

pub(super) struct Tracking {
    pub monitor: Monitor,
    pub control: Control,
    pub offline: bool,
    pub since: Instant,
    pub recent: Option<artemis_tailscale::Key>,
}

impl Tracking {
    pub fn new(monitor: Monitor) -> Self {
        Self {
            monitor,
            control: Control::Connecting,
            offline: false,
            since: Instant::from_nanos(0),
            recent: None,
        }
    }
    pub fn stop(&self) {
        self.monitor.publish_udp(None);
        *self.monitor.0.lock().unwrap() = Report {
            control: if self.control == Control::SignInRequired {
                Control::SignInRequired
            } else {
                Control::Stopped
            },
            ..Report::default()
        };
    }
}

impl Driver {
    pub(super) fn publish_status(&self) {
        let tracking = &self.tracking;
        let mut report = Report {
            control: if tracking.offline {
                Control::Offline
            } else {
                tracking.control
            },
            ..Report::default()
        };
        if matches!(report.control, Control::Connected | Control::Retrying) {
            let key = self
                .active
                .as_ref()
                .map(|(_, key, _)| key)
                .or(tracking.recent.as_ref());
            if let Some((path, latency, ready)) =
                key.and_then(|key| self.engine.artemis_path(key, tracking.since))
            {
                report.transport = match (path, ready) {
                    (Path::Direct, true) => Some(Transport::Direct),
                    (Path::PeerRelay, true) => Some(Transport::PeerRelay),
                    (Path::Derp(_), true) => Some(Transport::Derp),
                    (Path::Derp(_), false) if self.active.is_some() => {
                        Some(Transport::WaitingForRelay)
                    }
                    _ => None,
                };
                report.recent = report.transport.is_some() && self.active.is_none();
                if ready {
                    report.rtt_ms = latency.and_then(|d| d.as_millis().try_into().ok());
                }
            }
        }
        *tracking.monitor.0.lock().unwrap() = report;
    }
}
