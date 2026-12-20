//! Synthetic SDKs only. The only real socket is an ephemeral IPv4 loopback pair.
use artemis_remote::{adapters::*, config::Secret, ports::*, ProviderId::*, *};
use std::{
    io::{Read, Write},
    net::{Ipv4Addr, TcpListener, TcpStream},
    path::PathBuf,
    sync::{
        atomic::{AtomicUsize, Ordering},
        mpsc, Arc, Mutex,
    },
    time::{Duration, Instant},
};

const HOST: &str = "192.0.2.5";
const LOCAL: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 2);
const PEER: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 5);

#[derive(Default)]
struct State {
    events: Vec<String>,
    fail: &'static str,
    offline: bool,
    recycled: bool,
    recycle_on_map: bool,
    recycle_on_tcp: bool,
    listener: Option<TcpListener>,
    block_poll: Option<(mpsc::Sender<()>, mpsc::Receiver<()>)>,
}

#[derive(Clone, Default)]
struct Fake {
    state: Arc<Mutex<State>>,
    polls: Arc<AtomicUsize>,
}

impl Fake {
    fn event(&self, s: impl Into<String>) {
        self.state.lock().unwrap().events.push(s.into())
    }
    fn events(&self) -> Vec<String> {
        self.state.lock().unwrap().events.clone()
    }
    fn fails(&self, s: &str) -> bool {
        self.state.lock().unwrap().fail == s
    }
    fn fail(&self, s: &'static str) {
        self.state.lock().unwrap().fail = s;
    }
    fn wg(&self, owner: SdkOwner) -> Manager {
        Manager::new(vec![Box::new(WireGuardProvider::new(
            owner,
            self.clone(),
            wg_settings,
        ))])
        .unwrap()
    }
    fn nb(&self, owner: SdkOwner) -> Manager {
        Manager::new(vec![Box::new(NetBirdProvider::new(
            owner,
            self.clone(),
            nb_settings,
        ))])
        .unwrap()
    }
}

fn wg_settings() -> Option<WireGuardSettings> {
    Some(WireGuardSettings {
        working_dir: "tests/fixtures".into(),
        config_path: PathBuf::new(),
    })
}
fn nb_settings() -> Option<NetBirdSettings> {
    Some(NetBirdSettings {
        server: "https://vpn.example.test".into(),
        setup_key: Secret::new("fixture".into()),
    })
}

struct Tunnel(Fake);
impl WireGuardSdk for Fake {
    type Tunnel = Tunnel;
    fn real_backend(&self) -> bool {
        !self.fails("stub")
    }
    fn create(&mut self, config: &str) -> Option<Tunnel> {
        assert!(config.contains("vpn.example.test:51820"));
        self.event("create");
        (!self.fails("create")).then(|| Tunnel(self.clone()))
    }
}
impl WireGuardTunnel for Tunnel {
    fn start(&mut self) -> bool {
        self.0.event("start");
        !self.0.fails("start")
    }
    fn address(&self) -> Option<Ipv4Addr> {
        Some(LOCAL)
    }
    fn can_route(&self, host: Ipv4Addr) -> bool {
        host == PEER && !self.0.fails("authorize")
    }
    fn activate(&mut self, key: &str) -> bool {
        self.0.event(format!("open {key}"));
        !self.0.fails("open")
    }
    fn prepare(&mut self, key: &str) -> bool {
        self.0.event(format!("prepare {key}"));
        !self.0.fails("prepare")
    }
    fn add_port(&mut self, key: &str, port: u16, protocol: Protocol) -> bool {
        self.0.event(format!("port {key} {port} {protocol:?}"));
        !self.0.fails("port")
    }
    fn deactivate(&mut self, key: &str) {
        self.0.event(format!("close {key}"));
        self.0.state.lock().unwrap().listener = None;
    }
}
impl Drop for Tunnel {
    fn drop(&mut self) {
        self.0.event("destroy");
        self.0.state.lock().unwrap().listener = None;
    }
}

