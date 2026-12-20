use artemis_client::control::{Endpoint, Result, Transport};
use artemis_host::Request;
use std::cell::RefCell;

const INFO: &str = include_str!("../../host/tests/server.xml");

#[test]
fn unavailable_gamestream_is_diagnosed_only_by_the_pinned_direct_guest() {
    use artemis_host::{Route, PUNKTFUNK_GAMESTREAM_REQUIRED};
    use artemis_transport::Error;
    struct Backend {
        guest: bool,
        health: Option<&'static [u8]>,
        direct: bool,
    }
    impl Transport for Backend {
        fn identity_guest(&self) -> Option<Self> {
            assert!(self.direct && !self.guest);
            self.health.map(|_| Self {
                guest: true,
                ..*self
            })
        }
        fn send(&self, url: &str, request: &Request) -> Result<Vec<u8>> {
            if !self.guest {
                assert!(request.path.starts_with("/serverinfo?") && !request.https);
                return Err(Error::Connection.into());
            }
            assert_eq!(url, "https://pc.local:47992/api/v1/health");
            assert!(request.https && request.body.is_none());
            assert_eq!(request.timeout_ms, 750);
            Ok(self.health.unwrap().to_vec())
        }
    }
    struct Relay;
    impl artemis_client::control::Relay for Relay {
        fn map_tcp(&self, _: u16, _: u16) -> Result<()> {
            Ok(())
        }
    }
    let endpoint = Endpoint::direct("pc.local:49000".parse().unwrap());
    let healthy = Some(br#"{"status":"ok","abi_version":2,"version":"1.2"}"#.as_slice());
    for health in [None, Some(b"{}".as_slice()), healthy] {
        let error = endpoint
            .connect(Backend {
                guest: false,
                health,
                direct: true,
            })
            .err()
            .unwrap();
        if health == healthy {
            assert_eq!(error.to_string(), PUNKTFUNK_GAMESTREAM_REQUIRED);
            assert!(error.to_string().len() <= 74);
        } else {
            assert_eq!(error.downcast_ref::<Error>(), Some(&Error::Connection));
        }
    }
    for route in [Route::Loopback, Route::NetBird] {
        let endpoint = Endpoint::tunneled(
            "pc.local".parse().unwrap(),
            route,
            std::sync::Arc::new(Relay),
        )
        .unwrap();
        let error = endpoint
            .connect(Backend {
                guest: false,
                health: healthy,
                direct: false,
            })
            .err()
            .unwrap();
        assert_eq!(error.downcast_ref::<Error>(), Some(&Error::Connection));
    }
}

#[test]
fn mapping_failure_stops_before_dial() {
    struct Offline;
    impl artemis_client::control::Relay for Offline {
        fn map_tcp(&self, _: u16, _: u16) -> Result<()> {
            Err("relay unavailable".into())
        }
    }
    let endpoint = Endpoint::tunneled(
        "host".parse().unwrap(),
        artemis_host::Route::Loopback,
        std::sync::Arc::new(Offline),
    )
    .unwrap();
    let error = endpoint.probe(&Fixture::new(vec![])).unwrap_err();
    assert_eq!(error.to_string(), "relay unavailable");
}

#[derive(Clone)]
struct Fixture(RefCell<Vec<(&'static str, String)>>);
impl Fixture {
    fn new(mut responses: Vec<(&'static str, String)>) -> Self {
        responses.reverse();
        Self(RefCell::new(responses))
    }
}
impl Transport for Fixture {
    fn send(&self, url: &str, _: &Request) -> Result<Vec<u8>> {
        let (expected, body) = self.0.borrow_mut().pop().expect("unexpected request");
        assert_eq!(url.split('?').next().unwrap(), expected);
        Ok(body.into_bytes())
    }
}

#[test]
fn probe_does_not_trust_http_permissions() {
    let spoofed = INFO.replace(
        "</root>",
        "<Permission>0xffffffff</Permission><ServerCommand>test</ServerCommand></root>",
    );
    let endpoint = Endpoint::direct("pc".parse().unwrap());
    let result = endpoint
        .probe(&Fixture::new(vec![("http://pc:47989/serverinfo", spoofed)]))
        .unwrap();
    assert!(!result.paired);
    assert!(!result.can_send_commands());
    assert!(!result.can_read_clipboard());
}

#[test]
fn paired_ipv6_uses_advertised_port_and_preserves_order() {
    let endpoint = Endpoint::direct("[::1]:48000".parse().unwrap());
    let info = INFO.replace("47984", "48002");
    let mut host=endpoint.connect(Fixture::new(vec![
        ("http://[::1]:48000/serverinfo",info.clone()),
        ("https://[::1]:48002/serverinfo",info),
        ("https://[::1]:48002/applist",r#"<root status_code="200"><App><ID>9</ID><AppTitle>Z</AppTitle></App><App><ID>5</ID><AppTitle>A</AppTitle></App></root>"#.into()),
        ("https://[::1]:48002/cancel",r#"<root status_code="200"><cancel>0</cancel></root>"#.into()),
    ])).unwrap();
    let apps = host.apps().unwrap();
    assert_eq!(apps.iter().map(|a| a.id).collect::<Vec<_>>(), [9, 5]);
    assert!(host.clipboard().is_err());
    assert!(host.cancel().is_err());
}

#[test]
fn unpaired_tls_reply_refuses_connection() {
    let endpoint = Endpoint::direct("pc".parse().unwrap());
    assert!(endpoint
        .connect(Fixture::new(vec![
            ("http://pc:47989/serverinfo", INFO.into()),
            (
                "https://pc:47984/serverinfo",
                INFO.replace("1</PairStatus>", "0</PairStatus>")
            ),
        ]))
        .is_err());
}

#[test]
fn tls_error_is_final() {
    struct Rejected;
    impl Transport for Rejected {
        fn send(&self, _: &str, r: &Request) -> Result<Vec<u8>> {
            if r.https {
                Err("certificate rejected".into())
            } else {
                Ok(INFO.as_bytes().to_vec())
            }
        }
    }
    let endpoint = Endpoint::direct("pc".parse().unwrap());
    let error = endpoint.connect(Rejected).err().unwrap();
    assert_eq!(error.to_string(), "certificate rejected");
}

#[test]
fn netbird_routes_metadata_launch_and_resume_to_the_advertised_ports() {
    use artemis_client::control::Relay;
    use artemis_host::{LaunchOptions, Route};
    use std::sync::{Arc, Mutex};
    #[derive(Default)]
    struct Tunnel(Mutex<Vec<(u16, u16)>>);
    impl Relay for Tunnel {
        fn map_tcp(&self, local: u16, remote: u16) -> Result<()> {
            self.0.lock().unwrap().push((local, remote));
            Ok(())
        }
    }
    let relay = Arc::new(Tunnel::default());
    let endpoint =
        Endpoint::tunneled("pc:50005".parse().unwrap(), Route::NetBird, relay.clone()).unwrap();
    let info = INFO.replace("47984", "50000");
    let apps = r#"<root status_code="200"><App><ID>9</ID><AppTitle>Game</AppTitle></App></root>"#;
    let mut host=endpoint.connect(Fixture::new(vec![
        ("http://127.0.0.1:47989/serverinfo",info.clone()),
        ("https://127.0.0.1:47984/serverinfo",info.clone()),
        ("https://127.0.0.1:47984/applist",apps.into()),
        ("https://127.0.0.1:47984/serverinfo",info.clone()),
        ("https://127.0.0.1:47984/launch",r#"<root status_code="200"><gamesession>1</gamesession><sessionUrl0>rtsp://pc:50026/stream</sessionUrl0></root>"#.into()),
        ("https://127.0.0.1:47984/applist",apps.into()),
        ("https://127.0.0.1:47984/serverinfo",info.replace("0</currentgame>", "9</currentgame>")),
        ("https://127.0.0.1:47984/resume",r#"<root status_code="200"><resume>1</resume></root>"#.into()),
    ])).unwrap();
    let options = LaunchOptions {
        app_id: 9,
        width: 1280,
        height: 720,
        fps: 60,
        ..Default::default()
    };
    let stream = host.launch(&options, &[1; 16], "").unwrap();
    assert_eq!(stream.url.as_deref(), Some("rtsp://127.0.0.1:48010/stream"));
    assert_eq!(host.info().current_game, 9);
    host.launch(&options, &[2; 16], "").unwrap();
    // This fixture cannot attest a live mapping. Shutdown must not remap
    // any port or issue an HTTP request to an unverified destination.
    assert_eq!(
        host.cancel_on_exit().unwrap_err().to_string(),
        "Stream route unavailable at exit"
    );
    assert_eq!(
        *relay.0.lock().unwrap(),
        [
            (47989, 50005),
            (47984, 50000),
            (47984, 50000),
            (47984, 50000),
            (47984, 50000),
            (48010, 50026),
            (47984, 50000),
            (47984, 50000),
            (47984, 50000),
            (48010, 50026)
        ]
    );
}

#[test]
fn restart_and_exit_reject_idle_reassigned_and_unpaired_apps() {
    use artemis_client::launch::Launch;
    use artemis_host::App;
    let endpoint = Endpoint::direct("pc".parse().unwrap());
    let running = INFO.replace("0</currentgame>", "7</currentgame>").replace(
        "</root>",
        "<currentgameuuid>expected</currentgameuuid></root>",
    );
    let app = App {
        id: 7,
        name: "Test".into(),
        uuid: "expected".into(),
        server_order: 0,
    };
    let launch = Launch {
        app: &app,
        profile: &Default::default(),
        encrypted: false,
        screen: (1280, 720),
        controllers: 1,
    };
    let list = r#"<root status_code="200"><App><ID>7</ID><AppTitle>Test</AppTitle><UUID>expected</UUID></App></root>"#;
    for fresh in [
        INFO.to_owned(),
        running.replace("expected", "different"),
        running.replace("1</PairStatus>", "0</PairStatus>"),
        running.replace("7</currentgame>", "8</currentgame>"),
    ] {
        // No /cancel, /launch or /resume in the fixture. Any additional
        // request panics, including on a stale session or a failed preflight.
        let connect = |restart| {
            let mut replies = vec![
                ("http://pc:47989/serverinfo", INFO.into()),
                ("https://pc:47984/serverinfo", INFO.into()),
            ];
            if restart {
                replies.push(("https://pc:47984/applist", list.into()));
            }
            replies.push(("https://pc:47984/serverinfo", fresh.clone()));
            let mut browser = endpoint.connect(Fixture::new(replies)).unwrap();
            assert!(browser.cancel_on_exit().is_err());
            let session = browser.after_stream_started(&app).unwrap();
            assert_eq!(browser.info().current_game, 0);
            assert_eq!(session.info().current_game, 7);
            session
        };
        assert!(connect(false).cancel_on_exit().is_err());
        assert!(connect(true)
            .negotiate(&launch, "", &Default::default())
            .is_err());
    }
}

#[test]
fn changed_session_and_unpaired_host_never_receive_a_launch_or_resume() {
    use artemis_client::launch::Launch;
    use artemis_host::App;
    let endpoint = Endpoint::direct("pc".parse().unwrap());
    let running = INFO.replace("0</currentgame>", "7</currentgame>").replace(
        "</root>",
        "<currentgameuuid>active</currentgameuuid></root>",
    );
    let list = r#"<root status_code="200"><App><ID>7</ID><AppTitle>Test</AppTitle><UUID>app-uuid</UUID></App></root>"#;
    for fresh in [
        running.replace("7</currentgame>", "8</currentgame>"),
        running.replace("active", "new"),
        running.replace("1</PairStatus>", "0</PairStatus>"),
        INFO.into(),
    ] {
        let mut host = endpoint
            .connect(Fixture::new(vec![
                ("http://pc:47989/serverinfo", INFO.into()),
                ("https://pc:47984/serverinfo", running.clone()),
                ("https://pc:47984/applist", list.into()),
                ("https://pc:47984/serverinfo", fresh),
            ]))
            .unwrap();
        let launch = Launch {
            app: &App {
                id: 7,
                name: "Test".into(),
                uuid: "app-uuid".into(),
                server_order: 5,
            },
            profile: &Default::default(),
            screen: (1280, 720),
            controllers: 1,
            encrypted: false,
        };
        let error = host
            .negotiate(&launch, "", &Default::default())
            .err()
            .unwrap();
        assert!(error.to_string().contains("Host session changed"));
        assert_eq!(host.info().current_game, 7);
    }
}

#[test]
fn missing_reassigned_or_ambiguous_apps_do_not_launch() {
    use artemis_client::launch::Launch;
    use artemis_host::App;
    let endpoint = Endpoint::direct("pc".parse().unwrap());
    let app = "<App><ID>7</ID><AppTitle>Selected</AppTitle><UUID>original</UUID></App>";
    for contents in [
        String::new(),
        app.replace("original", "new"),
        app.replace("Selected", "Other"),
        app.repeat(2),
    ] {
        let mut host = endpoint
            .connect(Fixture::new(vec![
                ("http://pc:47989/serverinfo", INFO.into()),
                ("https://pc:47984/serverinfo", INFO.into()),
                (
                    "https://pc:47984/applist",
                    format!(r#"<root status_code="200">{contents}</root>"#),
                ),
            ]))
            .unwrap();
        let launch = Launch {
            app: &App {
                id: 7,
                name: "Selected".into(),
                uuid: "original".into(),
                server_order: 0,
            },
            profile: &Default::default(),
            screen: (1280, 720),
            controllers: 1,
            encrypted: false,
        };
        let error = host
            .negotiate(&launch, "", &Default::default())
            .err()
            .unwrap();
        assert!(error.to_string().starts_with("Application "));
    }
}

#[test]
fn cancellation_after_final_pinned_read_suppresses_the_mutating_command() {
    use artemis_client::pair::Cancellation;
    use artemis_host::LaunchOptions;
    struct CancelOnFreshInfo(Cancellation, std::cell::Cell<usize>);
    impl Transport for CancelOnFreshInfo {
        fn send(&self, _: &str, request: &Request) -> Result<Vec<u8>> {
            if request.path.starts_with("/applist?") {
                assert!(request.https);
                return Ok(br#"<root status_code="200"><App><ID>7</ID><AppTitle>Game</AppTitle></App></root>"#.to_vec());
            }
            assert!(request.path.starts_with("/serverinfo?"));
            if request.https {
                if self.1.get() == 1 {
                    assert!(self.0.cancel());
                }
                self.1.set(self.1.get() + 1);
            }
            Ok(INFO.as_bytes().to_vec())
        }
    }
    let token = Cancellation::default();
    let mut host = Endpoint::direct("pc".parse().unwrap())
        .connect(CancelOnFreshInfo(token.clone(), Default::default()))
        .unwrap();
    let options = LaunchOptions {
        app_id: 7,
        width: 1280,
        height: 720,
        fps: 60,
        ..Default::default()
    };
    assert!(host
        .launch_cancellable(&options, &[1; 16], "", &token)
        .is_err());
    assert!(token.cancelled());
    assert_eq!(host.info().current_game, 0);
}
