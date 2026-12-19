use std::net::IpAddr;
use std::path::{Path, PathBuf};

pub fn wireguard_path(working_dir: &Path, configured: &Path) -> PathBuf {
    if configured.as_os_str().is_empty() {
        working_dir.join("wg0.conf")
    } else {
        configured.to_owned()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Problem {
    MissingPrivateKey,
    MalformedPrivateKey,
    MissingAddress,
    MalformedAddress,
    InvalidAllowedIps,
    NoPeers,
    MultiplePeersUnsupported,
    MissingPeerPublicKey,
    MalformedPeerPublicKey,
    MalformedPeerPresharedKey,
    MalformedEndpoint,
    InvalidListenPort,
    InvalidKeepalive,
    InvalidMtu,
}

impl Problem {
    pub fn i18n_key(self) -> String {
        use Problem::*;
        let suffix = match self {
            MissingPrivateKey => "missing_private_key",
            MalformedPrivateKey => "malformed_private_key",
            MissingAddress => "missing_address",
            MalformedAddress | InvalidAllowedIps => "malformed_address",
            NoPeers => "no_peers",
            MultiplePeersUnsupported => "multiple_peers",
            MissingPeerPublicKey => "missing_peer_key",
            MalformedPeerPublicKey => "malformed_peer_key",
            MalformedPeerPresharedKey => "malformed_psk",
            MalformedEndpoint => "malformed_endpoint",
            InvalidListenPort => "listen_port",
            InvalidKeepalive => "keepalive",
            InvalidMtu => "mtu",
        };
        format!("artemis/settings/wireguard_problem_{suffix}")
    }
}

/// The parser borrows all strings, including keys, from the source buffer.
/// Intentionally no Debug implementation for either configuration type.
#[derive(Default)]
pub struct WireGuardConfig<'a> {
    pub private_key: &'a str,
    pub address: &'a str,
    pub dns: &'a str,
    pub listen_port: i32,
    pub mtu: i32,
    pub peers: Vec<WireGuardPeer<'a>>,
}

#[derive(Default)]
pub struct WireGuardPeer<'a> {
    pub public_key: &'a str,
    pub preshared_key: &'a str,
    pub endpoint: &'a str,
    pub allowed_ips: &'a str,
    invalid_allowed_ips: bool,
    pub keepalive: i32,
}

fn valid_key(value: &str) -> bool {
    value.len() == 44
        && value.ends_with('=')
        && value
            .bytes()
            .take(43)
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/'))
}

fn valid_address(value: &str) -> bool {
    let (host, bits) = match value.trim().split_once('/') {
        None => return value.trim().parse::<IpAddr>().is_ok(),
        Some(pair) => pair,
    };
    match (host.parse::<IpAddr>(), bits.parse::<u8>()) {
        (Ok(addr), Ok(prefix)) => {
            bits.bytes().all(|b| b.is_ascii_digit())
                && prefix <= if addr.is_ipv4() { 32 } else { 128 }
        }
        _ => false,
    }
}

pub(super) fn valid_ip_list(value: &str) -> bool {
    value.split(',').all(valid_address)
}

fn number(field: &mut i32, text: &str) {
    // A malformed number stays invalid even if a later line repeats it.
    if *field >= 0 {
        *field = text.parse().unwrap_or(-1);
    }
}

impl<'a> WireGuardConfig<'a> {
    pub fn parse(text: &'a str) -> Self {
        let mut config = Self::default();
        let mut section = String::new();
        for line in text.lines() {
            let line = line.split(['#', ';']).next().unwrap().trim();
            if line.starts_with('[') {
                section = line.to_ascii_lowercase();
                if section == "[peer]" {
                    config.peers.push(WireGuardPeer::default());
                }
                continue;
            }
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            let value = value.trim();
            let key = key.trim().to_ascii_lowercase();
            match section.as_str() {
                "[interface]" => match key.as_str() {
                    "privatekey" => config.private_key = value,
                    "address" => config.address = value,
                    "dns" => config.dns = value,
                    "listenport" => number(&mut config.listen_port, value),
                    "mtu" => number(&mut config.mtu, value),
                    _ => {}
                },
                "[peer]" => {
                    let peer = config.peers.last_mut().unwrap();
                    match key.as_str() {
                        "publickey" => peer.public_key = value,
                        "presharedkey" => peer.preshared_key = value,
                        "endpoint" => peer.endpoint = value,
                        "allowedips" => {
                            peer.invalid_allowed_ips |= !valid_ip_list(value);
                            peer.allowed_ips = value;
                        }
                        "persistentkeepalive" => number(&mut peer.keepalive, value),
                        _ => {}
                    }
                }
                _ => {}
            }
        }
        config
    }

    pub fn validate(&self) -> Result<(), Problem> {
        use Problem::*;
        if self.private_key.is_empty() {
            return Err(MissingPrivateKey);
        }
        if !valid_key(self.private_key) {
            return Err(MalformedPrivateKey);
        }
        if self.address.is_empty() {
            return Err(MissingAddress);
        }
        if !valid_ip_list(self.address) {
            return Err(MalformedAddress);
        }
        if !(0..=65535).contains(&self.listen_port) {
            return Err(InvalidListenPort);
        }
        if self.mtu != 0 && !(576..=1500).contains(&self.mtu) {
            return Err(InvalidMtu);
        }
        if self.peers.is_empty() {
            return Err(NoPeers);
        }
        for peer in &self.peers {
            if peer.public_key.is_empty() {
                return Err(MissingPeerPublicKey);
            }
            if !valid_key(peer.public_key) {
                return Err(MalformedPeerPublicKey);
            }
            if !peer.preshared_key.is_empty() && !valid_key(peer.preshared_key) {
                return Err(MalformedPeerPresharedKey);
            }
            if !peer.endpoint.is_empty()
                && !peer.endpoint.rsplit_once(':').is_some_and(|(host, port)| {
                    !host.is_empty() && port.parse::<u16>().is_ok_and(|p| p != 0)
                })
            {
                return Err(MalformedEndpoint);
            }
            if !(0..=65535).contains(&peer.keepalive) {
                return Err(InvalidKeepalive);
            }
            if peer.invalid_allowed_ips || !valid_ip_list(peer.allowed_ips) {
                return Err(InvalidAllowedIps);
            }
        }
        if self.peers.len() > 1 {
            return Err(MultiplePeersUnsupported);
        }
        Ok(())
    }
}