#[test]
fn exit_checks_wireguard_allowed_ips_without_starting_relays() {
    let sdk = Fake::default();
    let manager = sdk.wg(SdkOwner::default());
    let lan = Some("10.0.0.1".parse().unwrap());
    assert!(manager.allows_direct_exit(None));
    assert!(!manager.allows_direct_exit(lan));
    assert_eq!(manager.select(WireGuard, |_| {}), TunnelStatus::Running);
    assert!(!manager.allows_direct_exit(None));
    assert!(manager.allows_direct_exit(lan));
    for host in [HOST, "::ffff:192.0.2.5", "198.51.100.7"] {
        assert!(!manager.allows_direct_exit(Some(host.parse().unwrap())));
    }
    assert_eq!(sdk.events(), ["create", "start"]);
}

#[test]
fn netbird_exit_rejects_a_busy_pump_or_stale_peer_table() {
    let sdk = Fake::default();
    sdk.fail("one");
    let manager = sdk.nb(SdkOwner::default());
    assert_eq!(manager.select(NetBird, |_| {}), TunnelStatus::Running);
    let lan = Some("10.0.0.1".parse().unwrap());
    let timeout = Duration::from_secs(5);
    let deadline = Instant::now() + timeout;
    while !manager.allows_direct_exit(lan) {
        assert!(Instant::now() < deadline);
        std::thread::yield_now();
    }
    assert!(!manager.allows_direct_exit(Some(PEER.into())));
    let (signal, started) = mpsc::channel();
    let (release, wait) = mpsc::channel();
    sdk.state.lock().unwrap().block_poll = Some((signal, wait));
    started.recv_timeout(timeout).unwrap();
    assert!(!manager.allows_direct_exit(lan));
    release.send(()).unwrap();
    sdk.state.lock().unwrap().recycled = true;
    assert!(!manager.routes_authoritative());
    assert!(!manager.allows_direct_exit(lan));
    assert_eq!(sdk.events(), ["login"]);
}

#[test]
fn direct_traffic_needs_a_current_complete_peer_table() {
    let fake = Fake::default();
    fake.fail("empty");
    let manager = fake.nb(SdkOwner::default());
    manager.select(NetBird, |_| {});
    let lan = "10.0.0.1";
    let blocked = || {
        assert!(!manager.routes_authoritative());
        assert!(manager.acquire(lan).is_err());
        assert!(manager.owns_ip(lan.parse().unwrap()).is_err());
        assert!(!manager.has_route());
    };
    blocked();
    for mode in ["partial", "truncated"] {
        fake.fail(mode);
        manager.refresh_peers();
        blocked();
    }
    fake.fail("one");
    manager.refresh_peers();
    assert!(manager.routes_authoritative());
    assert!(manager.acquire(lan).unwrap().is_none());
    fake.state.lock().unwrap().recycled = true;
    blocked();
    manager.refresh_peers();
    assert!(manager.routes_authoritative());
    manager.link_changed(false);
    blocked();
    manager.refresh_peers();
    manager.link_changed(true);
    blocked();
    manager.refresh_peers();
    assert!(manager.routes_authoritative());
    assert!(manager.acquire(lan).unwrap().is_none());
}

struct Session(Fake);
impl NetBirdSdk for Fake {
    type Session = Session;
    fn available(&self) -> bool {
        !self.fails("stub")
    }
    fn login(&mut self, server: &str, key: &str) -> Option<Session> {
        assert_eq!(server, "https://vpn.example.test");
        assert!(key == "fixture");
        self.event("login");
        (!self.fails("login")).then(|| Session(self.clone()))
    }
}
impl NetBirdSession for Session {
    const NONBLOCKING_PEER_READS: bool = true;

