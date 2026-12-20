//! Best-effort identification after paired discovery. Never use the paired
//! transport to contact web services, even when they share the host pin.
use super::{host, Connected, Interruptible, Result, Transport};
use crate::pair::Cancellation;

#[cfg(target_os = "horizon")]
impl Connected<crate::desktop::Desktop> {
    pub(crate) fn identify(&self, cancel: &Cancellation) -> Result<Option<host::HostIdentity>> {
        cancel.check()?;
        if self.info.identity_probes(self.route()).is_empty() {
            return Ok(None);
        }
        let Ok(anonymous) = self.transport.identity_transport() else {
            return Ok(None);
        };
        self.probe_identity(&anonymous, cancel)
    }
}

impl<T: Transport> Connected<T> {
    fn probe_identity(
        &self,
        anonymous: &impl Transport,
        cancel: &Cancellation,
    ) -> Result<Option<host::HostIdentity>> {
        cancel.check()?;
        for &probe in self.info.identity_probes(self.route()) {
            let answer = self.endpoint.send(
                &Interruptible(anonymous, cancel),
                Some(probe.port()),
                probe.request(),
            );
            cancel.check()?;
            // The identity-only transport rejects every status except 200.
            if let Some(hint) = answer.ok().and_then(|body| probe.parse(200, &body)) {
                return Ok(Some(hint));
            }
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::control::Endpoint;
    use host::{HostKind, Request};
    use std::cell::Cell;

    struct Paired;
    impl Transport for Paired {
        fn send(&self, _: &str, request: &Request) -> Result<Vec<u8>> {
            assert!(request.path.starts_with("/serverinfo"));
            Ok(include_bytes!("../../../host/tests/server.xml").to_vec())
        }
    }

    struct Guest<'a>(Cell<usize>, Option<&'a Cancellation>);
    impl Transport for Guest<'_> {
        fn send(&self, url: &str, request: &Request) -> Result<Vec<u8>> {
            assert!(request.body.is_none() && request.https);
            assert_eq!(request.timeout_ms, 750);
            assert_eq!(request.max_response_bytes, 65536);
            self.0.set(self.0.get() + 1);
            if let Some(cancel) = self.1 {
                cancel.cancel();
            }
            match request.path.as_str() {
                "/" => {
                    assert_eq!(url, "https://pc.local:47990/");
                    Err("Unavailable".into())
                }
                "/api/v1/health" => {
                    assert_eq!(url, "https://pc.local:47992/api/v1/health");
                    Ok(br#"{"status":"ok","version":"0.21","abi_version":1}"#.to_vec())
                }
                _ => panic!("Unexpected identity request"),
            }
        }
    }

    #[test]
    fn probes_use_only_the_guest_and_respect_route_and_cancellation() {
        let mut host = Endpoint::direct("pc.local:49000".parse().unwrap())
            .connect(Paired)
            .unwrap();
        host.info.virtual_display_capable = true;
        let cancel = Cancellation::default();
        let guest = Guest(Cell::new(0), None);
        let detected = host.probe_identity(&guest, &cancel).unwrap().unwrap();
        assert_eq!(detected.kind, HostKind::Punktfunk);
        assert_eq!(host.info.kind, HostKind::Sunshine);
        assert_eq!(guest.0.get(), 2);
        host.endpoint.route = host::Route::NetBird;
        assert!(host.probe_identity(&guest, &cancel).unwrap().is_none());
        assert_eq!(guest.0.get(), 2);
        host.endpoint.route = host::Route::Direct;
        let guest = Guest(Cell::new(0), Some(&cancel));
        assert!(host.probe_identity(&guest, &cancel).is_err());
        assert_eq!(guest.0.get(), 1);
    }
}
