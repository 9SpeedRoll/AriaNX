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
        host.cancel_on_exit(&artemis_host::App {
            id: 9,
            name: "Game".into(),
            uuid: String::new(),
            server_order: 0,
        })
        .unwrap_err()
        .to_string(),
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
fn resume_without_a_url_uses_the_selected_rtsp_listener() {
    use artemis_client::control::Relay;
    use artemis_host::{LaunchOptions, Route};
    use std::sync::{Arc, Mutex};

    struct Resume(&'static str);
    impl Transport for Resume {
        fn send(&self, _: &str, request: &Request) -> Result<Vec<u8>> {
            if request.path.starts_with("/serverinfo?") {
                return Ok(INFO
                    .replace("0</currentgame>", "9</currentgame>")
                    .replace("7.1.431.-1", self.0)
                    .into_bytes());
            }
            assert!(request.https);
            if request.path.starts_with("/applist?") {
                return Ok(br#"<root status_code="200"><App><ID>9</ID><AppTitle>Game</AppTitle></App></root>"#.to_vec());
            }
            assert!(request.path.starts_with("/resume?"));
            Ok(br#"<root status_code="200"><resume>1</resume></root>"#.to_vec())
        }
    }
    #[derive(Default)]
    struct Listener(Mutex<Option<(u16, u16)>>);
    impl Relay for Listener {
        fn map_tcp(&self, local: u16, remote: u16) -> Result<()> {
            *self.0.lock().unwrap() = Some((local, remote));
            Ok(())
        }
    }
    let options = LaunchOptions {
        app_id: 9,
        width: 1280,
        height: 720,
        fps: 60,
        ..Default::default()
    };
    // common-c falls back to 48010 only. A mirrored VPN port must match
    // the local listener; NetBird always exposes 48010 to the engine.
    for (route, address, version, expected, last_mapping) in [
        (
            Route::Direct,
            "pc:50005",
            "7.1.431.-1",
            Some("rtsp://pc:50026"),
            None,
        ),
        (
            Route::Direct,
            "[::1]:50005",
            "7.1.431.-1",
            Some("rtsp://[::1]:50026"),
            None,
        ),
        (
            Route::Direct,
            "pc:50005",
            "7.1.402.0",
            Some("rtspru://pc:50026"),
            None,
        ),
        (Route::Direct, "pc", "7.1.431.-1", None, None),
        (
            Route::Loopback,
            "pc:50005",
            "7.1.431.-1",
            Some("rtsp://127.0.0.1:50026"),
            Some((50026, 50026)),
        ),
        (
            Route::NetBird,
            "pc:50005",
            "7.1.431.-1",
            None,
            Some((48010, 50026)),
        ),
    ] {
        let relay = Arc::new(Listener::default());
        let addr = address.parse().unwrap();
        let endpoint = if route == Route::Direct {
            Endpoint::direct(addr)
        } else {
            Endpoint::tunneled(addr, route, relay.clone()).unwrap()
        };
        let mut host = endpoint.connect(Resume(version)).unwrap();
        let session = host.launch(&options, &[1; 16], "").unwrap();
        assert_eq!(host.stream_server(&session).session_url, expected);
        assert_eq!(*relay.0.lock().unwrap(), last_mapping);
    }
}

#[test]
fn unusable_rtsp_after_ack_preserves_the_validated_app_for_retry_and_exit() {
    let endpoint = Endpoint::direct("pc".parse().unwrap());
    let list = r#"<root status_code="200"><App><ID>7</ID><AppTitle>Test</AppTitle><UUID>selected</UUID></App></root>"#;
    let app = artemis_host::parse_app_list(list).unwrap().remove(0);
    let running = INFO.replace("0</currentgame>", "7</currentgame>").replace(
        "</root>",
        "<currentgameuuid>selected</currentgameuuid></root>",
    );
    let mut client = endpoint.connect(Fixture::new(vec![
        ("http://pc:47989/serverinfo", INFO.into()),
        ("https://pc:47984/serverinfo", INFO.into()),
        ("https://pc:47984/applist", list.into()),
        ("https://pc:47984/serverinfo", INFO.into()),
        ("https://pc:47984/launch", r#"<root status_code="200"><gamesession>1</gamesession><sessionUrl0>rtsp://pc:0</sessionUrl0></root>"#.into()),
        ("https://pc:47984/applist", list.into()),
        ("https://pc:47984/serverinfo", running.replace("selected", "replaced")),
        ("https://pc:47984/applist", list.into()),
        ("https://pc:47984/serverinfo", running),
        ("https://pc:47984/resume", r#"<root status_code="200"><gamesession>1</gamesession></root>"#.into()),
    ])).unwrap();
    let options = artemis_host::LaunchOptions {
        app_id: 7,
        width: 1280,
        height: 720,
        ..Default::default()
    };
    assert!(client.launch(&options, &[1; 16], "").is_err());
    assert_eq!(client.info().current_game, 7);
    assert_eq!(client.info().current_game_uuid, "selected");
    // A different session UUID never authorizes unscoped /cancel.
    assert!(client.cancel_on_exit(&app).is_err());
    // Retry after the original identity is restored must use /resume.
    client.launch(&options, &[2; 16], "").unwrap();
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
        let connect = || {
            let replies = vec![
                ("http://pc:47989/serverinfo", INFO.into()),
                ("https://pc:47984/serverinfo", INFO.into()),
                ("https://pc:47984/applist", list.into()),
                ("https://pc:47984/serverinfo", fresh.clone()),
            ];
            let mut browser = endpoint.connect(Fixture::new(replies)).unwrap();
            assert!(browser.cancel_on_exit(&app).is_err());
            let session = browser.after_stream_started(&app).unwrap();
            assert_eq!(browser.info().current_game, 0);
            assert_eq!(session.info().current_game, 7);
            session
        };
        assert_eq!(
            connect().cancel_on_exit(&app).unwrap_err().to_string(),
            "Host session changed before exit"
        );
        assert!(connect()
            .negotiate(&launch, "", &Default::default())
            .is_err());
    }
}

#[test]
fn exit_quit_rejects_removed_renamed_reassigned_and_ambiguous_selections() {
    use artemis_host::App;
    let selected = App {
        id: 7,
        name: "Selected".into(),
        uuid: "original".into(),
        server_order: 4,
    };
    let row = "<App><ID>7</ID><AppTitle>Selected</AppTitle><UUID>original</UUID></App>";
    let other_id = row.replace(">7<", ">8<");
    let endpoint = Endpoint::direct("pc".parse().unwrap());
    for contents in [
        String::new(),
        row.replace("original", "new"),
        row.replace("Selected", "Other"),
        row.repeat(2),
        format!("{row}{}", row.replace("original", "other")),
        format!("{row}{other_id}"),
        other_id,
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
            .unwrap()
            .after_stream_started(&selected)
            .unwrap();
        // A different input selection fails locally without consuming the reply.
        let different = App {
            id: 8,
            ..selected.clone()
        };
        assert!(host.cancel_on_exit(&different).is_err());
        // The fixture has no further replies. A stale app cannot even progress
        // to the session check, much less send the unscoped /cancel command.
        assert_eq!(
            host.cancel_on_exit(&selected).unwrap_err().to_string(),
            "Application changed before exit"
        );
        assert_eq!(host.info().current_game, 7);
        assert_eq!(host.info().current_game_uuid, "original");
    }
}

#[test]
fn exit_quit_requires_matching_running_and_catalog_uuids_when_available() {
    let endpoint = Endpoint::direct("pc".parse().unwrap());
    for (running_uuid, app_uuid, allowed) in [
        ("original", "replacement", false),
        ("original", "original", true),
        ("original", "", true),
        ("", "original", true),
        ("", "", true),
    ] {
        let running = INFO.replace("0</currentgame>", "7</currentgame>").replace(
            "</root>",
            &format!("<currentgameuuid>{running_uuid}</currentgameuuid></root>"),
        );
        let list = format!(
            r#"<root status_code="200"><App><ID>7</ID><AppTitle>Desktop</AppTitle><UUID>{app_uuid}</UUID></App></root>"#
        );
        let app = artemis_host::parse_app_list(&list).unwrap().remove(0);
        let mut replies = vec![
            ("http://pc:47989/serverinfo", running.clone()),
            ("https://pc:47984/serverinfo", running.clone()),
        ];
        // Reused ID, unchanged title, and two different known UUIDs. Refuse
        // locally before even requesting another catalog, let alone /cancel.
        if allowed {
            replies.extend([
                ("https://pc:47984/applist", list),
                ("https://pc:47984/serverinfo", running),
                (
                    "https://pc:47984/cancel",
                    r#"<root status_code="200"><cancel>1</cancel></root>"#.into(),
                ),
            ]);
        }
        let mut host = endpoint.connect(Fixture::new(replies)).unwrap();
        assert_eq!(host.cancel_on_exit(&app).is_ok(), allowed);
        assert_eq!(host.info().current_game, if allowed { 0 } else { 7 });
    }
}

#[test]
fn exit_quit_checks_the_lease_on_every_bounded_pinned_request() {
    use artemis_client::control::Relay;
    use artemis_host::{App, Route};
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };
    struct Tunnel {
        checks: AtomicUsize,
        live_requests: usize,
    }
    impl Relay for Tunnel {
        fn map_tcp(&self, _: u16, _: u16) -> Result<()> {
            assert_eq!(self.checks.load(Ordering::Relaxed), 0, "remapped at exit");
            Ok(())
        }
        fn has_stream_tcp(&self, local: u16, remote: u16) -> bool {
            assert_eq!((local, remote), (47984, 50000));
            self.checks.fetch_add(1, Ordering::Relaxed) < self.live_requests
        }
    }
    struct Timed {
        replies: Fixture,
        relay: Arc<Tunnel>,
        cancel_on_info: bool,
    }
    impl Transport for Timed {
        fn send(&self, url: &str, request: &Request) -> Result<Vec<u8>> {
            let step = self.relay.checks.load(Ordering::Relaxed);
            if step > 0 {
                assert!(step <= self.relay.live_requests);
                assert!(request.https && request.body.is_none());
                assert!((1..=2000 / 3).contains(&request.timeout_ms));
                if self.cancel_on_info && step == 2 {
                    return Err(artemis_transport::Error::Cancelled.into());
                }
                if step == 3 {
                    assert_eq!(request.path, Request::cancel(Route::NetBird).path);
                }
            }
            self.replies.send(url, request)
        }
    }
    let running = INFO
        .replace("47984", "50000")
        .replace("0</currentgame>", "7</currentgame>")
        .replace("</root>", "<currentgameuuid>app</currentgameuuid></root>");
    let selected = App {
        id: 7,
        name: "Selected".into(),
        uuid: "app".into(),
        server_order: 5,
    };
    let list = r#"<root status_code="200"><App><ID>7</ID><AppTitle>Selected</AppTitle><UUID>app</UUID></App></root>"#;
    for (live_requests, cancel_on_info, accepted) in [
        (1, false, false),
        (2, false, false),
        (3, true, false),
        (3, false, false),
        (3, false, true),
    ] {
        let relay = Arc::new(Tunnel {
            checks: AtomicUsize::new(0),
            live_requests,
        });
        let endpoint =
            Endpoint::tunneled("pc:50005".parse().unwrap(), Route::NetBird, relay.clone()).unwrap();
        let replies = Fixture::new(vec![
            ("http://127.0.0.1:47989/serverinfo", running.clone()),
            ("https://127.0.0.1:47984/serverinfo", running.clone()),
            ("https://127.0.0.1:47984/applist", list.into()),
            ("https://127.0.0.1:47984/serverinfo", running.clone()),
            (
                "https://127.0.0.1:47984/cancel",
                format!(
                    r#"<root status_code="200"><cancel>{}</cancel></root>"#,
                    u8::from(accepted)
                ),
            ),
        ]);
        let mut host = endpoint
            .connect(Timed {
                replies,
                relay: relay.clone(),
                cancel_on_info,
            })
            .unwrap();
        assert_eq!(host.cancel_on_exit(&selected).is_ok(), accepted);
        assert_eq!(
            relay.checks.load(Ordering::Relaxed),
            if cancel_on_info {
                2
            } else {
                (live_requests + 1).min(3)
            }
        );
        assert_eq!(host.info().current_game, if accepted { 0 } else { 7 });
        assert_eq!(
            host.info().current_game_uuid,
            if accepted { "" } else { "app" }
        );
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
        format!("{app}{}", app.replace(">7<", ">8<")),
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

#[test]
fn connection_test_runs_latency_and_paired_bandwidth_probe_only_when_advertised() {
    use artemis_client::control::ConnectionTestProgress;
    use artemis_client::pair::Cancellation;
    use artemis_host::connection_test::{BandwidthOutcome, LATENCY_PROBES};
    use artemis_transport::DownloadMeasurement;
    use std::cell::Cell;
    use std::sync::Arc;
    use std::time::Duration;

    struct ProbeBackend {
        https_info: String,
        http_info: String,
        http_calls: Cell<u32>,
        fail_probe: Option<u32>,
        download: Result<DownloadMeasurement>,
        download_calls: Cell<u32>,
    }

    impl Transport for ProbeBackend {
        fn send(&self, url: &str, request: &Request) -> Result<Vec<u8>> {
            assert!(request.path.starts_with("/serverinfo?"));
            if request.https {
                assert!(url.starts_with("https://pc:47984/serverinfo?"));
                Ok(self.https_info.as_bytes().to_vec())
            } else {
                let n = self.http_calls.get() + 1;
                self.http_calls.set(n);
                if self.fail_probe == Some(n) {
                    return Err(artemis_transport::Error::Timeout.into());
                }
                Ok(self.http_info.as_bytes().to_vec())
            }
        }

        fn measure_download(
            &self,
            url: &str,
            request: &Request,
            required_content_type: Option<&str>,
            cancel: &Cancellation,
        ) -> Result<DownloadMeasurement> {
            if cancel.cancelled() {
                return Err(artemis_transport::Error::Cancelled.into());
            }
            self.download_calls.set(self.download_calls.get() + 1);
            assert!(request.https);
            assert_eq!(url, "https://pc:47984/bandwidth-probe?bytes=4194304");
            assert_eq!(required_content_type, Some("application/octet-stream"));
            match &self.download {
                Ok(m) => Ok(*m),
                Err(_) => Err(artemis_transport::Error::Status(429).into()),
            }
        }
    }

    // 1. Supported Rubylight host: 10 latency probes (1 failure) + 25 Mbps download -> 20 Mbps recommendation for 40 Mbps profile.
    let rubylight_info = INFO.replace(
        "</root>",
        "<BandwidthProbeVersion>1</BandwidthProbeVersion></root>",
    );
    let backend = ProbeBackend {
        https_info: rubylight_info.clone(),
        http_info: INFO.to_owned(),
        http_calls: Cell::new(0),
        fail_probe: Some(4), // 1st call is connect's HTTP probe, 4th is latency probe #3.
        download: Ok(DownloadMeasurement {
            bytes: 4 * 1024 * 1024,
            // 4 MiB in ~1.342 s ≈ 25.0 Mbps -> 80% = 20.0 Mbps
            elapsed: Duration::from_micros(1_342_177),
        }),
        download_calls: Cell::new(0),
    };
    let host = Endpoint::direct("pc".parse().unwrap())
        .connect(backend)
        .unwrap();
    let progress = Arc::new(ConnectionTestProgress::new());
    let result = host
        .run_connection_test(40_000, &Cancellation::default(), Some(&progress))
        .unwrap();
    assert_eq!(result.latency.sent, LATENCY_PROBES);
    assert_eq!(result.latency.failed, 1);
    assert_eq!(result.latency.succeeded, LATENCY_PROBES - 1);
    assert!(result.latency.avg_ms.is_some());
    assert!(result.latency.jitter_ms.is_some());
    match result.bandwidth {
        BandwidthOutcome::Measured {
            mbps, short_sample, ..
        } => {
            assert!((mbps - 25.0).abs() < 0.2, "mbps={mbps}");
            assert!(!short_sample);
        }
        other => panic!("unexpected bandwidth outcome: {other:?}"),
    }
    let rec = result.recommendation.expect("recommendation expected");
    assert_eq!(rec.configured_kbps, 40_000);
    assert!((rec.suggested_kbps as i32 - 20_000).abs() <= 100);
    assert!(rec.is_lower());

    // 2. Spoofed plaintext BandwidthProbeVersion without authenticated capability must NOT call /bandwidth-probe.
    let backend = ProbeBackend {
        https_info: INFO.to_owned(),
        http_info: rubylight_info,
        http_calls: Cell::new(0),
        fail_probe: None,
        download: Ok(DownloadMeasurement {
            bytes: 4 * 1024 * 1024,
            elapsed: Duration::from_secs(1),
        }),
        download_calls: Cell::new(0),
    };
    let host = Endpoint::direct("pc".parse().unwrap())
        .connect(backend)
        .unwrap();
    let result = host
        .run_connection_test(40_000, &Cancellation::default(), None)
        .unwrap();
    assert_eq!(result.bandwidth, BandwidthOutcome::Unsupported);
    assert!(result.recommendation.is_none());

    // 3. Rate-limited host (HTTP 429) surfaces RateLimited with no recommendation.
    let rubylight_info = INFO.replace(
        "</root>",
        "<BandwidthProbeVersion>1</BandwidthProbeVersion></root>",
    );
    let backend = ProbeBackend {
        https_info: rubylight_info,
        http_info: INFO.to_owned(),
        http_calls: Cell::new(0),
        fail_probe: None,
        download: Err("rate limited".into()),
        download_calls: Cell::new(0),
    };
    let host = Endpoint::direct("pc".parse().unwrap())
        .connect(backend)
        .unwrap();
    let result = host
        .run_connection_test(40_000, &Cancellation::default(), None)
        .unwrap();
    assert_eq!(result.bandwidth, BandwidthOutcome::RateLimited);
    assert!(result.recommendation.is_none());

    // 4. Short sample withholds recommendation conservatively.
    let rubylight_info = INFO.replace(
        "</root>",
        "<BandwidthProbeVersion>1</BandwidthProbeVersion></root>",
    );
    let backend = ProbeBackend {
        https_info: rubylight_info,
        http_info: INFO.to_owned(),
        http_calls: Cell::new(0),
        fail_probe: None,
        download: Ok(DownloadMeasurement {
            bytes: 16 * 1024,
            elapsed: Duration::from_millis(50),
        }),
        download_calls: Cell::new(0),
    };
    let host = Endpoint::direct("pc".parse().unwrap())
        .connect(backend)
        .unwrap();
    let result = host
        .run_connection_test(40_000, &Cancellation::default(), None)
        .unwrap();
    assert!(matches!(
        result.bandwidth,
        BandwidthOutcome::Measured {
            short_sample: true,
            ..
        }
    ));
    assert!(result.recommendation.is_none());

    // 5. Pre-cancelled token aborts before issuing probes.
    let token = Cancellation::default();
    token.cancel();
    assert!(host.run_connection_test(40_000, &token, None).is_err());
}
