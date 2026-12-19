use artemis_client::control::{Endpoint, Result, Transport};
use artemis_host::Request;
use std::cell::RefCell;

const INFO: &str = include_str!("../../host/tests/server.xml");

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
    let mut host=endpoint.connect(Fixture::new(vec![
        ("http://127.0.0.1:47989/serverinfo",info.clone()),
        ("https://127.0.0.1:47984/serverinfo",info),
        ("https://127.0.0.1:47984/launch",r#"<root status_code="200"><gamesession>1</gamesession><sessionUrl0>rtsp://pc:50026/stream</sessionUrl0></root>"#.into()),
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
    assert_eq!(
        *relay.0.lock().unwrap(),
        [
            (47989, 50005),
            (47984, 50000),
            (47984, 50000),
            (48010, 50026),
            (47984, 50000),
            (48010, 50026)
        ]
    );
}
