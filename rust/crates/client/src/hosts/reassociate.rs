//! Explicit migration of a saved literal VPN address. Never infer a saved
//! peer binding from discovery or an unauthenticated serverinfo reply.
use super::*;
use artemis_remote::Target as Owner;
use sha2::{Digest, Sha256};
use std::{fs, io::Read};

pub(crate) struct RouteReview {
    target: Target,
    pub host: usize,
    pub endpoint: usize,
    address: Address,
    owner: Owner,
    old_pin: Option<Vec<u8>>,
}

/// Only produced by the pinned HTTPS check below.
pub(crate) struct VerifiedRoute {
    review: RouteReview,
    pin: Vec<u8>,
    client_cert: Vec<u8>,
}

fn owner(target: &Target, address: &Address) -> Result<Owner> {
    let ip = address.host().parse::<std::net::Ipv4Addr>()?;
    let owner = target
        .routes
        .manager()?
        .route_owner(ip.into())
        .map_err(|_| "VPN route changed")?
        .ok_or("No active VPN route for this address")?;
    target.routes.manager()?;
    identity(owner.provider.runtime_id(), &owner.peer_id)?.ok_or("Missing VPN identity")?;
    Ok(owner)
}

fn saved_pin(target: &Target) -> Result<Option<Vec<u8>>> {
    target
        .has_pin()?
        .then(|| credentials::load_pin(&target.dir))
        .transpose()
}

impl Target {
    pub(crate) fn alternate(mut self, host: usize, address: Address) -> Result<RouteReview> {
        let endpoint = self.host.endpoints.len();
        self.host.endpoints.push(HostEndpoint {
            address: address.to_string(),
            ..Default::default()
        });
        let review = self.review_route(host, endpoint)?;
        if review.pair() {
            return Err("Choose Connect to pair before adding a VPN address.".into());
        }
        Ok(review)
    }

    /// The failed attempt stopped before dialing the changed or unbound peer.
    pub(crate) fn pending_review(
        &self,
        host: usize,
        error: &(dyn std::error::Error + 'static),
    ) -> Result<Option<RouteReview>> {
        let Some(ReviewNeeded(index, expected)) = error.downcast_ref::<ReviewNeeded>() else {
            return Ok(None);
        };
        let review = self.clone().review_route(host, *index)?;
        if &review.owner != expected {
            return Err("VPN peer changed. Try Connect again.".into());
        }
        Ok(Some(review))
    }

    pub(crate) fn review_route(self, host: usize, endpoint: usize) -> Result<RouteReview> {
        let saved = self
            .host
            .endpoints
            .get(endpoint)
            .ok_or("Unknown host address")?;
        let address = saved.address.parse()?;
        let owner = owner(&self, &address)?;
        let old_pin = saved_pin(&self)?;
        Ok(RouteReview {
            target: self,
            host,
            endpoint,
            address,
            owner,
            old_pin,
        })
    }
}

impl Routes {
    /// A PC saved through the sysmodule may have the same literal address
    /// with no built-in peer binding. Verify before updating just that entry.
    pub(crate) fn selected_route(
        &self,
        candidate: &DiscoveryCandidate,
        saved: &HostLibrary,
        home: &Path,
    ) -> Result<Option<RouteReview>> {
        if candidate.is_direct() {
            return Ok(None);
        }
        self.validate_candidate(candidate)?;
        let address: Address = candidate.target_address.parse()?;
        for (i, host) in saved.list().iter().enumerate() {
            for (j, endpoint) in host.endpoints.iter().enumerate() {
                if !endpoint.address.parse::<Address>().is_ok_and(|a| {
                    a.host() == address.host() && a.http_port() == address.http_port()
                }) {
                    continue;
                }
                if let Some((provider, peer)) = binding(endpoint)? {
                    if provider.runtime_id() != candidate.provider_id || peer != candidate.peer_id {
                        return Err(
                            "VPN peer changed. Choose Connect on the saved PC to review.".into(),
                        );
                    }
                    return Ok(None);
                }
                let target = Target {
                    pairing_name: String::new(),
                    host: host.clone(),
                    dir: home.join("key").join(host.credential_id()),
                    routes: self.clone(),
                };
                let review = target.review_route(i, j)?;
                if review.owner.provider.runtime_id() != candidate.provider_id
                    || review.owner.peer_id != candidate.peer_id
                {
                    return Err("VPN device changed. Scan again under Add host.".into());
                }
                if review.pair() {
                    return Err("Choose Connect on the saved PC to pair by PIN.".into());
                }
                return Ok(Some(review));
            }
        }
        Ok(None)
    }
}

impl RouteReview {
    pub fn changed_peer(&self) -> Result<bool> {
        Ok(
            binding(&self.target.host.endpoints[self.endpoint])?.is_some_and(|(provider, peer)| {
                provider != self.owner.provider || peer != self.owner.peer_id
            }),
        )
    }

    pub fn pair(&self) -> bool {
        self.old_pin.is_none()
    }

