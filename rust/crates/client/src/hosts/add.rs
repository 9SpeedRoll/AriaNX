//! Explicit AddHostTab actions. Stage the address list in memory until a PIN
//! or an already pinned HTTPS connection has authenticated the responding endpoint.
use super::*;
mod retry;
use artemis_host_ui::Subnet;
use artemis_remote::{matches_allowed_ips, subnet_shortcuts};
pub(crate) use retry::{Forgotten, Recovered};
use std::{collections::HashSet, net::Ipv4Addr};

pub(crate) enum AddInput {
    Typed(Vec<Address>),
    Selected(DiscoveryCandidate),
}

impl AddInput {
    pub(crate) fn typed(text: &str) -> Result<Self> {
        let mut seen = HashSet::new();
        let mut addresses = Vec::new();
        for part in text.split(',') {
            let a = part.parse::<Address>()?;
            if seen.insert((wake_key(a.host()), a.http_port())) {
                addresses.push(a);
            }
        }
        Ok(Self::Typed(addresses))
    }

    pub(crate) fn subnet(text: &str, subnet: Subnet) -> Result<Self> {
        let address: Address = text.parse()?;
        if address.host().parse::<Ipv4Addr>().is_err()
            || !matches_allowed_ips(address.host(), &subnet.cidr)
            || artemis_remote::subnet_input_prefix(&subnet.cidr).is_none()
        {
            return Err("Enter a host IP in the selected subnet".into());
        }
        // Never drop the provider or peer when the edited IP no longer
        // belongs to this subnet router. acquire_peer checks it again.
        Ok(Self::Selected(DiscoveryCandidate {
            provider_id: ProviderId::Tailscale.runtime_id().into(),
            peer_id: subnet.peer_id,
            target_address: address.to_string(),
            display_name: subnet.via,
            priority: 2,
        }))
    }
}

// mDNS omits the default port. Reuse the saved endpoint spelling for
// library lookup, without changing the authority used for the probe or TLS.
// Compare literal IPs or DNS labels only. Never infer identity via resolution,
// a display name, a DNS search suffix or an IPv4-mapped address.
fn saved_address(saved: &HostLibrary, address: &Address) -> Result<String> {
    let ip = address.host().parse::<IpAddr>().ok();
    let mut found = None;
    for host in saved.list() {
        let endpoint = host.endpoints.iter().find(|e| {
            e.address.parse::<Address>().is_ok_and(|old| {
                old.http_port() == address.http_port()
                    && match ip {
                        Some(ip) => old.host().parse::<IpAddr>() == Ok(ip),
                        None => old.host().eq_ignore_ascii_case(address.host()),
                    }
            })
        });
        if let Some(endpoint) = endpoint {
            if found.replace(&endpoint.address).is_some() {
                return Err("Invalid or conflicting host address or identity".into());
            }
        }
    }
    Ok(found.cloned().unwrap_or_else(|| address.to_string()))
}

pub(crate) struct Addition {
    pub(crate) target: Target,
    pub(crate) host: Host,
    forgotten_slot: bool,
}

pub(crate) enum AddOutcome {
    Host(Host),
    Paired(Host, Box<PendingPin>),
    Review(Box<Forgotten>),
}

impl Routes {
    pub(crate) fn subnets(&self) -> Result<Vec<Subnet>> {
        let manager = self.manager()?;
        if manager.active_provider() != Some(ProviderId::Tailscale)
            || !manager.routes_authoritative()
        {
            return Ok(Vec::new());
        }
        let peers = manager.peers();
        self.manager()?;
        Ok(subnet_shortcuts(&peers)
            .into_iter()
            .filter(|s| !s.peer_id.trim().is_empty())
            .map(|s| Subnet {
                peer_id: s.peer_id,
                cidr: s.subnet,
                input_prefix: s.input_prefix,
                via: s.via_name,
            })
            .collect())
    }

    // Resolve route ownership without activating a tunnel for an alternate
    // address. In particular an offline fallback must not become a LAN route.
    fn manual(&self, address: Address) -> Result<DiscoveryCandidate> {
        let mut candidate = DiscoveryCandidate::direct(address.to_string());
        if let Ok(ip) = address.host().parse::<IpAddr>() {
            if let Some(owner) = self
                .manager()?
                .route_owner(ip)
                .map_err(|_| "Waiting for VPN routes")?
            {
                candidate.provider_id = owner.provider.runtime_id().into();
                candidate.peer_id = owner.peer_id;
            }
        }
        Ok(candidate)
    }

    pub(crate) fn check_add(
        &self,
        input: AddInput,
        saved: &HostLibrary,
        home: &Path,
        cancel: &Cancellation,
    ) -> Result<Addition> {
        self.check_add_with(input, saved, home, cancel, &Desktop::plain())
    }

