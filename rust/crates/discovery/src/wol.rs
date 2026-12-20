//! Wake-on-LAN target selection, packet construction and UDP delivery.
use crate::DEFAULT_PORT;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::io;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, ToSocketAddrs, UdpSocket};

mod store;
pub use store::WakeOnLanOverridesStore;

#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WakeOnLanOverride {
    pub mac: String,
    pub address: String,
    /// An explicit UDP port replaces both static and Sunshine-relative ports.
    pub port: u16,
    pub secure_on_password: String,
    /// Extra sends per destination after the first packet.
    pub resend_attempts: u8,
}

impl WakeOnLanOverride {
    pub fn has_usable_override_mac(&self) -> bool {
        normalize_mac_address(&self.mac).is_some()
    }

    pub fn can_wake(&self, stored_mac: &str) -> bool {
        self.has_usable_override_mac() || normalize_mac_address(stored_mac).is_some()
    }
}

pub fn normalize_mac_address(value: &str) -> Option<String> {
    let mut normalized = String::with_capacity(12);
    for ch in value.bytes() {
        if ch.is_ascii_whitespace() || matches!(ch, b':' | b'-') {
            continue;
        }
        if !ch.is_ascii_hexdigit() || normalized.len() == 12 {
            return None;
        }
        normalized.push(ch.to_ascii_uppercase() as char);
    }
    (normalized.len() == 12 && normalized != "000000000000").then_some(normalized)
}

fn six_bytes(value: &str) -> Option<[u8; 6]> {
    let hex = normalize_mac_address(value)?;
    let mut bytes = [0; 6];
    for (i, byte) in bytes.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(bytes)
}

/// Reject invalid credentials instead of silently sending a classic frame.
pub fn build_magic_packet(mac: &str, secure_on_password: &str) -> Option<Vec<u8>> {
    let mac = six_bytes(mac)?;
    let mut packet = vec![0xff; 6];
    for _ in 0..16 {
        packet.extend_from_slice(&mac);
    }
    if !secure_on_password.is_empty() {
        packet.extend_from_slice(&six_bytes(secure_on_password)?);
    }
    Some(packet)
}

pub fn wake_target_ports(settings: &WakeOnLanOverride, base_port: u16) -> Vec<u16> {
    if settings.port != 0 {
        return vec![settings.port];
    }
    let mut ports = vec![9, 47009];
    let base = if base_port == 0 {
        DEFAULT_PORT
    } else {
        base_port
    };
    for offset in [9, 10, 11, 13, 21] {
        // Never wrap a high custom base into an unrelated low port.
        if let Some(port) = base.checked_add(offset) {
            if !ports.contains(&port) {
                ports.push(port);
            }
        }
    }
    ports
}

/// Broadcast is opt-in. The platform may supply the current IPv4 interface
/// and netmask to include the directed broadcast before the limited broadcast.
#[derive(Clone, Copy, Debug, Default)]
pub enum Broadcast {
    #[default]
    Disabled,
    Limited,
    Subnet {
        address: Ipv4Addr,
        mask: Ipv4Addr,
    },
}

pub fn wake_target_addresses(
    settings: &WakeOnLanOverride,
    addresses: &[String],
    broadcast: Broadcast,
) -> Vec<String> {
    let mut targets = Vec::new();
    let mut push = |address: &String| {
        if !address.is_empty() && !targets.contains(address) {
            targets.push(address.clone());
        }
    };
    push(&settings.address);
    for address in addresses {
        push(address);
    }
    if let Broadcast::Subnet { address, mask } = broadcast {
        let directed = Ipv4Addr::from(u32::from(address) | !u32::from(mask));
        push(&directed.to_string());
    }
    if !matches!(broadcast, Broadcast::Disabled) {
        push(&Ipv4Addr::BROADCAST.to_string());
    }
    targets
}