    fn poll(&mut self) {
        let block = self.0.state.lock().unwrap().block_poll.take();
        if let Some((entered, release)) = block {
            let _ = entered.send(());
            let _ = release.recv_timeout(Duration::from_secs(15));
        }
        self.0.polls.fetch_add(1, Ordering::Relaxed);
    }
    fn link_changed(&mut self, online: bool) {
        self.0.state.lock().unwrap().offline = !online
    }
    fn ready(&self) -> bool {
        self.0.state.try_lock().is_ok_and(|s| !s.offline)
    }
    fn address(&self) -> Option<Ipv4Addr> {
        Some(LOCAL)
    }
    fn peer_count(&self) -> usize {
        let Ok(state) = self.0.state.try_lock() else {
            return 0;
        };
        match state.fail {
            "one" => 1,
            "empty" => 0,
            "partial" => 2,
            _ => usize::MAX,
        }
    }
    fn peer(&self, i: usize) -> Option<(Ipv4Addr, String, String)> {
        assert!(i < 256);
        match i {
            0 => Some((
                PEER,
                if self.0.state.try_lock().ok()?.recycled {
                    "new"
                } else {
                    "pc"
                }
                .into(),
                String::new(),
            )),
            1 => Some((LOCAL, String::new(), "unverified".into())),
            _ => None,
        }
    }
    fn start_tcp(&mut self, ip: Ipv4Addr, base: u16) -> bool {
        assert_eq!(ip, PEER);
        self.0.event(format!("tcp {base}"));
        let mut state = self.0.state.lock().unwrap();
        if state.recycle_on_tcp {
            state.recycled = true
        }
        state.fail != "tcp"
    }
    fn start_udp(&mut self, ip: Ipv4Addr) -> bool {
        assert_eq!(ip, PEER);
        self.0.event("udp");
        !self.0.fails("udp")
    }
    fn map_port(&mut self, local: u16, remote: u16) {
        self.0.event(format!("map {local} {remote}"));
        let mut state = self.0.state.lock().unwrap();
        if state.recycle_on_map {
            state.recycled = true;
        }
    }
    fn stop_udp(&mut self) {
        self.0.event("stop udp")
    }
    fn stop_tcp(&mut self) {
        self.0.event("stop tcp")
    }
}
impl Drop for Session {
    fn drop(&mut self) {
        self.0.event("shutdown")
    }
}

