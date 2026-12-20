use crate::{path::endpoint, Key, Result, CAPABILITY};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write,
    net::{Ipv4Addr, SocketAddrV4},
};
use zeroize::Zeroizing;

pub const MAX_MAP: usize = 8 * 1024 * 1024;
const MAX_PEERS: usize = 1024;
const MAX_ALLOWED: usize = 64;
const HOST: &str = "arianx-rust";

fn device_name(name: &str) -> &str {
    match name.trim() {
        "" => HOST,
        custom => custom,
    }
}

pub fn typed_key(prefix: &str, key: &Key) -> String {
    let mut out = String::from(prefix);
    for byte in key {
        write!(out, "{byte:02x}").unwrap();
    }
    out
}

pub fn parse_key(prefix: &str, text: &str) -> Option<Key> {
    let hex = text.strip_prefix(prefix)?;
    if hex.len() != 64
        || !hex
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
    {
        return None;
    }
    let mut key = [0; 32];
    for (i, b) in key.iter_mut().enumerate() {
        *b = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(key)
}

pub fn control_key(body: &[u8]) -> Result<Key> {
    if body.len() > 65536 {
        return Err("oversized control key response");
    }
    let v: Value = serde_json::from_slice(body).map_err(|_| "invalid control key response")?;
    v["publicKey"]
        .as_str()
        .and_then(|s| parse_key("mkey:", s))
        .filter(|k| *k != [0; 32])
        .ok_or("invalid control key")
}

pub fn register_request(node: &Key, auth_key: &str, hostname: &str) -> Zeroizing<Vec<u8>> {
    // Serialize borrowed credentials directly into the wipe-on-drop buffer.
    let hostname = device_name(hostname);
    let host = json!({"Hostname":hostname,"OS":"nintendo-switch","Package":HOST});
    let mut out = Zeroizing::new(Vec::with_capacity(
        auth_key.len() * 6 + hostname.len() * 6 + 512,
    ));
    out.extend_from_slice(br#"{"Auth":{"AuthKey":"#);
    serde_json::to_writer(&mut *out, auth_key).unwrap();
    out.extend_from_slice(
        format!(
            r#"}},"Followup":"","Hostinfo":{host},"NodeKey":"{}","Version":{CAPABILITY}}}"#,
            typed_key("nodekey:", node)
        )
        .as_bytes(),
    );
    out
}

pub struct MapRequest<'a> {
    pub node: &'a Key,
    pub disco: &'a Key,
    pub hostname: &'a str,
    pub endpoints: &'a [SocketAddrV4],
    pub preferred_derp: u16,
    pub stream: bool,
    pub omit_peers: bool,
}
impl MapRequest<'_> {
    pub fn encode(&self) -> Value {
        let mut host = json!({"Hostname":device_name(self.hostname),"OS":"nintendo-switch"});
        if self.preferred_derp != 0 {
            host["NetInfo"] = json!({"PreferredDERP":self.preferred_derp});
        }
        json!({"Version":CAPABILITY,"NodeKey":typed_key("nodekey:",self.node),
            "DiscoKey":typed_key("discokey:",self.disco),"Stream":self.stream,
            "ReadOnly":false,"OmitPeers":self.omit_peers,"Compress":"",
            "Endpoints":self.endpoints,"Hostinfo":host})
    }
}

#[derive(Clone, Debug)]
pub struct Relay {
    pub host: String,
    pub port: u16,
    pub stun_port: u16,
}
#[derive(Clone, Debug)]
pub struct Region {
    pub code: String,
    pub nodes: Vec<Relay>,
}

fn text(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}
fn items(v: &Value) -> &[Value] {
    v.as_array().map_or(&[], Vec::as_slice)
}
fn port(v: &Value) -> Option<u16> {
    u16::try_from(v.as_u64()?).ok().filter(|p| *p != 0)
}

fn relay(node: &Value) -> Option<Relay> {
    if node["STUNOnly"] == true {
        return None;
    }
    let mut host = text(&node["HostName"]);
    if host.is_empty() {
        host = text(&node["IPv4"])
    }
    if host.is_empty()
        || host.len() > 253
        || host
            .bytes()
            .any(|b| !b.is_ascii_graphic() || b"/:@".contains(&b))
    {
        return None;
    }
    let derp_port = match node.get("DERPPort") {
        None => 443,
        Some(v) => port(v)?,
    };
    let stun_port = match node["STUNPort"].as_i64().unwrap_or_default() {
        0 => 3478,
        p => u16::try_from(p).unwrap_or_default(),
    };
    Some(Relay {
        host: host.into(),
        port: derp_port,
        stun_port,
    })
}

