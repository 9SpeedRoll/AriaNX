use crate::ports::{target_key, HTTP, HTTPS};
use crate::ProviderId;
use std::net::Ipv4Addr;

#[derive(Debug, Clone, Default)]
pub struct Peer {
    pub id: String,
    pub name: String,
    pub addresses: Vec<Ipv4Addr>,
    pub online: bool,
    pub os: String,
    pub tcp_ports: Option<Vec<u16>>,
    pub subnets: Vec<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum PeerVerdict {
    Hidden,
    Host,
    Probe,
}

impl Peer {
    pub fn verdict(&self) -> PeerVerdict {
        if !self.online
            || self.addresses.is_empty()
            || matches!(
                self.os.to_ascii_lowercase().as_str(),
                "android" | "ios" | "ipados"
            )
        {
            PeerVerdict::Hidden
        } else if self
            .tcp_ports
            .as_ref()
            .is_some_and(|p| p.contains(&HTTP) || p.contains(&HTTPS))
        {
            PeerVerdict::Host
        } else {
            PeerVerdict::Probe
        }
    }

    pub fn display_name(&self) -> String {
        let name = self.name.trim_end_matches('.');
        if name.is_empty() {
            self.addresses
                .first()
                .map(ToString::to_string)
                .unwrap_or_default()
        } else {
            name.to_owned()
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub provider: ProviderId,
    pub peer_id: String,
    pub peer_address: Ipv4Addr,
    /// Literal host with an optional non-default HTTP port.
    pub address: String,
}

fn match_prefix(addr: Ipv4Addr, cidr: &str) -> Option<u8> {
    let (net, bits) = cidr.trim().split_once('/').unwrap_or((cidr.trim(), "32"));
    let prefix: u8 = bits.parse().ok()?;
    let net: Ipv4Addr = net.parse().ok()?;
    (prefix <= 32 && (u32::from(net) ^ u32::from(addr)).leading_zeros() >= u32::from(prefix))
        .then_some(prefix)
}

pub fn matches_allowed_ips(address: &str, allowed: &str) -> bool {
    let Ok(addr) = address.trim().parse() else {
        return false;
    };
    allowed
        .split(',')
        .any(|cidr| match_prefix(addr, cidr).is_some())
}

/// Borrow the selected provider's authenticated routing information. WireGuard
/// never synthesizes discoverable hosts from AllowedIPs or the server endpoint.
#[derive(Clone, Copy)]
pub enum Routes<'a> {
    /// The stable ID must identify the configured peer, not its slot index.
    WireGuard {
        peer_id: &'a str,
        allowed_ips: &'a str,
    },
    NetBird(&'a [Peer]),
    Tailscale(&'a [Peer]),
}

impl<'a> Routes<'a> {
    pub fn provider(self) -> ProviderId {
        match self {
            Self::WireGuard { .. } => ProviderId::WireGuard,
            Self::NetBird(_) => ProviderId::NetBird,
            Self::Tailscale(_) => ProviderId::Tailscale,
        }
    }

    pub fn peers(self) -> &'a [Peer] {
        match self {
            Self::WireGuard { .. } => &[],
            Self::NetBird(peers) | Self::Tailscale(peers) => peers,
        }
    }

    pub fn resolve(self, host: &str, port: Option<u16>) -> Option<Target> {
        let addr = host.parse::<Ipv4Addr>().ok()?;
        let (id, peer_address) = match self {
            Self::WireGuard {
                peer_id,
                allowed_ips,
            } => {
                if !matches_allowed_ips(host, allowed_ips) {
                    return None;
                }
                (peer_id, addr)
            }
            Self::NetBird(peers) | Self::Tailscale(peers) => {
                if let Some(peer) = peers.iter().find(|p| p.addresses.contains(&addr)) {
                    (peer.id.as_str(), addr)
                } else if matches!(self, Self::Tailscale(_)) {
                    // Ignore exit-node defaults to avoid capturing unrelated LAN traffic.
                    let (_, _, peer, router) = peers
                        .iter()
                        .filter_map(|peer| {
                            let router = *peer.addresses.first()?;
                            let bits = peer
                                .subnets
                                .iter()
                                .filter_map(|s| match_prefix(addr, s))
                                .max()?;
                            (bits > 0).then_some((bits, peer.online, peer, router))
                        })
                        .max_by_key(|&(bits, online, _, _)| (bits, online))?;
                    (peer.id.as_str(), router)
                } else {
                    return None;
                }
            }
        };
        Some(Target {
            provider: self.provider(),
            peer_id: id.to_owned(),
            peer_address,
            address: target_key(host, port),
        })
    }
}
