//! GameStream discovery and Wake-on-LAN. Network calls are blocking.
//! Use a worker thread and supply the client's serverinfo lookup to verify candidates.
#![forbid(unsafe_code)]

pub mod mdns;
pub mod wol;

use std::collections::HashSet;
use std::net::Ipv4Addr;

pub const DEFAULT_PORT: u16 = 47989;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DiscoveryCandidate {
    pub target_address: String,
    pub provider_id: String,
    pub peer_id: String,
    pub display_name: String,
    pub priority: i32,
}

impl DiscoveryCandidate {
    pub fn direct(address: impl Into<String>) -> Self {
        Self {
            target_address: address.into(),
            ..Self::default()
        }
    }

    pub fn is_direct(&self) -> bool {
        self.provider_id.is_empty()
    }

    /// A local routing hint only, never a peer identity or an authorization.
    pub fn is_usb(&self) -> bool {
        self.is_direct() && usb_hint(&self.target_address)
    }

    fn route(&self) -> (&str, &str, &str) {
        (&self.provider_id, &self.peer_id, &self.target_address)
    }
}

pub fn usb_hint(target: &str) -> bool {
    let host = target.split(':').next().unwrap_or_default();
    host.strip_prefix("usb-")
        .and_then(|s| s.strip_suffix(".invalid"))
        .is_some_and(|s| s.len() == 16 && s.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// Lowest priority number wins. Equal priorities retain arrival order.
pub fn ordered_candidates(mut candidates: Vec<DiscoveryCandidate>) -> Vec<DiscoveryCandidate> {
    candidates.sort_by_key(|c| c.priority);
    let mut seen = HashSet::new();
    candidates.retain(|c| {
        let (provider, peer, address) = c.route();
        !address.is_empty()
            && seen.insert((provider.to_owned(), peer.to_owned(), address.to_owned()))
    });
    candidates
}

/// Generate the existing /24 fallback list without initiating any probes.
pub fn subnet_candidates(local: Ipv4Addr) -> Vec<DiscoveryCandidate> {
    if local.is_unspecified() {
        return Vec::new();
    }
    let [a, b, c, d] = local.octets();
    (0..=255)
        .filter(|&i| i != d)
        .map(|i| DiscoveryCandidate::direct(Ipv4Addr::new(a, b, c, i).to_string()))
        .collect()
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DiscoveredHost {
    pub hostname: String,
    pub mac: String,
    pub endpoints: Vec<DiscoveryCandidate>,
}

impl DiscoveredHost {
    pub fn matches(&self, other: &Self) -> bool {
        let left = wol::normalize_mac_address(&self.mac);
        let right = wol::normalize_mac_address(&other.mac);
        if left.is_some() && left == right {
            return true;
        }
        let name_matches = !self.hostname.is_empty() && self.hostname == other.hostname;
        (name_matches || left.is_none() || right.is_none())
            && self.endpoints.iter().any(|a| {
                !a.target_address.is_empty()
                    && other.endpoints.iter().any(|b| a.route() == b.route())
            })
    }
}

/// Preserve alternate routes and never replace a usable MAC with an all-zero one.
pub fn merge_discovered_host(hosts: &mut Vec<DiscoveredHost>, mut incoming: DiscoveredHost) {
    incoming.endpoints = ordered_candidates(incoming.endpoints);
    if incoming.endpoints.is_empty() {
        return;
    }
    if let Some(host) = hosts.iter_mut().find(|host| host.matches(&incoming)) {
        if !incoming.hostname.is_empty() {
            host.hostname = incoming.hostname;
        }
        if wol::normalize_mac_address(&incoming.mac).is_some() {
            host.mac = incoming.mac;
        }
        let mut endpoints = std::mem::take(&mut host.endpoints);
        endpoints.extend(incoming.endpoints);
        host.endpoints = ordered_candidates(endpoints);
    } else {
        hosts.push(incoming);
    }
}

/// Look up each unique provider, peer and address once. Return (hostname, MAC) on a successful
/// serverinfo response, or None for an unreachable or unrelated service.
pub fn resolve_hosts(
    candidates: Vec<DiscoveryCandidate>,
    mut lookup: impl FnMut(&DiscoveryCandidate) -> Option<(String, String)>,
) -> Vec<DiscoveredHost> {
    let mut hosts = Vec::new();
    for candidate in ordered_candidates(candidates) {
        if let Some((hostname, mac)) = lookup(&candidate) {
            merge_discovered_host(
                &mut hosts,
                DiscoveredHost {
                    hostname,
                    mac,
                    endpoints: vec![candidate],
                },
            );
        }
    }
    hosts
}
