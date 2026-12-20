//! Explicit migration of a saved literal VPN address. Never infer a saved
//! peer binding from discovery or an unauthenticated serverinfo reply.
use super::*;
use artemis_remote::Target as Owner;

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

impl RouteReview {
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
            let pin = endpoint.pair(&plain, &client, code, cancel.clone(), |der| {
                Desktop::paired(client.cert_pem(), client.key_pem(), der)
            })?;
            (client, pin)
        } else {
            (
                credentials::load(&self.target.dir)?,
                self.old_pin.clone().ok_or("Missing host pin")?,
            )
        };
        let pinned = Desktop::paired(client.cert_pem(), client.key_pem(), &pin)?;
        self.check_server(endpoint, pinned, pin, &cancel)
    }

    fn check_server(
        self,
        endpoint: Endpoint,
        pinned: impl crate::control::Transport,
        pin: Vec<u8>,
        cancel: &Cancellation,
    ) -> Result<VerifiedRoute> {
        // Check the same peer, via the same lease, even after PIN exchange.
        // No direct route, host-list fallback or implicit pin replacement.
        let connected = endpoint.connect_cancellable(pinned, cancel)?;
        self.check_mac(&connected.info().mac)?;
        self.check_current()?;
        cancel.check()?;
        Ok(VerifiedRoute { review: self, pin })
    }
}

impl VerifiedRoute {
    pub fn save(self, lib: &mut Library) -> Result<usize> {
        let review = self.review;
        review.check_selection(lib)?;
        if HostLibrary::from_settings(&Settings::load(lib.home())?)? != lib.hosts {
            return Err("Saved hosts changed. Reopen Artemis.".into());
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
        if review.pair() {
            credentials::save_pin(&review.target.dir, &self.pin)?;
        }
        lib.commit_hosts(hosts)?;
        Ok(review.host)
    }
}

#[cfg(test)]
mod tests;
