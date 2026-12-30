//! Explicit AddHostTab actions. Stage the address list in memory until a PIN
//! or an already pinned HTTPS connection has authenticated the responding endpoint.
use super::*;
mod retry;
use artemis_host_ui::Subnet;
use artemis_remote::{matches_allowed_ips, subnet_shortcuts};
pub(crate) use retry::{Forgotten, Recovered};
use std::{collections::HashSet, net::Ipv4Addr};

#[derive(Clone)]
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
    probed: Option<(Endpoint, artemis_host::ServerInfo)>,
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
    pub(crate) fn manual(&self, address: Address) -> Result<DiscoveryCandidate> {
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
        pairing_name: String,
    ) -> Result<Addition> {
        let mut addition = self.check_add_with(input, saved, home, cancel, &Desktop::plain())?;
        addition.target.pairing_name = pairing_name;
        Ok(addition)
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
            let mut endpoint = HostEndpoint {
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
            match self.probe_route(c, transport, cancel) {
                Ok((mut primary, endpoint, info)) => {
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
                        pairing_name: String::new(),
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
                        probed: (c.is_direct()
                            || c.provider_id == ProviderId::Tailscale.runtime_id())
                        .then_some((endpoint, info)),
                    });
                }
                Err(e) => {
                    if e.is::<TunnelOwned>() {
                        tunnel = true;
                        last =
                            Some("Open Add host and select the PC listed under your VPN.".into());
                    } else {
                        last = Some(e);
                    }
                }
            }
        }
        cancel.check()?;
        Err(last.unwrap_or_else(|| "Enter a host address".into()))
    }
}

impl Addition {
    /// A name is only a lookup hint. Authenticate the one responding
    /// endpoint with the existing pin before attaching it to a saved PC.
    pub(crate) fn verified_alternate(
        &self,
        saved: &HostLibrary,
        home: &Path,
        cancel: &Cancellation,
    ) -> Result<Option<Host>> {
        self.verify_alternate_with(saved, home, |target, route, port| {
            let _ = cancel.progress.alternate.set(());
            let connected = route.connect_probed(target.authenticated(cancel)?, port, cancel)?;
            cancel.check()?;
            self.target.routes.manager()?;
            Ok(connected.info().hostname.clone())
        })
    }

    fn verify_alternate_with(
        &self,
        saved: &HostLibrary,
        home: &Path,
        verify: impl FnOnce(&Target, &Endpoint, u16) -> Result<String>,
    ) -> Result<Option<Host>> {
        let [endpoint] = self.host.endpoints.as_slice() else {
            return Ok(None);
        };
        if !self.forgotten_slot || self.host.hostname.trim().is_empty() {
            return Ok(None);
        }
        let incoming = binding(endpoint)?;
        if !matches!(incoming, None | Some((ProviderId::Tailscale, _))) {
            return Ok(None);
        }
        let mut matches = saved
            .list()
            .iter()
            .filter(|old| old.hostname.eq_ignore_ascii_case(&self.host.hostname));
        let Some(old) = matches.next() else {
            return Ok(None);
        };
        if matches.next().is_some() {
            return Err("Multiple PCs have this name. Check the saved addresses.".into());
        }
        // In either order, prefer the active saved PC over an orphaned
        // client identity, but never override a conflicting server pin.
        // A loopback host may omit its LAN MAC. A name only selects
        // which saved pin must now authenticate the new endpoint.
        if incoming.is_none()
            && !artemis_discovery::usb_hint(&endpoint.address)
            && !old.endpoints.iter().any(|e| {
                artemis_discovery::usb_hint(&e.address)
                    || matches!(binding(e), Ok(Some((ProviderId::Tailscale, _))))
            })
        {
            return Ok(None);
        }
        let dir = home.join("key").join(old.credential_id());
        if !credentials::has_pin(&dir)? {
            return Ok(None);
        }
        if self.target.has_pin()?
            && credentials::load_pin(&self.target.dir)? != credentials::load_pin(&dir)?
        {
            return Err("Saved certificates differ. Check the PC before pairing again.".into());
        }
        let target = Target {
            pairing_name: self.target.pairing_name.clone(),
            host: self.target.host.clone(),
            routes: self.target.routes.clone(),
            dir,
        };
        let (route, info) = self.probed.as_ref().ok_or("PC route expired")?;
        if !verify(&target, route, info.https_port)?.eq_ignore_ascii_case(&old.hostname) {
            return Err("PC name changed during verification. Check the saved PC.".into());
        }
        // Keep the LAN MAC for waking the PC. The virtual adapter may
        // report a different MAC or none. Retain the original address too.
        let mut merged = old.clone();
        merged.endpoints.push(endpoint.clone());
        merged.ensure_endpoints();
        Ok(Some(merged))
    }

