//! HostTab::reloadHost and GameStreamClient::wake_up_host. Never acquire
//! tunnel leases for passive checks. Only serverinfo reads are retried.
use super::*;
use crate::control::Transport;
use artemis_host_ui::HostStatus;
use std::time::Duration;

impl Target {
    pub(crate) fn current(&self, library: &Library, index: usize) -> bool {
        (self.routes.manager().is_ok() || self.routes.starting() && self.has_lan())
            && self.same_host(library, index)
    }

    pub(crate) fn same_host(&self, library: &Library, index: usize) -> bool {
        library.hosts.list().get(index).is_some_and(|h| {
            h.mac == self.host.mac && h.endpoints == self.host.endpoints && h.matches(&self.host)
        })
    }

    pub(crate) fn passive(&self) -> bool {
        self.host
            .endpoints
            .iter()
            .all(|e| matches!(binding(e), Ok(None)))
    }

    pub(crate) fn check_host(&self, cancel: &Cancellation) -> Result<HostStatus> {
        let pinned = self
            .has_pin()?
            .then(|| self.authenticated(cancel))
            .transpose()?;
        self.check_with(&Desktop::plain(), pinned, cancel)
    }

    /// Explicit address checks may use the saved certificate over a VPN.
    /// Background status checks never open a relay.
    pub(crate) fn check_selected_host(&self, cancel: &Cancellation) -> Result<HostStatus> {
        match self.check_host(cancel) {
            // Preserve LAN availability and wake behavior. Only retry an
            // unbound literal route that the active VPN refused to dial directly.
            Err(err) if err.is::<TunnelOwned>() && self.has_pin()? => {
                let pinned = self.authenticated(cancel)?;
                self.route_attempts(cancel, true, |endpoint, inferred| {
                    if !inferred {
                        return Err(TunnelOwned.into());
                    }
                    let connected = self.connect_saved(endpoint, pinned.clone(), true, cancel)?;
                    Ok(HostStatus::Ready(connected.address().to_string()))
                })
            }
            result => result,
        }
    }

    fn check_with<T: Transport + Clone>(
        &self,
        plain: &impl Transport,
        pinned: Option<T>,
        cancel: &Cancellation,
    ) -> Result<HostStatus> {
        let mut reached = false;
        let expected = normalize_mac_address(&self.host.mac);
        if self.routes.starting() && self.has_lan() {
            let status = self.lan_attempt(cancel, |endpoint| {
                let info = endpoint.probe(&Interruptible(plain, cancel))?;
                let Some(tls) = pinned.as_ref() else {
                    return Ok(HostStatus::PairRequired);
                };
                let connected = endpoint.connect_probed(tls.clone(), info.https_port, cancel)?;
                let actual = normalize_mac_address(&connected.info().mac);
                if let (Some(saved), Some(actual)) = (expected.as_ref(), actual) {
                    if saved != &actual {
                        return Err("Host identity changed".into());
                    }
                }
                Ok(HostStatus::Ready(endpoint.address.to_string()))
            })?;
            // Not on this LAN. Leave the verdict until the VPN can be tried.
            return status.ok_or_else(|| "VPN is still connecting".into());
        }
        // A saved Tailscale address can use the external sysmodule with
        // pinned TLS. Keep built-in peer inference exclusive to explicit checks.
        let external = pinned.is_some() && self.routes.manager()?.active_provider().is_none();
        let result = self.route_attempts(cancel, external, |endpoint, _| {
            let info = endpoint.probe(&Interruptible(plain, cancel))?;
            reached = true;
            let mac = if let Some(tls) = pinned.as_ref() {
                endpoint
                    .connect_probed(tls.clone(), info.https_port, cancel)?
                    .info()
                    .mac
                    .clone()
            } else {
                info.mac
            };
            if let (Some(saved), Some(actual)) = (expected.as_ref(), normalize_mac_address(&mac)) {
                if saved != &actual {
                    return Err("Host identity changed".into());
                }
            }
            Ok(if pinned.is_some() {
                HostStatus::Ready(endpoint.address.to_string())
            } else {
                // Never trust PairStatus from an unpinned HTTP response.
                HostStatus::PairRequired
            })
        });
        cancel.check()?;
        let manager = self.routes.manager()?;
        if manager.active_provider().is_some() && !manager.routes_authoritative() {
            return Err("Waiting for VPN routes".into());
        }
        match result {
            Ok(status) => Ok(status),
            Err(_) if reached => Ok(HostStatus::Unverified),
            Err(err) if err.is::<TunnelOwned>() => Err(err),
            Err(_) => Ok(HostStatus::Offline),
        }
    }
}

impl WakePlan {
    pub(crate) fn wake(
        &self,
        target: &Target,
        broadcast: Broadcast,
        cancel: &Cancellation,
    ) -> Result<HostStatus> {
        poll_wake(
            cancel,
            || self.send(broadcast, cancel).map(|_| ()),
            || target.check_host(cancel),
            || {
                // libnx must not wait a full second on back or exit.
                for _ in 0..20 {
                    cancel.check()?;
                    std::thread::sleep(Duration::from_millis(50));
                }
                Ok(())
            },
        )
    }
}