#[test]
fn stalled_poll_is_visible_without_the_sdk_lock_and_shutdown_retains_ownership() {
    let sdk = Fake::default();
    sdk.fail("one");
    let owner = SdkOwner::default();
    let manager = sdk.nb(owner.clone());
    assert_eq!(manager.select(NetBird, |_| {}), TunnelStatus::Running);
    let lease = manager.acquire_peer(NetBird, "pc", HOST).unwrap();
    lease.prepare_for_streaming().unwrap();
    let (entered, started) = mpsc::channel();
    let (release, blocked) = mpsc::channel();
    sdk.state.lock().unwrap().block_poll = Some((entered, blocked));
    started.recv_timeout(Duration::from_secs(3)).unwrap();
    let completed = sdk.polls.load(Ordering::Relaxed);
    assert_eq!(manager.take_netbird_pump_report(), None);
    let deadline = Instant::now() + Duration::from_secs(8);
    let report = loop {
        if let Some(report) = manager.take_netbird_pump_report() {
            break report;
        }
        assert!(
            Instant::now() < deadline,
            "blocked SDK hid watchdog progress"
        );
        std::thread::sleep(Duration::from_millis(10));
    };
    assert_eq!(report.polls, completed as u64);
    assert!(report.warning() && report.max_gap_ms >= 5000);
    assert_eq!(report.sample, None);
    assert_eq!(manager.take_netbird_pump_report(), None);

    let stopping = manager.clone();
    let stop = std::thread::spawn(move || stopping.disconnect(|_| {}));
    let deadline = Instant::now() + Duration::from_secs(3);
    while manager.active_provider().is_some() {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(!stop.is_finished());
    assert!(matches!(
        sdk.nb(owner).select(NetBird, |_| {}),
        TunnelStatus::Error(_)
    ));
    assert!(!sdk.events().iter().any(|e| e == "shutdown"));
    release.send(()).unwrap();
    stop.join().unwrap();
    assert!(sdk
        .events()
        .ends_with(&["stop udp".into(), "stop tcp".into(), "shutdown".into()]));
    assert_eq!(manager.take_netbird_pump_report(), None);
    assert_eq!(manager.select(NetBird, |_| {}), TunnelStatus::Running);
    drop(lease);
    assert_eq!(manager.take_netbird_pump_report(), None);
    manager.disconnect(|_| {});
    assert_eq!(sdk.events().iter().filter(|e| *e == "shutdown").count(), 2);
}

#[test]
fn stream_guard_uses_the_prepared_wireguard_lease_and_never_passes_through_wan() {
    let sdk = Fake::default();
    let manager = sdk.wg(SdkOwner::default());
    assert_eq!(manager.select(WireGuard, |_| {}), TunnelStatus::Running);
    let key = format!("{HOST}:51000");
    let lease = Arc::new(manager.acquire(&key).unwrap().unwrap());
    assert!(StreamPorts::tunnel(lease.clone()).is_err());
    lease.prepare_for_streaming().unwrap();
    let owner = StreamPorts::tunnel(lease).unwrap();
    assert!(StreamPorts::direct(HOST).is_err());
    assert!(StreamPorts::resolve(HOST, 47998, 53210).is_err());
    assert!(!sdk.events().iter().any(|e| e.starts_with("port ")));
    assert_eq!(StreamPorts::resolve(LOOPBACK, 47998, 53210), Ok(53210));
    assert!(sdk.events().contains(&format!("port {key} 53210 Udp")));
    // An SDK refusal cannot send traffic to the negotiated WAN port.
    sdk.fail("port");
    assert!(StreamPorts::resolve(LOOPBACK, 48000, 53211).is_err());
    sdk.fail("");
    assert!(
        std::thread::spawn(|| StreamPorts::resolve(LOOPBACK, 47999, 53212))
            .join()
            .unwrap()
            .is_err()
    );
    manager.disconnect(|_| {});
    manager.select(WireGuard, |_| {});
    let replacement = manager.acquire(&key).unwrap().unwrap();
    replacement.prepare_for_streaming().unwrap();
    assert_eq!(
        StreamPorts::resolve(LOOPBACK, 47999, 53212),
        Err(RouteError::Stale)
    );
    drop(owner);
    assert!(replacement.is_active());
    assert!(StreamPorts::resolve(LOOPBACK, 47998, 53210).is_err());
    let retry = StreamPorts::tunnel(Arc::new(replacement)).unwrap();
    assert_eq!(StreamPorts::resolve(LOOPBACK, 47999, 53212), Ok(53212));
    drop(retry);
    assert!(!manager.has_route());
}

#[test]
fn stream_guard_keeps_netbird_listeners_fixed_and_direct_sessions_isolated() {
    let sdk = Fake::default();
    let manager = sdk.nb(SdkOwner::default());
    assert_eq!(manager.select(NetBird, |_| {}), TunnelStatus::Running);
    let lease = manager
        .acquire_peer(NetBird, "pc", &format!("{HOST}:51000"))
        .unwrap();
    lease.prepare_for_streaming().unwrap();
    {
        let _direct = StreamPorts::direct("pc.local").unwrap();
        assert_eq!(StreamPorts::resolve("pc.local", 48000, 52000), Ok(52000));
        assert_eq!(StreamPorts::resolve("pc.local", 48000, 0), Ok(48000));
        assert!(StreamPorts::resolve(LOOPBACK, 48000, 52000).is_err());
        assert!(!sdk.events().contains(&"map 48000 52000".to_owned()));
    }
    let _owner = StreamPorts::tunnel(Arc::new(lease)).unwrap();
    assert_eq!(StreamPorts::resolve(LOOPBACK, 48000, 52000), Ok(48000));
    assert!(sdk.events().contains(&"map 48000 52000".to_owned()));
    assert_eq!(StreamPorts::resolve(LOOPBACK, 48000, 0), Ok(48000));
    assert!(sdk.events().contains(&"map 48000 51011".to_owned()));
    sdk.state.lock().unwrap().recycle_on_map = true;
    assert_eq!(
        StreamPorts::resolve(LOOPBACK, 47999, 53212),
        Err(RouteError::WrongPeer)
    );
    assert!(sdk.events().contains(&"map 47999 53212".to_owned()));
    assert!(!manager.has_route());
}

#[test]
fn wireguard_custom_port_loopback_and_session_callbacks() {
    let fake = Fake::default();
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    fake.state.lock().unwrap().listener = Some(listener);
    let m = fake.wg(SdkOwner::default());
    assert_eq!(m.select(WireGuard, |_| {}), TunnelStatus::Running);
    assert!(m.ready() && m.peers().is_empty());
    assert_eq!(m.local_address(), Some(LOCAL));
    let key = target_key(HOST, Some(port));
    let route = m.acquire(&format!("{HOST}:{port}")).unwrap().unwrap();
    let id = format!("wireguard:{}=", "B".repeat(43));
    assert_eq!(route.target().peer_id, id);
    let mut client = TcpStream::connect(route.connect_address().unwrap()).unwrap();
    client.write_all(b"fixture").unwrap();
    let (mut server, addr) = fake
        .state
        .lock()
        .unwrap()
        .listener
        .as_ref()
        .unwrap()
        .accept()
        .unwrap();
    assert!(addr.ip().is_loopback());
    server
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let mut data = [0; 7];
    server.read_exact(&mut data).unwrap();
    assert_eq!(&data, b"fixture");
    route.prepare_for_streaming().unwrap();
    route.prepare_for_streaming().unwrap();
    assert_eq!(
        route.proxy_udp_port(HOST, 47998, 52000),
        Err(RouteError::InvalidTarget)
    );
    assert_eq!(route.proxy_udp_port(LOOPBACK, 47998, 52000), Ok(52000));
    drop(route);
    m.disconnect(|_| {});
    assert_eq!(
        fake.events(),
        [
            "create".into(),
            "start".into(),
            format!("open {key}"),
            format!("prepare {key}"),
            format!("port {key} 52000 Udp"),
            format!("close {key}"),
            "destroy".into()
        ]
    );
    assert!(fake.state.lock().unwrap().listener.is_none());
    assert_eq!(m.local_address(), None);
}

#[test]
fn gates_and_settings_reloads_precede_sdk_calls() {
    let fake = Fake::default();
    let owner = SdkOwner::default();
    fake.fail("stub");
    assert_eq!(
        fake.wg(owner.clone()).select(WireGuard, |_| {}),
        TunnelStatus::Unavailable
    );
    assert_eq!(
        fake.nb(owner.clone()).select(NetBird, |_| {}),
        TunnelStatus::Unavailable
    );
    fake.fail("");
    let path = Arc::new(Mutex::new(PathBuf::from("tests/fixtures/chosen.conf")));
    let selected = path.clone();
    let wg = WireGuardProvider::new(owner.clone(), fake.clone(), move || {
        Some(WireGuardSettings {
            working_dir: "missing".into(),
            config_path: selected.lock().unwrap().clone(),
        })
    });
    let nb = NetBirdProvider::new(owner.clone(), fake.clone(), || None);
    let m = Manager::new(vec![Box::new(wg), Box::new(nb)]).unwrap();
    assert!(matches!(
        m.select(WireGuard, |_| {}),
        TunnelStatus::Error(_)
    ));
    assert!(matches!(m.select(NetBird, |_| {}), TunnelStatus::Error(_)));
    let mut invalid = NetBirdProvider::new(owner, fake.clone(), || {
        Some(NetBirdSettings {
            server: "vpn.example.test".into(),
            setup_key: Secret::new(String::new()),
        })
    });
    assert!(invalid.start().is_err());
    assert!(fake.events().is_empty());
    *path.lock().unwrap() = "tests/fixtures/wg0.conf".into();
    assert_eq!(m.select(WireGuard, |_| {}), TunnelStatus::Running);
    *path.lock().unwrap() = "tests/fixtures/missing.conf".into();
    assert!(matches!(
        m.select(WireGuard, |_| {}),
        TunnelStatus::Error(_)
    ));
    assert_eq!(fake.events(), ["create", "start", "destroy"]);
}

#[test]
fn failed_starts_release_ownership_and_losing_managers_never_shutdown_the_winner() {
    let fake = Fake::default();
    let owner = SdkOwner::default();
    let wg = fake.wg(owner.clone());
    let first = fake.nb(owner.clone());
    let second = fake.nb(owner);
    for failure in ["create", "start"] {
        fake.fail(failure);
        assert!(matches!(
            wg.select(WireGuard, |_| {}),
            TunnelStatus::Error(_)
        ));
    }
    fake.fail("login");
    assert!(matches!(
        first.select(NetBird, |_| {}),
        TunnelStatus::Error(_)
    ));
    fake.fail("");
    assert_eq!(first.select(NetBird, |_| {}), TunnelStatus::Running);
    assert!(matches!(
        second.select(NetBird, |_| {}),
        TunnelStatus::Error(_)
    ));
    assert!(matches!(
        wg.select(WireGuard, |_| {}),
        TunnelStatus::Error(_)
    ));
    drop(second);
    assert!(first.ready());
    assert_eq!(
        fake.events(),
        ["create", "create", "start", "destroy", "login", "login"]
    );
    drop(first);
    assert_eq!(wg.select(WireGuard, |_| {}), TunnelStatus::Running);
    drop(wg);
    assert!(fake.events().ends_with(&[
        "shutdown".into(),
        "create".into(),
        "start".into(),
        "destroy".into()
    ]));
}

#[test]
fn wireguard_partial_udp_failure_retires_all_leases_before_retry() {
    let fake = Fake::default();
    let m = fake.wg(SdkOwner::default());
    m.select(WireGuard, |_| {});
    let first = m.acquire(HOST).unwrap().unwrap();
    let shared = m.acquire(HOST).unwrap().unwrap();
    fake.fail("prepare");
    assert!(matches!(
        first.prepare_for_streaming(),
        Err(RouteError::Refused(_))
    ));
    assert!(!first.is_active() && !shared.is_active());
    assert_eq!(fake.events().last().unwrap(), "close 192.0.2.5");
    fake.fail("");
    let next = m.acquire(HOST).unwrap().unwrap();
    drop((first, shared));
    next.prepare_for_streaming().unwrap();
}

#[test]
fn wireguard_failed_activation_and_authorization_revoke_routes() {
    let fake = Fake::default();
    let m = fake.wg(SdkOwner::default());
    m.select(WireGuard, |_| {});
    assert!(matches!(
        m.acquire("192.0.2.6"),
        Err(RouteError::Refused(_))
    ));
    fake.fail("open");
    assert!(matches!(m.acquire(HOST), Err(RouteError::Refused(_))));
    assert!(!m.has_route());
    fake.fail("");
    let lease = m.acquire(HOST).unwrap().unwrap();
    fake.fail("authorize");
    assert_eq!(lease.connect_address(), Err(RouteError::WrongPeer));
    assert!(!lease.is_active());
    drop(lease);
    drop(m);
    assert_eq!(
        fake.events(),
        [
            "create",
            "start",
            "open 192.0.2.5",
            "close 192.0.2.5",
            "open 192.0.2.5",
            "close 192.0.2.5",
            "destroy"
        ]
    );
}

#[test]
fn existing_control_mapping_survives_netbird_udp_failure_only_while_bound() {
    let fake = Fake::default();
    fake.fail("one");
    let m = fake.nb(SdkOwner::default());
    assert_eq!(m.select(NetBird, |_| {}), TunnelStatus::Running);
    let route = m.acquire_peer(NetBird, "pc", "192.0.2.5:48989").unwrap();
    assert_eq!(route.ensure_port(Protocol::Tcp, HTTPS, 51984), Ok(HTTPS));
    fake.fail("udp");
    assert!(route.prepare_for_streaming().is_err());
    fake.fail("one");
    let deadline = Instant::now() + Duration::from_secs(3);
    while !route.has_stream_tcp(HTTPS, 51984) {
        assert!(Instant::now() < deadline);
        std::thread::yield_now();
    }
    assert!(route.proxy_udp_port(LOOPBACK, 47998, 52000).is_err());
    m.disconnect(|_| {});
    assert!(!route.has_stream_tcp(HTTPS, 51984));
}

#[test]
fn netbird_pump_fixed_listeners_relaunch_and_shutdown_order() {
    let fake = Fake::default();
    let m = fake.nb(SdkOwner::default());
    assert_eq!(m.select(NetBird, |_| {}), TunnelStatus::Running);
    assert_eq!(m.local_address(), Some(LOCAL));
    assert_eq!(m.peers().len(), 1);
    assert_eq!(m.peers()[0].name, HOST);
    let route = m.acquire_peer(NetBird, "pc", "192.0.2.5:48989").unwrap();
    assert_eq!(route.connect_address(), Ok(LOOPBACK));
    assert_eq!(route.ensure_port(Protocol::Tcp, HTTPS, 51984), Ok(HTTPS));
    assert!(!route.has_stream_tcp(HTTPS, 51984));
    route.prepare_for_streaming().unwrap();
    // The default SDK fixture reports a truncated table. A cached listener
    // is insufficient until the SDK confirms the complete peer snapshot.
    assert!(!route.has_stream_tcp(HTTPS, 51984));
    fake.fail("one");
    let deadline = Instant::now() + Duration::from_secs(3);
    while !route.has_stream_tcp(HTTPS, 51984) {
        assert!(Instant::now() < deadline);
        std::thread::yield_now();
    }
    assert!(!route.has_stream_tcp(HTTPS, 51985));
    assert!(!route.has_stream_tcp(51984, 51984));
    assert_eq!(route.proxy_udp_port(LOOPBACK, 47998, 52000), Ok(47998));
    route.prepare_for_streaming().unwrap();
    let deadline = Instant::now() + Duration::from_secs(3);
    while fake.polls.load(Ordering::Relaxed) == 0 && Instant::now() < deadline {
        std::thread::yield_now()
    }
    assert!(fake.polls.load(Ordering::Relaxed) > 0);
    fake.state.lock().unwrap().recycled = true;
    assert!(!route.has_stream_tcp(HTTPS, 51984));
    m.disconnect(|_| {});
    drop(route);
    assert_eq!(
        fake.events(),
        [
            "login",
            "tcp 48989",
            "map 47984 51984",
            "udp",
            "map 47998 52000",
            "stop udp",
            "udp",
            "stop udp",
            "stop tcp",
            "shutdown"
        ]
    );
    assert!(m.peers().is_empty());
}

#[test]
fn failed_netbird_restart_revokes_udp_readiness_for_shared_leases() {
    let sdk = Fake::default();
    let manager = sdk.nb(SdkOwner::default());
    manager.select(NetBird, |_| {});
    let lease = Arc::new(manager.acquire_peer(NetBird, "pc", HOST).unwrap());
    let shared = manager.acquire_peer(NetBird, "pc", HOST).unwrap();
    lease.prepare_for_streaming().unwrap();
    let owner = StreamPorts::tunnel(lease.clone()).unwrap();
    sdk.fail("udp");
    assert!(shared.prepare_for_streaming().is_err());
    assert!(StreamPorts::resolve(LOOPBACK, 47998, 53210).is_err());
    assert!(!sdk.events().iter().any(|e| e.starts_with("map ")));
    drop(owner);
    assert!(StreamPorts::tunnel(lease.clone()).is_err());
    sdk.fail("");
    shared.prepare_for_streaming().unwrap();
    let _retry = StreamPorts::tunnel(lease).unwrap();
    assert_eq!(StreamPorts::resolve(LOOPBACK, 47998, 53210), Ok(47998));
}

#[test]
fn netbird_rolls_back_tcp_and_partial_udp_then_allows_retry() {
    let fake = Fake::default();
    let m = fake.nb(SdkOwner::default());
    m.select(NetBird, |_| {});
    fake.fail("tcp");
    assert!(m.acquire_peer(NetBird, "pc", HOST).is_err());
    assert!(!m.has_route());
    fake.fail("udp");
    let route = m.acquire_peer(NetBird, "pc", HOST).unwrap();
    assert!(route.prepare_for_streaming().is_err());
    fake.fail("");
    route.prepare_for_streaming().unwrap();
    drop(route);
    drop(m);
    assert_eq!(
        fake.events(),
        [
            "login",
            "tcp 47989",
            "stop udp",
            "stop tcp",
            "tcp 47989",
            "udp",
            "stop udp",
            "udp",
            "stop udp",
            "stop tcp",
            "shutdown"
        ]
    );
}

#[test]
fn netbird_rechecks_authentication_at_open_reuse_refresh_and_link_loss() {
    let fake = Fake::default();
    let m = fake.nb(SdkOwner::default());
    m.select(NetBird, |_| {});
    fake.state.lock().unwrap().recycle_on_tcp = true;
    assert!(m.acquire_peer(NetBird, "pc", HOST).is_err());
    assert!(!m.has_route());
    m.refresh_peers();
    assert_eq!(
        m.acquire_peer(NetBird, "pc", HOST).err(),
        Some(RouteError::WrongPeer)
    );
    let route = m.acquire_peer(NetBird, "new", HOST).unwrap();
    fake.state.lock().unwrap().recycled = false;
    assert_eq!(
        m.acquire_peer(NetBird, "new", HOST).err(),
        Some(RouteError::WrongPeer)
    );
    assert!(!route.is_active());
    m.refresh_peers();
    fake.state.lock().unwrap().recycle_on_tcp = false;
    let route = m.acquire_peer(NetBird, "pc", HOST).unwrap();
    fake.state.lock().unwrap().recycled = true;
    m.refresh_peers();
    assert!(!route.is_active());
    let route = m.acquire_peer(NetBird, "new", HOST).unwrap();
    m.link_changed(false);
    assert!(!m.ready());
    assert_eq!(
        route.proxy_udp_port(LOOPBACK, 47998, 50000),
        Err(RouteError::WrongPeer)
    );
    m.link_changed(true);
    m.refresh_peers();
    assert!(m.ready());
    assert!(!m.has_route());
    assert!(!fake.events().iter().any(|s| s.starts_with("map ")));
}
