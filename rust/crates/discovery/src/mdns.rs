//! One-shot IPv4 mDNS browse. Request unicast replies on an ephemeral
//! source port so no multicast listener or exclusive bind to 5353 is needed.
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
    // Match mdns_query_send on the Switch client. Some responders use
    // the QU bit to choose between the source port and multicast on 5353.
    const IN_UNICAST: u16 = 0x8001;
    data.extend_from_slice(&IN_UNICAST.to_be_bytes());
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
    Address(Name, Ipv4Addr, bool),
}

fn is_instance(name: &[u8]) -> bool {
    name.get(1 + name[0] as usize..)
        .is_some_and(|suffix| suffix.eq_ignore_ascii_case(SERVICE))
}

// Decode the whole datagram before updating the browse state. A malformed
// additional record must not leave partially trusted targets behind.
fn records(data: &[u8]) -> Option<Vec<(Record, u32)>> {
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
        let class = r.short()?;
        let ttl = u32::from_be_bytes(r.take(4)?.try_into().ok()?);
        let len = r.short()? as usize;
        let mut body = Reader { data, pos: r.pos };
        let bytes = r.take(len)?;
        if class & 0x7fff != 1 {
            continue;
        }
        match kind {
            PTR if owner == SERVICE => {
                let instance = body.name()?;
                if body.pos != r.pos {
                    return None;
                }
                if is_instance(&instance) {
                    out.push((Record::Instance(instance), ttl));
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
                out.push((Record::Service(owner, target, port), ttl));
            }
            A if len == 4 => {
                let ip: [u8; 4] = bytes.try_into().ok()?;
                out.push((
                    Record::Address(owner, Ipv4Addr::from(ip), class & 0x8000 != 0),
                    ttl,
                ));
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

struct Service {
    target: SourceName,
    port: u16,
    expires: Duration,
}

#[derive(Default)]
struct Browse {
    instances: Vec<(SourceName, Duration)>,
    services: HashMap<SourceName, Service>,
    addresses: HashMap<SourceName, Duration>,
    requested: HashSet<(SourceName, u16)>,
}

impl Browse {
    // Deadlines are measured from the start of this one-shot browse.
    fn expire(&mut self, now: Duration) {
        self.instances.retain(|(_, expires)| *expires > now);
        self.services.retain(|_, service| service.expires > now);
        self.addresses.retain(|_, expires| *expires > now);
    }

    fn update(&mut self, source: Ipv4Addr, packet: &[u8], now: Duration) {
        let Some(records) = records(packet) else {
            return;
        };
        self.expire(now);
        // Apply cache flush to the old A set before adding *any* addresses
        // from this packet. Additional interfaces may appear in either order.
        for (record, ttl) in &records {
            if let Record::Address(name, _, true) = record {
                if *ttl != 0 {
                    self.addresses.remove(&(source, name.clone()));
                }
            }
        }
        for (record, ttl) in records {
            let expires = now + Duration::from_secs(u64::from(ttl));
            match record {
                Record::Instance(name) => {
                    let index = self
                        .instances
                        .iter()
                        .position(|((ip, n), _)| *ip == source && n.eq_ignore_ascii_case(&name));
                    match index {
                        Some(i) if ttl == 0 => {
                            self.instances.remove(i);
                        }
                        Some(i) => self.instances[i] = ((source, name), expires),
                        None if ttl != 0 && self.instances.len() < MAX_NAMES => {
                            self.instances.push(((source, name), expires))
                        }
                        _ => {}
                    }
                }
                Record::Service(instance, target, port) => {
                    let key = (source, instance);
                    if ttl == 0 {
                        // A delayed goodbye for the previous port or target
                        // must not withdraw a replacement announcement.
                        if self
                            .services
                            .get(&key)
                            .is_some_and(|s| s.port == port && s.target.1 == target)
                        {
                            self.services.remove(&key);
                        }
                    } else if port == 0 || target.len() == 1 {
                        self.services.remove(&key);
                    } else if self.services.len() < MAX_NAMES || self.services.contains_key(&key) {
                        self.services.insert(
                            key,
                            Service {
                                target: (source, target),
                                port,
                                expires,
                            },
                        );
                    }
                }
                Record::Address(name, ip, _) if ip == source => {
                    let key = (source, name);
                    if ttl == 0 {
                        self.addresses.remove(&key);
                    } else if self.addresses.len() < MAX_NAMES || self.addresses.contains_key(&key)
                    {
                        self.addresses.insert(key, expires);
                    }
                }
                Record::Address(..) => {}
            }
        }
    }

    // Some responders omit additional records. Ask once for each missing link.
    fn follow_up(&mut self, socket: &UdpSocket, destination: SocketAddr) -> io::Result<()> {
        for ((source, instance), _) in &self.instances {
            let key = (*source, instance.to_ascii_lowercase());
            let (name, kind) = match self.services.get(&key) {
                None => (&key, SRV),
                Some(service) if !self.addresses.contains_key(&service.target) => {
                    (&service.target, A)
                }
                _ => continue,
            };
            if self.requested.len() < 2 * MAX_NAMES && self.requested.insert((name.clone(), kind)) {
                socket.send_to(&query(&name.1, kind), destination)?;
            }
        }
        Ok(())
    }

    fn candidates(mut self, now: Duration) -> Vec<DiscoveryCandidate> {
        self.expire(now);
        let mut candidates = Vec::new();
        for ((source, instance), _) in self.instances {
            let Some(Service { target, port, .. }) =
                self.services.get(&(source, instance.to_ascii_lowercase()))
            else {
                continue;
            };
            if !self.addresses.contains_key(target) {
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
    discover_cancellable(local, netmask, timeout, || false)
}

/// Stop listening promptly when Add Host closes or the active link changes.
pub fn discover_cancellable(
    local: Ipv4Addr,
    netmask: Ipv4Addr,
    timeout: Duration,
    cancelled: impl Fn() -> bool,
) -> io::Result<Vec<DiscoveryCandidate>> {
    browse_until(
        local,
        netmask,
        SocketAddr::from(([224, 0, 0, 251], 5353)),
        timeout,
        cancelled,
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
    browse_until(local, netmask, destination, timeout, || false)
}

fn browse_until(
    local: Ipv4Addr,
    netmask: Ipv4Addr,
    destination: SocketAddr,
    timeout: Duration,
    cancelled: impl Fn() -> bool,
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
    let question = query(SERVICE, PTR);
    socket.send_to(&question, destination)?;
    let start = Instant::now();
    let mut retried = false;
    let mut browse = Browse::default();
    let mut buffer = vec![0; 65535];
    loop {
        if cancelled() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let elapsed = start.elapsed();
        let remaining = timeout.saturating_sub(elapsed);
        if remaining.is_zero() {
            break;
        }
        // Give a lost multicast question one more chance within the same
        // two-second window. Do not keep retransmitting on a quiet network.
        if !retried && elapsed >= Duration::from_secs(1) && browse.instances.is_empty() {
            retried = true;
            socket.send_to(&question, destination)?;
        }
        socket.set_read_timeout(Some(remaining.min(Duration::from_millis(100))))?;
        match socket.recv_from(&mut buffer) {
            Ok((len, from)) => {
                let Some(source) = eligible_source(local, netmask, destination, from) else {
                    continue;
                };
                browse.update(source, &buffer[..len], start.elapsed());
                browse.follow_up(&socket, destination)?;
            }
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                continue
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(browse.candidates(start.elapsed()))
}
