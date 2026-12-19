//! One-shot IPv4 mDNS browse. An ephemeral source port requests unicast
//! responses, so no multicast listener or exclusive bind to 5353 is needed.
use super::{ordered_candidates, DiscoveryCandidate, DEFAULT_PORT};
use std::collections::{HashMap, HashSet};
use std::io;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::time::{Duration, Instant};

#[cfg(test)]
mod tests;

const SERVICE: &[u8] = b"\x09_nvstream\x04_tcp\x05local\0";
const A: u16 = 1;
const PTR: u16 = 12;
const SRV: u16 = 33;
// Keep the per-browse cache and follow-up traffic bounded on busy links.
const MAX_NAMES: usize = 256;

fn query(name: &[u8], kind: u16) -> Vec<u8> {
    let mut data = vec![0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0];
    data.extend_from_slice(name);
    data.extend_from_slice(&kind.to_be_bytes());
    data.extend_from_slice(&1u16.to_be_bytes());
    data
}

// Keep DNS label boundaries intact even for dotted display names.
type Name = Vec<u8>;

struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, count: usize) -> Option<&'a [u8]> {
        let bytes = self.data.get(self.pos..self.pos + count)?;
        self.pos += count;
        Some(bytes)
    }

    fn short(&mut self) -> Option<u16> {
        Some(u16::from_be_bytes(self.take(2)?.try_into().ok()?))
    }

    fn name(&mut self) -> Option<Name> {
        let mut name = Vec::new();
        let mut resume = None;
        let mut jumps = 0;
        loop {
            let len = self.take(1)?[0];
            match len {
                0 => {
                    name.push(0);
                    self.pos = resume.unwrap_or(self.pos);
                    return Some(name);
                }
                1..=63 => {
                    if name.len() + 1 + len as usize >= 255 {
                        return None;
                    }
                    name.push(len);
                    name.extend_from_slice(self.take(len as usize)?);
                }
                192..=255 if jumps < 32 => {
                    let offset = ((len as usize & 63) << 8) | self.take(1)?[0] as usize;
                    if offset >= self.pos - 2 {
                        return None;
                    }
                    resume.get_or_insert(self.pos);
                    self.pos = offset;
                    jumps += 1;
                }
                _ => return None,
            }
        }
    }
}

enum Record {
    Instance(Name),
    Service(Name, Name, u16),
    Address(Name, Ipv4Addr),
}

fn is_instance(name: &[u8]) -> bool {
    name.get(1 + name[0] as usize..)
        .is_some_and(|suffix| suffix.eq_ignore_ascii_case(SERVICE))
}

// Decode the whole datagram before updating the browse state. A malformed
// additional record must not leave partially trusted targets behind.
fn records(data: &[u8]) -> Option<Vec<Record>> {
    let mut r = Reader { data, pos: 2 };
    let flags = r.short()?;
    if flags & 0xf80f != 0x8000 {
        return None;
    }
    let questions = r.short()?;
    let count = r.short()? as usize + r.short()? as usize + r.short()? as usize;
    for _ in 0..questions {
        r.name()?;
        r.take(4)?;
    }
    let mut out = Vec::new();
    for _ in 0..count {
        let mut owner = r.name()?;
        owner.make_ascii_lowercase();
        let kind = r.short()?;
        let class = r.short()? & 0x7fff;
        let ttl = r.take(4)?;
        let len = r.short()? as usize;
        let mut body = Reader { data, pos: r.pos };
        let bytes = r.take(len)?;
        if class != 1 || ttl == [0; 4] {
            continue;
        }
        match kind {
            PTR if owner == SERVICE => {
                let instance = body.name()?;
                if body.pos != r.pos {
                    return None;
                }
                if is_instance(&instance) {
                    out.push(Record::Instance(instance));
                }
            }
            SRV if is_instance(&owner) => {
                body.take(4)?; // priority and weight
                let port = body.short()?;
                let mut target = body.name()?;
                if body.pos != r.pos {
                    return None;
                }
                target.make_ascii_lowercase();
                if port != 0 && target.len() > 1 {
                    out.push(Record::Service(owner, target, port));
                }
            }
            A if len == 4 => {
                let ip: [u8; 4] = bytes.try_into().ok()?;
                out.push(Record::Address(owner, Ipv4Addr::from(ip)));
            }
            // An IPv4 response cannot establish ownership or interface scope
            // for an AAAA record. It must never satisfy the A lookup.
            _ => {}
        }
    }
    Some(out)
}

// Keep each link in the DNS-SD chain bound to the same UDP responder,
// including when records arrive out of order or in separate datagrams.
type SourceName = (Ipv4Addr, Name);

#[derive(Default)]
struct Browse {
    instances: Vec<SourceName>,
    services: HashMap<SourceName, (SourceName, u16)>,
    addresses: HashSet<SourceName>,
    requested: HashSet<(SourceName, u16)>,
}