    /// Never replace a pin during Add. Re-pair is a separate confirmed action.
    pub(crate) fn authenticate(
        mut self,
        pin: Option<String>,
        cancel: Cancellation,
    ) -> Result<AddOutcome> {
        let probed = self.probed.take();
        if let Some(pin) = pin {
            let pending = self
                .target
                .stage_pair_with_probe(&pin, cancel, false, probed)?;
            return Ok(AddOutcome::Paired(self.host, Box::new(pending)));
        } else {
            let old = self
                .forgotten_slot
                .then(|| credentials::load_pin(&self.target.dir))
                .transpose()?;
            let result = if let Some((route, info)) = probed {
                route.connect_probed(
                    self.target.authenticated(&cancel)?,
                    info.https_port,
                    &cancel,
                )
            } else {
                self.target.connect_cancellable(&cancel)
            };
            let verified = match result {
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

#[cfg(test)]
mod alternate_tests {
    use super::*;

    fn pc(vpn: bool) -> Host {
        let mut host = Host {
            hostname: "Desk".into(),
            ..Default::default()
        };
        host.add_endpoint("", if vpn { "100.90.80.70" } else { "192.168.0.2" });
        if vpn {
            let extra = &mut host.endpoints[0].extra;
            extra.insert(
                "provider_id".into(),
                ProviderId::Tailscale.runtime_id().into(),
            );
            extra.insert("peer_id".into(), "stable".into());
        }
        host
    }

    #[test]
    fn usb_and_lan_share_one_host_only_after_pin_verification() {
        for usb_first in [false, true] {
            let home = std::env::temp_dir()
                .join(format!("aria-usb-alt-{}-{usb_first}", std::process::id()));
            let mut lib = Library::open(&home).unwrap();
            let mut usb = Host {
                hostname: "Desk".into(),
                ..Default::default()
            };
            usb.add_endpoint("", "usb-aaaaaaaaaaaaaaa1.invalid:48589");
            let (old, host) = if usb_first {
                (usb, pc(false))
            } else {
                (pc(false), usb)
            };
            lib.remember(old).unwrap();
            let original = lib.target(0).unwrap().dir;
            std::fs::create_dir_all(&original).unwrap();
            credentials::save_pin(&original, b"paired").unwrap();
            let add = Addition {
                target: Target {
                    pairing_name: String::new(),
                    dir: home.join("key").join(host.credential_id()),
                    routes: lib.mesh.routes(),
                    host: host.clone(),
                },
                forgotten_slot: true,
                probed: Some((
                    Endpoint::direct(host.preferred_address().parse().unwrap()),
                    artemis_host::parse_server_info(include_str!("../../../host/tests/server.xml"))
                        .unwrap(),
                )),
                host,
            };
            let reject =
                add.verify_alternate_with(&lib.hosts, &home, |_, _, _| Err("pin mismatch".into()));
            assert!(reject.is_err());
            let merged = add
                .verify_alternate_with(&lib.hosts, &home, |target, _, _| {
                    assert_eq!(target.dir, original);
                    Ok("Desk".into())
                })
                .unwrap()
                .unwrap();
            assert_eq!(lib.remember(merged).unwrap(), 0);
            assert_eq!(lib.hosts.list()[0].endpoints.len(), 2);
            assert_eq!(lib.target(0).unwrap().dir, original);
            std::fs::remove_dir_all(home).unwrap();
        }
    }

    #[test]
    fn both_orders_require_the_original_certificate_and_preserve_both_routes() {
        for vpn_first in [true, false] {
            let home = std::env::temp_dir().join(format!(
                "aria-route-order-{}-{vpn_first}",
                std::process::id()
            ));
            let mut lib = Library::open(&home).unwrap();
            lib.remember(pc(vpn_first)).unwrap();
            let original = lib.target(0).unwrap().dir;
            std::fs::create_dir_all(&original).unwrap();
            credentials::save_pin(&original, b"paired").unwrap();
            let host = pc(!vpn_first);
            let dir = home.join("key").join(host.credential_id());
            let address = host.preferred_address().parse().unwrap();
            let add = Addition {
                target: Target {
                    pairing_name: String::new(),
                    host: host.clone(),
                    dir: dir.clone(),
                    routes: lib.mesh.routes(),
                },
                host,
                forgotten_slot: true,
                probed: Some((
                    Endpoint::direct(address),
                    artemis_host::parse_server_info(
                        &include_str!("../../../host/tests/server.xml").replace("47984", "49000"),
                    )
                    .unwrap(),
                )),
            };
            assert!(add
                .verify_alternate_with(&lib.hosts, &home, |_, _, _| Err("rejected".into()))
                .is_err());
            assert_eq!(lib.hosts.list()[0].endpoints.len(), 1);
            std::fs::create_dir_all(&dir).unwrap();
            credentials::save_pin(&dir, b"different").unwrap();
            assert!(add
                .verify_alternate_with(&lib.hosts, &home, |_, _, _| panic!())
                .is_err());
            credentials::save_pin(&dir, b"paired").unwrap();
            let merged = add
                .verify_alternate_with(&lib.hosts, &home, |target, route, port| {
                    assert_eq!(target.dir, original);
                    assert_eq!(port, 49000);
                    assert_eq!(route.address.to_string(), add.host.preferred_address());
                    Ok("desk".into())
                })
                .unwrap()
                .unwrap();
            assert_eq!(lib.remember(merged).unwrap(), 0);
            let restored = Library::open(&home).unwrap();
            assert_eq!(restored.hosts.list().len(), 1);
            assert_eq!(restored.target(0).unwrap().dir, original);
            let endpoints = &restored.hosts.list()[0].endpoints;
            assert_eq!(endpoints.len(), 2);
            assert_eq!(
                endpoints
                    .iter()
                    .filter(|e| binding(e).unwrap().is_some())
                    .count(),
                1
            );
            std::fs::remove_dir_all(home).unwrap();
        }
    }
}