    pub fn provider(&self) -> &'static str {
        self.owner.provider.name()
    }

    pub fn address(&self) -> &str {
        self.target.host.endpoints[self.endpoint].address.trim()
    }

    pub fn check_selection(&self, lib: &Library) -> Result<()> {
        self.target.routes.manager()?;
        if lib.hosts.list().get(self.host) != Some(&self.target.host) {
            return Err("Saved host changed. Review the route again.".into());
        }
        for (i, host) in lib.hosts.list().iter().enumerate() {
            for (j, candidate) in host.endpoints.iter().enumerate() {
                if (i, j) == (self.host, self.endpoint) {
                    continue;
                }
                if candidate.address.parse::<Address>().is_ok_and(|a| {
                    a.host() == self.address.host() && a.http_port() == self.address.http_port()
                }) {
                    return Err("Ambiguous saved VPN address".into());
                }
            }
        }
        Ok(())
    }

    fn check_current(&self) -> Result<()> {
        if self.old_pin != saved_pin(&self.target)?
            || owner(&self.target, &self.address)? != self.owner
        {
            return Err("Saved pin or VPN peer changed. Review the route again.".into());
        }
        Ok(())
    }

    fn open(&self, cancel: &Cancellation) -> Result<Endpoint> {
        cancel.check()?;
        self.check_current()?;
        self.target.routes.endpoint(
            self.address(),
            Some((self.owner.provider, &self.owner.peer_id)),
            cancel,
        )
    }

    fn check_mac(&self, mac: &str) -> Result<()> {
        if let (Some(saved), Some(actual)) = (
            normalize_mac_address(&self.target.host.mac),
            normalize_mac_address(mac),
        ) {
            if saved != actual {
                return Err("Host identity changed".into());
            }
        }
        Ok(())
    }

    pub fn verify(self, code: Option<&str>, cancel: Cancellation) -> Result<VerifiedRoute> {
        if self.pair() != code.is_some() {
            return Err("Pairing state changed".into());
        }
        let endpoint = self.open(&cancel)?;
        cancel.check()?;
        let (client, pin) = if let Some(code) = code {
            let plain = Desktop::plain();
            let info = endpoint.probe(&Interruptible(&plain, &cancel))?;
            self.check_mac(&info.mac)?;
            if info.current_game != 0 {
                return Err("Close the running game before pairing".into());
            }
            cancel.check()?;
            let client = credentials::load_or_create(&self.target.dir)?;
            let pin = endpoint.pair_with_probe(
                &plain,
                &client,
                code,
                cancel.clone(),
                None,
                |der| Desktop::paired(client.cert_pem(), client.key_pem(), der),
                Some(info),
                &self.target.pairing_name,
            )?;
            (client, pin)
        } else {
            (
                credentials::load(&self.target.dir)?,
                self.old_pin.clone().ok_or("Missing host pin")?,
            )
        };
        let pinned = Desktop::paired(client.cert_pem(), client.key_pem(), &pin)?;
        self.check_server(endpoint, pinned, pin, client.cert_pem(), &cancel)
    }

    fn check_server(
        self,
        endpoint: Endpoint,
        pinned: impl crate::control::Transport,
        pin: Vec<u8>,
        client_cert: &[u8],
        cancel: &Cancellation,
    ) -> Result<VerifiedRoute> {
        // Check the same peer, via the same lease, even after PIN exchange.
        // No direct route, host-list fallback or implicit pin replacement.
        let connected = endpoint.connect_host(pinned, cancel)?;
        self.check_mac(&connected.info().mac)?;
        self.check_current()?;
        cancel.check()?;
        Ok(VerifiedRoute {
            review: self,
            pin,
            client_cert: client_cert.to_vec(),
        })
    }
}

impl VerifiedRoute {
    pub(crate) fn save_alternate(
        self,
        lib: &mut Library,
        i: usize,
        action: artemis_host_ui::EndpointAction,
    ) -> Result<()> {
        let mut r = self.review;
        r.check_current()?;
        let endpoint = r.target.host.endpoints.pop().ok_or("Missing new address")?;
        if r.pair()
            || r.endpoint != r.target.host.endpoints.len()
            || lib.hosts.list().get(r.host) != Some(&r.target.host)
            || HostLibrary::from_settings(&Settings::load(lib.home())?)? != lib.hosts
        {
            return Err("Saved host changed. Add the address again.".into());
        }
        r.check_selection(lib)?;
        lib.commit_endpoint(r.host, i, action, &endpoint.address, Some(&r.owner))
    }

    pub fn save(self, lib: &mut Library) -> Result<usize> {
        self.save_with(lib, Library::commit_hosts)
    }