fn poll_wake(
    cancel: &Cancellation,
    mut send: impl FnMut() -> Result<()>,
    mut check: impl FnMut() -> Result<HostStatus>,
    mut wait: impl FnMut() -> Result<()>,
) -> Result<HostStatus> {
    for attempt in 0..20 {
        cancel.check()?;
        if attempt % 5 == 0 {
            send()?;
            cancel.check()?;
        }
        let status = check()?;
        cancel.check()?;
        if status != HostStatus::Offline || attempt == 19 {
            return Ok(status);
        }
        wait()?;
    }
    unreachable!()
}

#[cfg(test)]
mod tests {
    use super::*;
    use artemis_host::Request;
    use std::cell::{Cell, RefCell};

    #[test]
    fn wake_schedule_matches_streaming_game_stream_client() {
        for (online, expected, attempts, sends) in [
            (Some(0), HostStatus::PairRequired, 1, vec![0]),
            (Some(11), HostStatus::PairRequired, 12, vec![0, 5, 10]),
            (None, HostStatus::Offline, 20, vec![0, 5, 10, 15]),
        ] {
            let polls = Cell::new(0);
            let mut sent = vec![];
            let mut waits = 0;
            let status = poll_wake(
                &Cancellation::default(),
                || {
                    sent.push(polls.get());
                    Ok(())
                },
                || {
                    let n = polls.get();
                    polls.set(n + 1);
                    Ok(if online == Some(n) {
                        HostStatus::PairRequired
                    } else {
                        HostStatus::Offline
                    })
                },
                || {
                    waits += 1;
                    Ok(())
                },
            )
            .unwrap();
            assert_eq!(status, expected);
            assert_eq!((polls.get(), waits), (attempts, attempts - 1));
            assert_eq!(sent, sends);
        }
    }

    #[test]
    fn cancellation_route_failure_and_bad_pins_stop_the_wake_loop() {
        let cancel = Cancellation::default();
        let mut sends = 0;
        let mut waits = 0;
        assert!(poll_wake(
            &cancel,
            || {
                sends += 1;
                Ok(())
            },
            || Ok(HostStatus::Offline),
            || {
                waits += 1;
                if waits == 5 {
                    cancel.cancel();
                }
                Ok(())
            }
        )
        .is_err());
        assert_eq!((sends, waits), (1, 5));
        assert!(poll_wake(
            &Cancellation::default(),
            || Err("Route changed".into()),
            || panic!(),
            || panic!()
        )
        .is_err());
        assert_eq!(
            poll_wake(
                &Cancellation::default(),
                || Ok(()),
                || Ok(HostStatus::Unverified),
                || panic!()
            )
            .unwrap(),
            HostStatus::Unverified
        );
    }

    #[derive(Clone)]
    struct Check<'a>(&'a RefCell<Vec<String>>, bool);
    impl Transport for Check<'_> {
        fn send(&self, url: &str, req: &Request) -> Result<Vec<u8>> {
            assert!(req.path.starts_with("/serverinfo"));
            self.0
                .borrow_mut()
                .push(url.split('/').nth(2).unwrap().into());
            if url.contains("10.0.0.1:") {
                return Err("Asleep".into());
            }
            let info = include_str!("../../../host/tests/server.xml");
            if self.1 {
                return Ok(info.replace("<PairStatus>1", "<PairStatus>0").into_bytes());
            }
            Ok(info.as_bytes().to_vec())
        }
    }

    #[test]
    fn readiness_checks_only_serverinfo_across_addresses_and_preserves_the_library() {
        let mut host = Host {
            mac: "00:01:02:03:04:05".into(),
            ..Default::default()
        };
        host.add_endpoint("Local", "10.0.0.1");
        host.add_endpoint("Custom", "10.0.0.2:51000");
        let mesh = Mesh::fake(artemis_remote::Manager::new(vec![]).unwrap());
        let mut target = Target {
            pairing_name: String::new(),
            host: host.clone(),
            dir: PathBuf::new(),
            routes: mesh.routes(),
        };
        let calls = RefCell::new(vec![]);
        let plain = Check(&calls, false);
        let revoked = Check(&calls, true);
        let cancel = Cancellation::default();
        assert!(target.passive());
        assert_eq!(
            target
                .check_with(&plain, Some(plain.clone()), &cancel)
                .unwrap(),
            HostStatus::Ready("10.0.0.2:51000".into())
        );
        assert_eq!(
            *calls.borrow(),
            ["10.0.0.1:47989", "10.0.0.2:51000", "10.0.0.2:47984"]
        );
        assert_eq!(target.host, host);
        assert_eq!(
            target.check_with(&plain, Some(revoked), &cancel).unwrap(),
            HostStatus::Unverified
        );
        assert_eq!(
            target.check_with(&plain, None::<Check>, &cancel).unwrap(),
            HostStatus::PairRequired
        );
        target.host.mac = "00:11:22:33:44:55".into();
        assert_eq!(
            target
                .check_with(&plain, Some(plain.clone()), &cancel)
                .unwrap(),
            HostStatus::Unverified
        );
        target.host.endpoints[1]
            .extra
            .insert("provider_id".into(), "tailscale".into());
        assert!(!target.passive());
    }
}
