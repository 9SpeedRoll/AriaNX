//! Explicit recovery for a retained credential directory after Delete host.
//! A saved host still uses Host options > Pair again. Never silently trust a
//! new certificate or borrow a fallback address for the exchange.
use super::*;

pub(super) fn can_review(error: &(dyn std::error::Error + 'static)) -> bool {
    error.is::<crate::control::PairingRequired>()
        || matches!(
            error.downcast_ref::<artemis_transport::Error>(),
            Some(artemis_transport::Error::Tls)
        )
}

pub(crate) struct Forgotten {
    addition: Addition,
    old_pin: Vec<u8>,
    client: Vec<u8>,
}

pub(crate) struct Recovered {
    review: Forgotten,
    pin: Vec<u8>,
}

impl Forgotten {
    pub(super) fn new(addition: Addition, old_pin: Vec<u8>) -> Result<Self> {
        let client = credentials::client_certificate(&addition.target.dir)?;
        let review = Self {
            addition,
            old_pin,
            client,
        };
        review.check_credentials()?;
        Ok(review)
    }

    pub(crate) fn address(&self) -> &str {
        self.addition.target.host.preferred_address()
    }

    fn check_credentials(&self) -> Result<()> {
        let target = &self.addition.target;
        target.routes.manager()?;
        if credentials::load_pin(&target.dir)? != self.old_pin
            || credentials::client_certificate(&target.dir)? != self.client
        {
            return Err("Saved pin changed. Please add the host again.".into());
        }
        Ok(())
    }

    pub(crate) fn check(&self, lib: &Library) -> Result<()> {
        self.check_credentials()?;
        let added = &self.addition.host;
        if !self.addition.forgotten_slot
            || self.address() != added.preferred_address()
            || self.addition.target.dir != lib.home().join("key").join(added.credential_id())
            || HostLibrary::from_settings(&Settings::load(lib.home())?)? != lib.hosts
        {
            return Err("Saved hosts changed. Please add the host again.".into());
        }
        check_bindings(&lib.hosts, added)?;
        let mut staged = lib.hosts.clone();
        if staged.upsert(added.clone()) != Some(lib.hosts.list().len()) {
            return Err("Saved hosts changed. Please add the host again.".into());
        }
        Ok(())
    }

    pub(crate) fn pair(mut self, code: &str, cancel: Cancellation) -> Result<Recovered> {
        cancel.check()?;
        self.check_credentials()?;
        let target = &self.addition.target;
        let plain = Desktop::plain();
        let endpoint = target.preflight(&plain, &cancel)?;
        self.check_credentials()?;
        let identity = credentials::load(&target.dir)?;
        if identity.cert_pem() != self.client {
            return Err("Client identity changed".into());
        }
        let tls = |der: &[u8]| Desktop::paired(identity.cert_pem(), identity.key_pem(), der);
        let pin = endpoint.pair(&plain, &identity, code, cancel.clone(), tls)?;
        // Verify the new leaf and the server's paired state over this exact
        // route before offering any local change to the main thread.
        let verified = endpoint.connect_cancellable(tls(&pin)?, &cancel)?;
        if let (Some(before), Some(after)) = (
            normalize_mac_address(&target.host.mac),
            normalize_mac_address(&verified.info().mac),
        ) {
            if before != after {
                return Err("Host identity changed".into());
            }
        }
        self.check_credentials()?;
        self.addition.host.hostname = verified.info().hostname.clone();
        Ok(Recovered { review: self, pin })
    }
}

impl Recovered {
    pub(crate) fn save(self, lib: &mut Library) -> Result<usize> {
        self.review.check(lib)?;
        let dir = &self.review.addition.target.dir;
        let old = &self.review.old_pin;
        credentials::install_pin_if(dir, Some(old), &self.pin)?;
        match lib.remember(self.review.addition.host) {
            Ok(index) => Ok(index),
            Err(error) => {
                // Keep the previous credential on a failed settings write.
                // Never roll back over a third party's intervening change.
                credentials::install_pin_if(dir, Some(&self.pin), old)?;
                Err(error)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::can_review;
    use artemis_transport::Error;
    #[test]
    fn timeouts_and_connection_failures_do_not_offer_pin_replacement() {
        for reason in [
            Error::Connection,
            Error::Timeout,
            Error::Cancelled,
            Error::TlsUnavailable,
        ] {
            assert!(!can_review(&reason));
        }
    }
}
