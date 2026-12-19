//! GameStream proxy port plans. NetBird translates fixed loopback listeners.
//! WireGuard and Tailscale mirror negotiated ports directly.
use crate::ProviderId;
use std::collections::HashMap;

pub const LOOPBACK: &str = "127.0.0.1";
pub const HTTP: u16 = 47989;
pub const HTTPS: u16 = 47984;
pub const RTSP: u16 = 48010;
const TCP: [u16; 3] = [HTTP, HTTPS, RTSP];
// Include both Foundation Sunshine and standard microphone ports.
const UDP: [u16; 6] = [47998, 48000, 47999, 48001, 48002, RTSP];

pub fn offset_port(base: u16, default: u16) -> u16 {
    let port = i32::from(base) + i32::from(default) - i32::from(HTTP);
    if base == 0 || !(1..=65535).contains(&port) {
        default
    } else {
        port as u16
    }
}

pub fn tcp_ports(base: u16) -> [u16; 3] {
    TCP.map(|p| offset_port(base, p))
}
pub fn udp_ports(base: u16) -> [u16; 6] {
    UDP.map(|p| offset_port(base, p))
}

pub fn target_key(host: &str, port: Option<u16>) -> String {
    match port {
        None | Some(0 | HTTP) => host.to_owned(),
        Some(port) => format!("{host}:{port}"),
    }
}

fn parse_port(port: &str) -> Option<u16> {
    if !port.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    port.parse().ok().filter(|p| *p != 0)
}

/// A malformed suffix remains part of the host so literal IPv4 checks fail.
pub fn split_target(target: &str) -> (&str, u16) {
    if let Some((host, port)) = target.split_once(':') {
        if let Some(port) = parse_port(port) {
            return (host, port);
        }
    }
    (target, HTTP)
}

/// Distinguish no port from a supplied but invalid port. Bare IPv6 never
/// carries a port, so require brackets when a port is present.
pub(crate) fn parse_host(address: &str) -> Option<(&str, Option<u16>)> {
    let address = address.trim();
    if let Some(bracketed) = address.strip_prefix('[') {
        let (host, rest) = bracketed.split_once(']')?;
        host.parse::<std::net::Ipv6Addr>().ok()?;
        return if rest.is_empty() {
            Some((host, None))
        } else {
            Some((host, Some(parse_port(rest.strip_prefix(':')?)?)))
        };
    }
    if address.contains(['[', ']', ',', ';', '=']) || address.chars().any(char::is_whitespace) {
        return None;
    }
    match address.split_once(':') {
        Some((_, port)) if port.contains(':') => {
            address.parse::<std::net::Ipv6Addr>().ok()?;
            Some((address, None))
        }
        Some((host, port)) if !host.is_empty() => Some((host, Some(parse_port(port)?))),
        Some(_) => None,
        None => Some((address, None)),
    }
}

pub fn netbird_rtsp_url(url: &str) -> (String, Option<u16>) {
    let Some((scheme, rest)) = url.split_once("://") else {
        return (url.to_owned(), None);
    };
    let (authority, suffix) = rest.split_at(rest.find(['/', '?', '#']).unwrap_or(rest.len()));
    (
        format!("{scheme}://{LOOPBACK}:{RTSP}{suffix}"),
        parse_host(authority).and_then(|(_, port)| port),
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Protocol {
    Tcp,
    Udp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mapping {
    pub protocol: Protocol,
    pub local: u16,
    pub remote: u16,
}

/// Per-route advertised destinations. A zero advertisement restores the offset.
#[derive(Clone, Debug)]
pub struct PortMap {
    provider: ProviderId,
    base: u16,
    advertised: HashMap<u16, u16>,
}

impl PortMap {
    pub fn new(provider: ProviderId, base: u16) -> Self {
        Self {
            provider,
            base,
            advertised: HashMap::new(),
        }
    }

    fn mapping(&self, protocol: Protocol, default: u16) -> Mapping {
        let remote = self
            .advertised
            .get(&default)
            .copied()
            .unwrap_or_else(|| offset_port(self.base, default));
        let local = if self.provider == ProviderId::NetBird {
            default
        } else {
            remote
        };
        Mapping {
            protocol,
            local,
            remote,
        }
    }

    pub fn tcp(&self) -> [Mapping; 3] {
        TCP.map(|p| self.mapping(Protocol::Tcp, p))
    }
    pub fn udp(&self) -> [Mapping; 6] {
        UDP.map(|p| self.mapping(Protocol::Udp, p))
    }

    pub fn negotiate(&mut self, protocol: Protocol, local: u16, remote: u16) -> Mapping {
        if self.provider == ProviderId::NetBird {
            if matches!(local, HTTPS | RTSP | 48000 | 47998 | 47999 | 48001) {
                if remote == 0 {
                    self.advertised.remove(&local);
                } else {
                    self.advertised.insert(local, remote);
                }
            }
            self.mapping(protocol, local)
        } else {
            let port = if remote == 0 { local } else { remote };
            Mapping {
                protocol,
                local: port,
                remote: port,
            }
        }
    }
}
