//! Add Host shortcuts and per-provider probe results. No network probes here.
use crate::{Peer, ProviderId};
use std::collections::{HashMap, HashSet};
use std::net::Ipv4Addr;
use std::sync::Mutex;
use std::time::{Duration, Instant};

#[derive(Debug, PartialEq, Eq)]
pub struct SubnetShortcut {
    pub subnet: String,
    pub input_prefix: String,
    pub via_name: String,
    pub peer_id: String,
}

/// Prefill whole octets only, always leaving the last octet for input.
pub fn subnet_input_prefix(cidr: &str) -> Option<String> {
    let (network, bits) = cidr.split_once('/')?;
    network.parse::<Ipv4Addr>().ok()?;
    if !bits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let bits: usize = bits.parse().ok()?;
    if !(8..=32).contains(&bits) {
        return None;
    }
    let (end, _) = network.match_indices('.').nth((bits / 8).min(3) - 1)?;
    Some(network[..=end].to_owned())
}

pub fn subnet_shortcuts(peers: &[Peer]) -> Vec<SubnetShortcut> {
    let mut seen = HashSet::new();
    let mut shortcuts = Vec::new();
    for peer in peers.iter().filter(|p| p.online) {
        for subnet in &peer.subnets {
            if !seen.insert(subnet) {
                continue;
            }
            if let Some(input_prefix) = subnet_input_prefix(subnet) {
                shortcuts.push(SubnetShortcut {
                    subnet: subnet.clone(),
                    input_prefix,
                    via_name: peer.display_name(),
                    peer_id: peer.id.clone(),
                });
            }
        }
    }
    shortcuts
}

struct Probe {
    is_host: bool,
    at: Instant,
}

/// Use one cache for the session. Refresh drops misses and retains known hosts.
#[derive(Default)]
pub struct ProbeCache {
    results: Mutex<HashMap<(ProviderId, String), Probe>>,
}

impl ProbeCache {
    pub const NEGATIVE_TTL: Duration = Duration::from_secs(600);

    pub fn lookup(&self, provider: ProviderId, peer_id: &str, now: Instant) -> Option<bool> {
        let results = self.results.lock().unwrap();
        let probe = results.get(&(provider, peer_id.to_owned()))?;
        (probe.is_host || now.saturating_duration_since(probe.at) <= Self::NEGATIVE_TTL)
            .then_some(probe.is_host)
    }

    pub fn store(&self, provider: ProviderId, peer_id: &str, is_host: bool, at: Instant) {
        self.results
            .lock()
            .unwrap()
            .insert((provider, peer_id.to_owned()), Probe { is_host, at });
    }

    pub fn forget_misses(&self) {
        self.results
            .lock()
            .unwrap()
            .retain(|_, probe| probe.is_host);
    }

    pub fn clear(&self) {
        self.results.lock().unwrap().clear();
    }
}
