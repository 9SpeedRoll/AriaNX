//! Best-effort identification after paired discovery. Never use the paired
//! transport to contact web services, even when they share the host pin.
use super::{host, Connected, Interruptible, Result, Transport};
use crate::pair::Cancellation;

#[cfg(target_os = "horizon")]
impl Connected<crate::desktop::Desktop> {
    pub(crate) fn identify(&mut self, cancel: &Cancellation) -> Result<Option<host::HostIdentity>> {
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
        &mut self,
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
                // A later paired /serverinfo may start advertising permission
                // fields even if the initial response had none.
                self.probed_kind = Some(hint.kind);
                self.narrow_inferred_apollo();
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
    use host::{App, HostKind, Request};
    use std::cell::{Cell, RefCell};

    const INFO: &str = include_str!("../../../host/tests/server.xml");
    const APOLLO_FIELDS: &str = "<Permission>0x130000</Permission><ServerCommand>Restart</ServerCommand><currentgameuuid>game</currentgameuuid>";
    const DISPLAY: &str = "<VirtualDisplayCapable>true</VirtualDisplayCapable>";

    #[derive(Clone)]
    struct Paired {
        xml: String,
        launch: RefCell<Option<String>>,
    }
    impl Transport for Paired {
        fn send(&self, _: &str, request: &Request) -> Result<Vec<u8>> {
            match request.path.split('?').next().unwrap() {
                "/serverinfo" => Ok(self.xml.as_bytes().to_vec()),
                "/applist" if request.https => Ok(br#"<root status_code="200"><App><ID>7</ID><AppTitle>Game</AppTitle><UUID>game</UUID></App></root>"#.to_vec()),
                "/launch" if request.https => {
                    self.launch.replace(Some(request.path.clone()));
                    Ok(br#"<root status_code="200"><gamesession>1</gamesession></root>"#.to_vec())
                }
                _ => panic!("Unexpected paired operation"),
            }
        }
    }

    fn connected(fields: &str) -> Connected<Paired> {
        Endpoint::direct("pc.local:49000".parse().unwrap())
            .connect(Paired {
                xml: INFO.replace("</root>", &format!("{fields}</root>")),
                launch: RefCell::new(None),
            })
            .unwrap()
    }

    struct Vibeshine;
    impl Transport for Vibeshine {
        fn send(&self, url: &str, request: &Request) -> Result<Vec<u8>> {
            assert!(request.body.is_none() && request.https);
            assert_eq!(url, "https://pc.local:47990/");
            Ok(b"<title>Vibeshine</title>".to_vec())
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
        let mut host = connected(DISPLAY);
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

    fn assert_restricted(host: &Connected<Paired>, kind: HostKind) {
        assert_eq!(host.info().kind, kind);
        assert_eq!(host.info().permission, Some(0x130000));
        assert!(host.info().commands().is_empty());
        assert_eq!(host.info().command_index(0), None);
        assert!(!host.info().supports_input_only());
        // The fixture panics if either operation reaches the transport.
        assert!(host.clipboard().is_err());
        assert!(host.set_clipboard("test").is_err());
    }

    #[test]
    fn contradictory_identity_vetoes_inference_on_browser_worker_and_restart() {
        let cancel = Cancellation::default();
        for kind in [HostKind::Vibeshine, HostKind::Punktfunk] {
            let display = if kind == HostKind::Vibeshine {
                DISPLAY
            } else {
                ""
            };
            let mut host = connected(&format!("{APOLLO_FIELDS}{display}"));
            assert!(host.info().can_send_commands());
            assert!(host.info().can_read_clipboard() && host.info().can_write_clipboard());
            assert!(host.info().supports_input_only());
            if kind == HostKind::Vibeshine {
                host.probe_identity(&Vibeshine, &cancel).unwrap();
            } else {
                host.probe_identity(&Guest(Cell::new(0), None), &cancel)
                    .unwrap();
            }
            assert_restricted(&host, kind);
            let app = App {
                id: 7,
                name: "Game".into(),
                uuid: "game".into(),
                server_order: 0,
            };
            let mut worker = host.clone();
            let launch = crate::launch::Launch {
                app: &app,
                profile: &Default::default(),
                screen: (1280, 720),
                controllers: 1,
                encrypted: false,
            };
            worker.negotiate(&launch, "", &cancel).unwrap();
            assert_restricted(&worker, kind);
            let path = worker.transport.launch.into_inner().unwrap();
            assert_eq!(path.contains("&appuuid=game"), kind == HostKind::Vibeshine);
            let mut restart = host.after_stream_started(&app).unwrap();
            restart.transport.xml = restart
                .transport
                .xml
                .replace("0</currentgame>", "7</currentgame>");
            restart
                .revalidate_launch(7, Some(&app), None, &cancel)
                .unwrap();
            assert_restricted(&restart, kind);
        }
    }

    #[test]
    fn hint_never_upgrades_sunshine_or_overrides_fresh_paired_metadata() {
        let cancel = Cancellation::default();
        let mut host = connected(DISPLAY);
        host.probe_identity(&Vibeshine, &cancel).unwrap();
        host.transport.xml = INFO.to_owned();
        host.revalidate_launch(7, None, None, &cancel).unwrap();
        assert_eq!(host.info().kind, HostKind::Sunshine);
        assert!(!host.info().extended_launch());

        // Only later does this host publish an Apollo-like permission field.
        let inferred = INFO.replace("</root>", "<Permission>0x130000</Permission></root>");
        host.transport.xml = inferred.clone();
        host.revalidate_launch(7, None, None, &cancel).unwrap();
        assert!(!host.info().can_write_clipboard());
        let previous = host.info().clone();
        for invalid in [
            inferred.replace("1</PairStatus>", "0</PairStatus>"),
            inferred.replace("0</currentgame>", "8</currentgame>"),
        ] {
            host.transport.xml = invalid;
            assert!(host.revalidate_launch(7, None, None, &cancel).is_err());
            assert_eq!(host.info(), &previous);
        }
        host.transport.xml = inferred
            .replace("7.1.431.0", "Apollo")
            .replace("0x130000", "0x20000");
        host.revalidate_launch(7, None, None, &cancel).unwrap();
        assert_eq!(host.info().kind, HostKind::Apollo);
        assert!(host.info().can_read_clipboard());
        assert!(!host.info().can_write_clipboard());
        assert!(connected(APOLLO_FIELDS).info().can_send_commands());
    }
}