fn split_address(value: &str) -> Option<(&str, u16)> {
    let (host, suffix) = if let Some(bracketed) = value.strip_prefix('[') {
        let (host, suffix) = bracketed.split_once(']')?;
        host.parse::<Ipv6Addr>().ok()?;
        (host, suffix)
    } else if value.parse::<Ipv6Addr>().is_ok() {
        (value, "")
    } else {
        value.split_at(value.find(':').unwrap_or(value.len()))
    };
    if host.is_empty() {
        return None;
    }
    if suffix.is_empty() {
        return Some((host, DEFAULT_PORT));
    }
    let digits = suffix.strip_prefix(':')?;
    if !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let port = digits.parse::<u16>().ok()?;
    (port != 0).then_some((host, port))
}

fn wake_socket(address: SocketAddr) -> io::Result<UdpSocket> {
    if address.is_ipv4() {
        let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
        socket.set_broadcast(true)?;
        Ok(socket)
    } else {
        UdpSocket::bind((Ipv6Addr::UNSPECIFIED, 0))
    }
}

/// Resolve each target once and try all unique destinations. Returns the
/// number of datagrams accepted locally, or the last error if none succeeded.
/// This does not confirm that the host woke up.
pub fn wake_up_host(
    stored_mac: &str,
    addresses: &[String],
    settings: &WakeOnLanOverride,
    broadcast: Broadcast,
) -> io::Result<usize> {
    wake_up_host_checked(
        stored_mac,
        addresses,
        settings,
        broadcast,
        |host, base| Ok((host, base).to_socket_addrs()?.collect()),
        |_| Ok(()),
    )
}

/// Use a controlled resolver and check each actual destination before sending.
/// A denied route aborts the operation, including queued broadcasts and retries.
pub fn wake_up_host_checked(
    stored_mac: &str,
    addresses: &[String],
    settings: &WakeOnLanOverride,
    broadcast: Broadcast,
    mut resolve: impl FnMut(&str, u16) -> io::Result<Vec<SocketAddr>>,
    mut permit: impl FnMut(SocketAddr) -> io::Result<()>,
) -> io::Result<usize> {
    let mac = if settings.has_usable_override_mac() {
        &settings.mac
    } else {
        stored_mac
    };
    let payload = build_magic_packet(mac, &settings.secure_on_password).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "Invalid MAC or SecureOn password",
        )
    })?;
    let mut sent = 0;
    let mut seen = HashSet::new();
    let mut last_error = io::Error::new(io::ErrorKind::InvalidInput, "No usable wake address");
    for address in wake_target_addresses(settings, addresses, broadcast) {
        let Some((host, base)) = split_address(&address) else {
            continue;
        };
        let resolved = match resolve(host, base) {
            Ok(addrs) => addrs,
            Err(e) => {
                last_error = e;
                continue;
            }
        };
        for &target in &resolved {
            permit(target)?;
        }
        let ports = wake_target_ports(settings, base);
        for mut target in resolved {
            let socket = match wake_socket(target) {
                Ok(socket) => socket,
                Err(e) => {
                    last_error = e;
                    continue;
                }
            };
            for &port in &ports {
                target.set_port(port);
                if !seen.insert(target) {
                    continue;
                }
                for _ in 0..=settings.resend_attempts {
                    permit(target)?;
                    match socket.send_to(&payload, target) {
                        Ok(_) => sent += 1,
                        Err(e) => last_error = e,
                    }
                }
            }
        }
    }
    if sent > 0 {
        Ok(sent)
    } else {
        Err(last_error)
    }
}

#[test]
fn parse_optional_base_port() {
    assert_eq!(
        split_address("sunshine.example.com:49000"),
        Some(("sunshine.example.com", 49000))
    );
    assert_eq!(split_address("::1"), Some(("::1", DEFAULT_PORT)));
    assert_eq!(split_address("[::1]:49000"), Some(("::1", 49000)));
    for bad in ["", ":42", "host:0", "host:abc", "host:65536", "[::1]oops"] {
        assert!(split_address(bad).is_none());
    }
}