    fn save_with(
        self,
        lib: &mut Library,
        commit: impl FnOnce(&mut Library, HostLibrary) -> Result<()>,
    ) -> Result<usize> {
        let review = self.review;
        review.check_selection(lib)?;
        if HostLibrary::from_settings(&Settings::load(lib.home())?)? != lib.hosts {
            return Err("Saved hosts changed. Reopen AriaNX.".into());
        }
        // Modify the selected endpoint only. Keep the original priority, label,
        // credential ID, favorites, profile binding and unknown JSON fields.
        let mut next = lib.settings.clone();
        lib.hosts.write_to(&mut next)?;
        let endpoint = &mut next.hosts[review.host]["endpoints"][review.endpoint];
        endpoint["provider_id"] = review.owner.provider.runtime_id().into();
        endpoint["peer_id"] = review.owner.peer_id.as_str().into();
        let hosts = HostLibrary::from_settings(&next)?;
        review.check_current()?;
        if review.pair() && credentials::client_certificate(&review.target.dir)? != self.client_cert
        {
            return Err("Client identity changed. Review the route again.".into());
        }
        if !review.pair() {
            commit(lib, hosts)?;
        } else if hosts == lib.hosts {
            // Already bound. There is no settings transition to recover.
            install_new(&review.target.dir, &self.client_cert, &self.pin)?;
        } else {
            let dir = &review.target.dir;
            let record = stage(
                dir,
                &review.target.host,
                &hosts.list()[review.host],
                &self.client_cert,
                &self.pin,
            )?;
            if let Err(error) = commit(lib, hosts) {
                // Nothing in the credential store was made trusted. A failed
                // cleanup is safe to retry against the old row on next open.
                let _ = discard(dir, &record);
                return Err(error);
            }
            install_new(dir, &self.client_cert, &self.pin)?;
            let _ = discard(dir, &record);
        }
        Ok(review.host)
    }
}

// settings.json is the commit point. Only a successful first pairing creates
// this record. Neither an ordinary connect nor a repair reads it as a pin.
const PENDING: &str = "vpn-pin-v1.pending";
const MAGIC: &[u8] = b"Artemis VPN pairing v1\0";
const HEADER: usize = MAGIC.len() + 64;

fn fingerprint(host: &Host, client: &[u8], pin: &[u8], committed: bool) -> Result<[u8; 32]> {
    // Include the complete normalized host (credential ID, endpoint, peer
    // and unknown fields) and the exact client certificate used at pairing.
    Ok(Sha256::new()
        .chain_update(MAGIC)
        .chain_update([u8::from(committed)])
        .chain_update(Sha256::digest(serde_json::to_vec(host)?))
        .chain_update(Sha256::digest(client))
        .chain_update(pin)
        .finalize()
        .into())
}

fn stage(dir: &Path, before: &Host, after: &Host, client: &[u8], pin: &[u8]) -> Result<Vec<u8>> {
    let path = dir.join(PENDING);
    if pin.is_empty()
        || pin.len() as u64 > credentials::MAX_FILE
        || artemis_settings::open_saved(&path)?.is_some()
        || credentials::has_pin(dir)?
    {
        return Err("Cannot stage VPN pairing. Reopen AriaNX.".into());
    }
    let mut record = MAGIC.to_vec();
    record.extend(fingerprint(before, client, pin, false)?);
    record.extend(fingerprint(after, client, pin, true)?);
    record.extend(pin);
    artemis_settings::replace_file(&path, &record)?;
    Ok(record)
}

fn pending(dir: &Path) -> Result<Option<Vec<u8>>> {
    let Some(file) = artemis_settings::open_saved(&dir.join(PENDING))? else {
        return Ok(None);
    };
    let mut bytes = Vec::new();
    file.take(HEADER as u64 + credentials::MAX_FILE + 1)
        .read_to_end(&mut bytes)?;
    Ok(Some(bytes))
}

fn discard(dir: &Path, record: &[u8]) -> Result<()> {
    if pending(dir)?.as_deref() == Some(record) {
        fs::remove_file(dir.join(PENDING))?;
    }
    Ok(())
}

fn install_new(dir: &Path, client: &[u8], pin: &[u8]) -> Result<()> {
    if credentials::client_certificate(dir)? != client {
        return Err("Host credentials changed. Review the route again.".into());
    }
    credentials::install_pin_if(dir, None, pin)
}

/// Run after settings swap recovery and before starting network workers.
/// An interrupted first pairing can only finish for the exact committed
/// row and client identity. Never roll back, replace or remove a live pin.
pub(super) fn recover(dir: &Path, host: &Host) -> Result<()> {
    let Some(record) = pending(dir)? else {
        return Ok(());
    };
    if !record.starts_with(MAGIC)
        || record.len() <= HEADER
        || record.len() > HEADER + credentials::MAX_FILE as usize
    {
        return Ok(());
    }
    let pin = &record[HEADER..];
    let client = credentials::client_certificate(dir)?;
    let (before, after) = record[MAGIC.len()..HEADER].split_at(32);
    if fingerprint(host, &client, pin, true)? == after {
        if !credentials::has_pin(dir)? {
            install_new(dir, &client, pin)?;
        }
    } else if fingerprint(host, &client, pin, false)? != before {
        return Ok(());
    }
    discard(dir, &record)
}

#[cfg(test)]
mod tests;