    pub(super) fn check_add_with(
        &self,
        input: AddInput,
        saved: &HostLibrary,
        home: &Path,
        cancel: &Cancellation,
        transport: &impl crate::control::Transport,
    ) -> Result<Addition> {
        cancel.check()?;
        let candidates = match input {
            AddInput::Typed(list) => list
                .into_iter()
                .map(|a| self.manual(a))
                .collect::<Result<Vec<_>>>()?,
            AddInput::Selected(c) => vec![c],
        };
        let mut host = Host::default();
        for (index, c) in candidates.iter().enumerate() {
            let address: Address = c.target_address.parse()?;
            let route = identity(&c.provider_id, &c.peer_id)?;
            let label = match route {
                Some((provider, _)) => provider.name(),
                None if index > 0 => "Custom",
                None if address.is_remote() => "Remote",
                None => "Local",
            };
            let mut endpoint = HostEndpoint {
                label: label.into(),
                address: saved_address(saved, &address)?,
                priority: if candidates.len() == 1 {
                    c.priority
                } else {
                    index as i32
                },
                ..Default::default()
            };
            if route.is_some() {
                endpoint
                    .extra
                    .insert("provider_id".into(), c.provider_id.clone().into());
                endpoint
                    .extra
                    .insert("peer_id".into(), c.peer_id.clone().into());
            }
            host.endpoints.push(endpoint);
        }
        host.ensure_endpoints();
        check_bindings(saved, &host)?;
        let mut last = None;
        let mut tunnel = false;
        for c in &candidates {
            cancel.check()?;
            if tunnel && c.is_direct() {
                continue;
            }
            tunnel |= !c.is_direct();
            match self.probe_candidate(c, transport, cancel) {
                Ok(mut primary) => {
                    host.hostname = primary.hostname.clone();
                    host.mac = primary.mac.clone();
                    let mut staged = saved.clone();
                    let index = staged
                        .upsert(host.clone())
                        .ok_or("Invalid or conflicting host address or identity")?;
                    let record = &staged.list()[index];
                    // Verify only the endpoint which answered, never a previously
                    // stored alternative. Do not replay a PIN on another route.
                    let dir = home.join("key").join(record.credential_id());
                    if let Some(old) = saved.list().get(index) {
                        // An unprobed fallback cannot select an existing client
                        // identity. A MAC alone can't authorize first-time pairing
                        // on a new address either. Verify the saved pin there.
                        let answered = saved_address(saved, &primary.preferred_address().parse()?)?;
                        let known = old.connection_addresses().contains(&answered.as_str());
                        if !known && (!old.matches(&primary) || !credentials::has_pin(&dir)?) {
                            return Err(
                                "Pair at the saved address before adding an alternate".into()
                            );
                        }
                        primary.mac = old.mac.clone();
                    }
                    let target = Target {
                        host: primary,
                        dir,
                        routes: self.clone(),
                    };
                    // A non-responding first address must never lend its
                    // forgotten credential slot to a fallback during re-pair.
                    let forgotten_slot = index == saved.list().len()
                        && target.host.preferred_address() == host.preferred_address();
                    return Ok(Addition {
                        target,
                        host,
                        forgotten_slot,
                    });
                }
                Err(e) => {
                    tunnel |= e.is::<TunnelOwned>();
                    last = Some(e);
                }
            }
        }
        cancel.check()?;
        Err(last.unwrap_or_else(|| "Enter a host address".into()))
    }
}

impl Addition {
    /// Never replace a pin during Add. Re-pair is a separate confirmed action.
    pub(crate) fn authenticate(
        mut self,
        pin: Option<String>,
        cancel: Cancellation,
    ) -> Result<AddOutcome> {
        if let Some(pin) = pin {
            let pending = self.target.stage_pair(&pin, cancel, false)?;
            return Ok(AddOutcome::Paired(self.host, Box::new(pending)));
        } else {
            let old = self
                .forgotten_slot
                .then(|| credentials::load_pin(&self.target.dir))
                .transpose()?;
            let verified = match self.target.connect_cancellable(&cancel) {
                Ok(verified) => verified,
                Err(error) => {
                    cancel.check()?;
                    if let Some(pin) = old.filter(|_| crate::pair::can_review(error.as_ref())) {
                        return Ok(AddOutcome::Review(Box::new(Forgotten::new(self, pin)?)));
                    }
                    return Err(error);
                }
            };
            let info = verified.info();
            if let (Some(probed), Some(authenticated)) = (
                normalize_mac_address(&self.target.host.mac),
                normalize_mac_address(&info.mac),
            ) {
                if probed != authenticated {
                    return Err("Host identity changed".into());
                }
            }
            // Preserve the identity used for the staged library lookup. The
            // authenticated name may change without switching credential slots.
            self.host.hostname = info.hostname.clone();
        }
        self.target.routes.manager()?;
        Ok(AddOutcome::Host(self.host))
    }
}