fn derp_map(map: &Value) -> Result<BTreeMap<u16, Region>> {
    let regions = map["Regions"].as_object().ok_or("invalid DERP regions")?;
    if regions.len() > 64 {
        return Err("too many DERP regions");
    }
    let mut result = BTreeMap::new();
    for (name, r) in regions {
        let id = match r["RegionID"].as_i64().unwrap_or(0) {
            0 => name.parse().unwrap_or(0),
            id => u16::try_from(id).unwrap_or(0),
        };
        let nodes: Vec<_> = items(&r["Nodes"])
            .iter()
            .filter_map(relay)
            .take(16)
            .collect();
        if id != 0 && !nodes.is_empty() {
            result.insert(
                id,
                Region {
                    code: text(&r["RegionCode"]).into(),
                    nodes,
                },
            );
        }
    }
    Ok(result)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Subnet {
    pub address: Ipv4Addr,
    pub prefix: u8,
}
impl Subnet {
    pub fn parse(s: &str, own: &[Ipv4Addr]) -> Option<Self> {
        let (addr, bits) = s.split_once('/').unwrap_or((s, "32"));
        if bits.len() > 2 || !bits.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let address = addr.parse().ok()?;
        let prefix = bits.parse().ok()?;
        if !(1..=32).contains(&prefix) || (prefix == 32 && own.contains(&address)) {
            return None;
        }
        Some(Self { address, prefix })
    }
    fn contains(&self, ip: Ipv4Addr) -> bool {
        (u32::from(ip) ^ u32::from(self.address)).leading_zeros() >= self.prefix as u32
    }
}

#[derive(Clone, Debug)]
pub struct Peer {
    pub stable_id: String,
    pub id: u64,
    pub hostname: String,
    pub node_key: Key,
    pub disco_key: Option<Key>,
    pub addresses: Vec<Ipv4Addr>,
    pub subnets: Vec<Subnet>,
    pub endpoints: Vec<SocketAddrV4>,
    pub online: bool,
    pub home_derp: u16,
    pub os: String,
    pub services_known: bool,
    pub tcp_ports: Vec<u16>,
}

fn address(v: &Value) -> Option<Ipv4Addr> {
    text(v).split('/').next()?.parse().ok()
}

fn peer(v: &Value) -> Result<Peer> {
    let stable_id = text(&v["StableID"]);
    if stable_id.is_empty() {
        return Err("netmap peer has no stable identity");
    }
    let node_key = parse_key("nodekey:", text(&v["Key"])).ok_or("invalid node key")?;
    let disco_key = match text(&v["DiscoKey"]) {
        "" => None,
        s => Some(parse_key("discokey:", s).ok_or("invalid disco key")?),
    };
    let allowed = items(&v["AllowedIPs"]);
    let mut own = items(&v["Addresses"]);
    let fallback = own.is_empty();
    if fallback {
        own = allowed;
    }
    if own.len() > 32
        || own.iter().any(|a| text(a).len() > 128)
        || items(&v["Endpoints"]).len() > 32
    {
        return Err("peer address or endpoint limit exceeded");
    }
    let addresses: Vec<_> = own.iter().filter_map(address).collect();
    let subnets = if fallback {
        Vec::new()
    } else {
        allowed
            .iter()
            .filter_map(|s| Subnet::parse(text(s), &addresses))
            .take(MAX_ALLOWED)
            .collect()
    };
    let endpoints = items(&v["Endpoints"])
        .iter()
        .filter_map(|e| endpoint(text(e)))
        .collect();
    let home_derp = port(&v["HomeDERP"])
        .or_else(|| text(&v["DERP"]).rsplit_once(':')?.1.parse().ok())
        .unwrap_or_default();
    let info = &v["Hostinfo"];
    let mut tcp_ports = Vec::new();
    for service in items(&info["Services"]) {
        if service["Proto"] == "tcp" {
            if let Some(p) = port(&service["Port"]) {
                if !tcp_ports.contains(&p) {
                    tcp_ports.push(p);
                }
                if tcp_ports.len() == 256 {
                    break;
                }
            }
        }
    }
    Ok(Peer {
        stable_id: stable_id.into(),
        id: v["ID"].as_u64().unwrap_or_default(),
        hostname: text(&v["Name"]).into(),
        node_key,
        disco_key,
        addresses,
        subnets,
        endpoints,
        home_derp,
        online: v["Online"] == true,
        os: text(&info["OS"])
            .chars()
            .take(32)
            .collect::<String>()
            .to_ascii_lowercase(),
        services_known: info["Services"].is_array(),
        tcp_ports,
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Route {
    pub peer_id: String,
    pub peer_address: Ipv4Addr,
    pub target: Ipv4Addr,
}
impl Route {
    pub const PROXY: Ipv4Addr = Ipv4Addr::LOCALHOST;
}

#[derive(Default)]
pub struct Directory {
    peers: BTreeMap<String, Peer>,
    regions: BTreeMap<u16, Region>,
    local: Option<Ipv4Addr>,
}

fn batch(array: &[Value]) -> Result<BTreeMap<String, Peer>> {
    let mut peers = BTreeMap::new();
    for node in array {
        let p = peer(node)?;
        if peers.insert(p.stable_id.clone(), p).is_some() {
            return Err("duplicate stable peer ID");
        }
    }
    Ok(peers)
}

impl Directory {
    pub fn local(&self) -> Option<Ipv4Addr> {
        self.local
    }
    pub fn peers(&self) -> &BTreeMap<String, Peer> {
        &self.peers
    }
    pub fn regions(&self) -> &BTreeMap<u16, Region> {
        &self.regions
    }

    /// Stage all changes, including numeric ID resolution, before committing a frame.
    pub fn apply(&mut self, bytes: &[u8]) -> Result<()> {
        self.apply_frame(bytes, false)
    }
    pub(crate) fn apply_control(&mut self, bytes: &[u8]) -> Result<()> {
        self.apply_frame(bytes, true)
    }
    fn apply_frame(&mut self, bytes: &[u8], require_local: bool) -> Result<()> {
        if bytes.len() > MAX_MAP {
            return Err("oversized netmap");
        }
        let root: Value = serde_json::from_slice(bytes).map_err(|_| "invalid netmap JSON")?;
        if !root.is_object() {
            return Err("invalid netmap");
        }
        if root["KeepAlive"] == true {
            return Ok(());
        }
        for field in ["Peers", "PeersChanged", "PeersRemoved", "PeersChangedPatch"] {
            if !root[field].is_null()
                && (!root[field].is_array() || items(&root[field]).len() > MAX_PEERS)
            {
                return Err("invalid netmap list");
            }
        }
        let local = items(&root["Node"]["Addresses"]).iter().find_map(address);
        if require_local && root["Peers"].is_array() && local.is_none() {
            return Err("control map has no usable IPv4 address");
        }
        let regions = if root["DERPMap"].is_null() {
            None
        } else {
            Some(derp_map(&root["DERPMap"])?)
        };
        let mut full = root["Peers"].as_array().map(|a| batch(a)).transpose()?;
        let changed = batch(items(&root["PeersChanged"]))?;
        let base = full.as_ref().unwrap_or(&self.peers);
        let mut ids = BTreeMap::new();
        for p in base.values().chain(changed.values()).filter(|p| p.id != 0) {
            ids.insert(p.id, p.stable_id.as_str());
        }
        let removed: BTreeSet<_> = items(&root["PeersRemoved"])
            .iter()
            .filter_map(|v| ids.remove(&v.as_u64()?).map(str::to_owned))
            .collect();
        let projected = base
            .keys()
            .filter(|id| !removed.contains(*id) && !changed.contains_key(*id))
            .count()
            + changed.len();
        if projected > MAX_PEERS {
            return Err("peer limit exceeded");
        }
        let mut patches = Vec::new();
        for v in items(&root["PeersChangedPatch"]) {
            let Some(id) = v["NodeID"].as_u64().and_then(|n| ids.get(&n)) else {
                continue;
            };
            let key = match &v["Key"] {
                Value::Null => None,
                key => Some(
                    parse_key("nodekey:", text(key))
                        .filter(|key| *key != [0; 32])
                        .ok_or("invalid patched node key")?,
                ),
            };
            patches.push((id.to_string(), v["Online"].as_bool(), key));
        }

        let peers = full.as_mut().unwrap_or(&mut self.peers);
        for id in removed {
            peers.remove(&id);
        }
        peers.extend(changed);
        for (id, online, key) in patches {
            if let Some(p) = peers.get_mut(&id) {
                if let Some(online) = online {
                    p.online = online;
                }
                if let Some(key) = key {
                    p.node_key = key;
                }
            }
        }
        if let Some(full) = full {
            self.peers = full;
        }
        if let Some(regions) = regions {
            self.regions = regions;
        }
        if local.is_some() {
            self.local = local;
        }
        Ok(())
    }

    pub fn resolve(&self, target: Ipv4Addr) -> Option<Route> {
        let mut best = None;
        for p in self.peers.values() {
            if p.addresses.contains(&target) {
                return Some(Route {
                    peer_id: p.stable_id.clone(),
                    peer_address: target,
                    target,
                });
            }
            let Some(&ip) = p.addresses.first() else {
                continue;
            };
            for net in p.subnets.iter().filter(|s| s.contains(target)) {
                let score = (net.prefix, p.online);
                if best.as_ref().is_none_or(|(old, _)| score > *old) {
                    best = Some((
                        score,
                        Route {
                            peer_id: p.stable_id.clone(),
                            peer_address: ip,
                            target,
                        },
                    ));
                }
            }
        }
        best.map(|(_, route)| route)
    }
    pub fn default_region(&self) -> Option<u16> {
        if self.regions.is_empty() {
            return None;
        }
        let mut votes = BTreeMap::new();
        for p in self.peers.values().filter(|p| p.online && p.home_derp != 0) {
            *votes.entry(p.home_derp).or_insert(0usize) += 1;
        }
        votes
            .into_iter()
            .rev()
            .max_by_key(|(_, n)| *n)
            .map(|(id, _)| id)
            .or_else(|| self.regions.keys().next().copied())
    }
}