impl Browse {
    fn update(&mut self, source: Ipv4Addr, packet: &[u8]) {
        let Some(records) = records(packet) else {
            return;
        };
        for record in records {
            match record {
                Record::Instance(name) => {
                    if self.instances.len() < MAX_NAMES
                        && !self
                            .instances
                            .iter()
                            .any(|(ip, n)| *ip == source && n.eq_ignore_ascii_case(&name))
                    {
                        self.instances.push((source, name));
                    }
                }
                Record::Service(instance, target, port) => {
                    let key = (source, instance);
                    if self.services.len() < MAX_NAMES || self.services.contains_key(&key) {
                        self.services.insert(key, ((source, target), port));
                    }
                }
                Record::Address(name, ip) => {
                    if ip == source && self.addresses.len() < MAX_NAMES {
                        self.addresses.insert((source, name));
                    }
                }
            }
        }
    }

    // Some responders omit additional records. Ask once for each missing link.
    fn follow_up(&mut self, socket: &UdpSocket, destination: SocketAddr) -> io::Result<()> {
        for (source, instance) in &self.instances {
            let key = (*source, instance.to_ascii_lowercase());
            let (name, kind) = match self.services.get(&key) {
                None => (&key, SRV),
                Some((target, _)) if !self.addresses.contains(target) => (target, A),
                _ => continue,
            };
            if self.requested.len() < 2 * MAX_NAMES && self.requested.insert((name.clone(), kind)) {
                socket.send_to(&query(&name.1, kind), destination)?;
            }
        }
        Ok(())
    }

    fn candidates(self) -> Vec<DiscoveryCandidate> {
        let mut candidates = Vec::new();
        for (source, instance) in self.instances {
            let Some((target, port)) = self.services.get(&(source, instance.to_ascii_lowercase()))
            else {
                continue;
            };
            if !self.addresses.contains(target) {
                continue;
            }
            let address = if *port == DEFAULT_PORT {
                source.to_string()
            } else {
                SocketAddrV4::new(source, *port).to_string()
            };
            let mut candidate = DiscoveryCandidate::direct(address);
            candidate.display_name =
                String::from_utf8_lossy(&instance[1..=instance[0] as usize]).into_owned();
            candidates.push(candidate);
        }
        ordered_candidates(candidates)
    }
}

/// Browse _nvstream._tcp.local on the selected interface. Pass its actual
/// IPv4 address and subnet mask. Verify results with [crate::resolve_hosts].
pub fn discover(
    local: Ipv4Addr,
    netmask: Ipv4Addr,
    timeout: Duration,
) -> io::Result<Vec<DiscoveryCandidate>> {
    browse_on(
        local,
        netmask,
        SocketAddr::from(([224, 0, 0, 251], 5353)),
        timeout,
    )
}

fn eligible_source(
    local: Ipv4Addr,
    netmask: Ipv4Addr,
    destination: SocketAddr,
    from: SocketAddr,
) -> Option<Ipv4Addr> {
    let SocketAddr::V4(sender) = from else {
        return None;
    };
    let source = *sender.ip();
    if from.port() != destination.port()
        || (!destination.ip().is_multicast() && from != destination)
    {
        return None;
    }
    // Loopback is reserved for an explicitly selected unicast test responder.
    if local.is_loopback() || source.is_loopback() {
        return (local.is_loopback() && source.is_loopback() && from == destination)
            .then_some(source);
    }
    let mask = u32::from(netmask);
    let host_mask = !mask;
    let host = u32::from(source) & host_mask;
    if source == local
        || source.octets()[0] == 0
        || source.octets()[0] >= 224
        || (u32::from(source) & mask) != (u32::from(local) & mask)
        // A /31 point-to-point link has two usable addresses.
        || (host_mask > 1 && (host == 0 || host == host_mask))
    {
        return None;
    }
    Some(source)
}

/// Select an interface and destination explicitly, e.g. a loopback responder.
pub fn browse_on(
    local: Ipv4Addr,
    netmask: Ipv4Addr,
    destination: SocketAddr,
    timeout: Duration,
) -> io::Result<Vec<DiscoveryCandidate>> {
    let mask = u32::from(netmask);
    if local.is_unspecified() || mask == 0 || mask.leading_ones() != mask.count_ones() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Expected an interface IPv4 address and contiguous nonzero netmask",
        ));
    }
    let socket = UdpSocket::bind((local, 0))?;
    if destination.ip().is_multicast() {
        socket.set_multicast_ttl_v4(255)?;
    }
    socket.send_to(&query(SERVICE, PTR), destination)?;
    let start = Instant::now();
    let mut browse = Browse::default();
    let mut buffer = vec![0; 65535];
    loop {
        let remaining = timeout.saturating_sub(start.elapsed());
        if remaining.is_zero() {
            break;
        }
        socket.set_read_timeout(Some(remaining))?;
        match socket.recv_from(&mut buffer) {
            Ok((len, from)) => {
                let Some(source) = eligible_source(local, netmask, destination, from) else {
                    continue;
                };
                browse.update(source, &buffer[..len]);
                browse.follow_up(&socket, destination)?;
            }
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                break
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(browse.candidates())
}
