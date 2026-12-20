use artemis_remote::{ports::*, ProviderId::*, *};
use std::sync::{mpsc, Arc, Barrier, Mutex};
use std::thread;
use std::time::{Duration, Instant};

const HOST: &str = "192.0.2.5";
const CUSTOM: &str = "192.0.2.5:48989";
const TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, PartialEq, Eq)]
enum Event {
    Start,
    Stop,
    Poll,
    Open(String, [Mapping; 3]),
    Stream([Mapping; 6]),
    Add(Mapping),
    Close(String),
}
use Event::*;
type Log = Arc<Mutex<Vec<Event>>>;

struct Fake {
    id: ProviderId,
    log: Log,
    available: bool,
    start_fails: bool,
    refuse: bool,
    exclusive: bool,
    peers: Vec<Peer>,
    gate: Option<(mpsc::Sender<()>, mpsc::Receiver<()>)>,
}

impl Fake {
    fn new(id: ProviderId) -> Self {
        Self {
            id,
            log: Log::default(),
            available: true,
            start_fails: false,
            refuse: false,
            exclusive: true,
            peers: vec![Peer {
                id: "peer-a".into(),
                addresses: vec![HOST.parse().unwrap()],
                online: true,
                subnets: vec!["198.51.100.0/24".into()],
                ..Peer::default()
            }],
            gate: None,
        }
    }
    fn record(&self, event: Event) {
        self.log.lock().unwrap().push(event);
    }
    fn running(self) -> (Manager, Log) {
        let id = self.id;
        let log = self.log.clone();
        let manager = Manager::new(vec![Box::new(self)]).unwrap();
        assert_eq!(manager.select(id, |_| {}), TunnelStatus::Running);
        (manager, log)
    }
}

impl Provider for Fake {
    fn id(&self) -> ProviderId {
        self.id
    }
    fn available(&self) -> bool {
        self.available
    }
    fn start(&mut self) -> Result<(), String> {
        self.record(Start);
        if self.start_fails {
            Err("bad configuration".into())
        } else {
            Ok(())
        }
    }
    fn stop(&mut self) {
        self.record(Stop)
    }
    fn poll(&mut self) {
        self.record(Poll)
    }
    fn routes(&self) -> Routes<'_> {
        match self.id {
            WireGuard => Routes::WireGuard {
                peer_id: &self.peers[0].id,
                allowed_ips: "192.0.2.0/24",
            },
            NetBird => Routes::NetBird(&self.peers),
            Tailscale => Routes::Tailscale(&self.peers),
            Off => unreachable!(),
        }
    }
    fn exclusive(&self) -> bool {
        self.exclusive
    }
    fn activate(&mut self, t: &Target, tcp: [Mapping; 3]) -> Result<(), String> {
        self.record(Open(t.address.clone(), tcp));
        if let Some((started, release)) = self.gate.take() {
            started.send(()).unwrap();
            release.recv_timeout(TIMEOUT).unwrap();
        }
        if self.refuse {
            Err("no relay".into())
        } else {
            Ok(())
        }
    }
    fn prepare(&mut self, _: &Target, udp: [Mapping; 6]) -> Result<(), String> {
        self.record(Stream(udp));
        Ok(())
    }
    fn ensure_port(&mut self, _: &Target, m: Mapping) -> Result<(), String> {
        self.record(Add(m));
        Ok(())
    }
    fn deactivate(&mut self, t: &Target) {
        self.record(Close(t.address.clone()))
    }
}

fn lease(m: &Manager, addr: &str) -> Lease {
    m.acquire(addr).unwrap().expect("expected a tunnel")
}

#[test]
fn explicit_peer_binding_cannot_fall_back_or_redirect_a_recycled_address() {
    for id in [WireGuard, NetBird, Tailscale] {
        let (m, log) = Fake::new(id).running();
        assert_eq!(
            m.acquire_peer(id, "peer-a", "203.0.113.1").err(),
            Some(RouteError::UnknownPeer)
        );
        assert_eq!(
            m.acquire_peer(id, "", HOST).err(),
            Some(RouteError::MissingIdentity)
        );
        assert_eq!(
            m.acquire_peer(id, "peer-a", "192.0.2.5:0").err(),
            Some(RouteError::InvalidTarget)
        );
        let other = if id == NetBird { Tailscale } else { NetBird };
        assert_eq!(
            m.acquire_peer(other, "peer-a", HOST).err(),
            Some(RouteError::WrongProvider)
        );
        assert_eq!(*log.lock().unwrap(), [Start]);
        let active = m.acquire_peer(id, "peer-a", CUSTOM).unwrap();
        assert_eq!(
            m.acquire_peer(id, "old-peer", CUSTOM).err(),
            Some(RouteError::WrongPeer)
        );
        assert!(active.is_active());
        assert_eq!(log.lock().unwrap().len(), 2);
        m.disconnect(|_| {});
        assert_eq!(
            m.acquire_peer(id, "peer-a", HOST).err(),
            Some(RouteError::WrongProvider)
        );
        assert!(m.acquire(HOST).unwrap().is_none());
    }
}

#[test]
fn selected_subnet_router_must_still_own_the_route() {
    let (m, _) = Fake::new(Tailscale).running();
    let ip = "198.51.100.42";
    assert_eq!(
        m.acquire_peer(Tailscale, "old-router", ip).err(),
        Some(RouteError::WrongPeer)
    );
    let route = m.acquire_peer(Tailscale, "peer-a", ip).unwrap();
    assert_eq!(route.target().address, ip);
    assert_eq!(route.target().peer_address.to_string(), HOST);
}

#[test]
fn malformed_targets_never_activate_default_ports() {
    let (m, log) = Fake::new(WireGuard).running();
    for bad in [
        "192.0.2.7:99999",
        "192.0.2.7:0",
        "192.0.2.7:",
        "192.0.2.7:+42",
        "192.0.2.7:1:2",
        "[192.0.2.7]junk",
        "[192.0.2.7]:0",
        "[::1]:65536",
        "[::1]:bad",
        "[::1",
        "[]:42",
        ":80",
    ] {
        assert!(m.acquire(bad).is_err(), "{bad}");
    }
    assert!(m.acquire("[2001:db8::1]:123").unwrap().is_none());
    assert!(m.acquire("2001:db8::1").unwrap().is_none());
    assert_eq!(*log.lock().unwrap(), [Start]);
}

#[test]
fn selection_persists_before_start_and_survives_disconnect_or_failure() {
    let wg = Fake::new(WireGuard);
    let mut nb = Fake::new(NetBird);
    nb.start_fails = true;
    let mut ts = Fake::new(Tailscale);
    ts.available = false;
    let logs = [wg.log.clone(), nb.log.clone(), ts.log.clone()];
    let m = Manager::new(vec![Box::new(wg), Box::new(nb), Box::new(ts)]).unwrap();
    assert_eq!(m.selection(), Selection::default());
    let mut snapshots = vec![];
    m.select(WireGuard, |s| {
        snapshots.push((s, logs[0].lock().unwrap().len()))
    });
    assert_eq!(
        snapshots,
        [
            (
                Selection {
                    provider: WireGuard,
                    wireguard_enabled: false
                },
                0
            ),
            (
                Selection {
                    provider: WireGuard,
                    wireguard_enabled: true
                },
                1
            )
        ]
    );
    m.disconnect(|s| assert_eq!(s, snapshots[0].0));
    assert_eq!(m.selection().provider, WireGuard);
    assert_eq!(m.active_provider(), None);
    assert_eq!(
        m.select(NetBird, |_| {}),
        TunnelStatus::Error("bad configuration".into())
    );
    assert_eq!(m.selection().provider, NetBird);
    assert_eq!(m.active_provider(), None);
    assert_eq!(m.select(Tailscale, |_| {}), TunnelStatus::Unavailable);
    m.poll();
    assert_eq!(*logs[0].lock().unwrap(), [Start, Stop, Poll]);
    assert_eq!(*logs[1].lock().unwrap(), [Start, Poll]);
    assert_eq!(*logs[2].lock().unwrap(), [Poll]);
    assert_eq!(m.select(Off, |_| {}), TunnelStatus::Disabled);
    assert_eq!(
        Manager::new(vec![]).unwrap().select(NetBird, |_| {}),
        TunnelStatus::MissingProvider
    );
}

#[test]
fn switch_and_restart_invalidate_same_key_leases() {
    let wg = Fake::new(WireGuard);
    let nb = Fake::new(NetBird);
    let log = wg.log.clone();
    let m = Manager::new(vec![Box::new(wg), Box::new(nb)]).unwrap();
    m.select(WireGuard, |_| {});
    assert!(m.peers().is_empty());
    let old = lease(&m, HOST);
    m.select(WireGuard, |_| {});
    let fresh = lease(&m, HOST);
    assert_eq!(old.prepare_for_streaming(), Err(RouteError::Stale));
    assert_eq!(
        old.ensure_port(Protocol::Tcp, HTTPS, 50984),
        Err(RouteError::Stale)
    );
    drop(old);
    assert!(fresh.is_active());
    m.select(NetBird, |_| {});
    assert_eq!(fresh.connect_address(), Err(RouteError::Stale));
    let other = lease(&m, HOST);
    drop(fresh);
    assert_eq!(other.target().peer_id, "peer-a");
    assert_eq!(m.peers().len(), 1);
    assert!(other.is_active());
    let tcp = PortMap::new(WireGuard, HTTP).tcp();
    assert_eq!(
        *log.lock().unwrap(),
        [
            Start,
            Open(HOST.into(), tcp),
            Stop,
            Start,
            Open(HOST.into(), tcp),
            Stop
        ]
    );
}

#[test]
fn subnet_replacement_and_aba_release() {
    let (m, log) = Fake::new(Tailscale).running();
    let a = "198.51.100.2";
    let b = "198.51.100.3";
    let old = lease(&m, a);
    let same = lease(&m, &format!("{a}:47989"));
    let other = lease(&m, b);
    let current = lease(&m, a);
    assert_eq!(old.target().peer_address.to_string(), HOST);
    assert!(!old.is_active() && !same.is_active() && !other.is_active());
    drop((old, same, other));
    assert!(current.is_active());
    drop(current);
    let tcp = PortMap::new(Tailscale, HTTP).tcp();
    assert_eq!(
        *log.lock().unwrap(),
        [
            Start,
            Open(a.into(), tcp),
            Close(a.into()),
            Open(b.into(), tcp),
            Close(b.into()),
            Open(a.into(), tcp),
            Close(a.into())
        ]
    );
}

#[test]
fn nonexclusive_routes_keep_each_port_independent() {
    let mut backend = Fake::new(WireGuard);
    backend.exclusive = false;
    let (m, _) = backend.running();
    let first = lease(&m, HOST);
    let second = lease(&m, CUSTOM);
    drop(first);
    assert!(m.has_route() && second.is_active());
    drop(second);
    assert!(!m.has_route());
}

#[test]
fn direct_addresses_are_distinct_from_refusals_and_missing_identity() {
    let mut backend = Fake::new(NetBird);
    backend.refuse = true;
    let (m, _) = backend.running();
    for direct in ["", "host.example.test", "198.51.100.1"] {
        assert!(m.acquire(direct).unwrap().is_none());
    }
    assert_eq!(
        m.acquire(HOST).err(),
        Some(RouteError::Refused("no relay".into()))
    );
    assert!(!m.has_route());
    let mut backend = Fake::new(NetBird);
    backend.peers[0].id.clear();
    let (m, _) = backend.running();
    assert_eq!(m.acquire(HOST).err(), Some(RouteError::MissingIdentity));
}

#[test]
fn transport_plans_defer_udp_and_translate_negotiated_destinations() {
    for id in [WireGuard, NetBird, Tailscale] {
        let (m, log) = Fake::new(id).running();
        let route = lease(&m, CUSTOM);
        let fixed = id == NetBird;
        assert_eq!(
            route.connect_address().unwrap(),
            if fixed { LOOPBACK } else { "127.0.0.1:48989" }
        );
        assert_eq!(log.lock().unwrap().len(), 2);
        let local = route.ensure_port(Protocol::Udp, 47998, 51000).unwrap();
        assert_eq!(local, if fixed { 47998 } else { 51000 });
        route.prepare_for_streaming().unwrap();
        route.prepare_for_streaming().unwrap();
        let events = log.lock().unwrap();
        let Open(_, tcp) = events[1] else { panic!() };
        assert_eq!(tcp[0].local, if fixed { HTTP } else { 48989 });
        assert_eq!(tcp[0].remote, 48989);
        let Stream(udp) = events[3] else { panic!() };
        assert_eq!(udp[0].remote, if fixed { 51000 } else { 48998 });
        assert_eq!(events.len(), if fixed { 5 } else { 4 });
    }
}

#[test]
fn simultaneous_acquisitions_share_one_activation_and_final_release() {
    let (m, log) = Fake::new(WireGuard).running();
    let start = Barrier::new(8);
    let leases = thread::scope(|scope| {
        let workers: Vec<_> = (0..8)
            .map(|_| {
                scope.spawn(|| {
                    start.wait();
                    lease(&m, HOST)
                })
            })
            .collect();
        workers
            .into_iter()
            .map(|t| t.join().unwrap())
            .collect::<Vec<_>>()
    });
    assert_eq!(log.lock().unwrap().len(), 2);
    drop(leases);
    assert!(!m.has_route());
    assert_eq!(
        *log.lock().unwrap(),
        [
            Start,
            Open(HOST.into(), PortMap::new(WireGuard, HTTP).tcp()),
            Close(HOST.into())
        ]
    );
}

#[test]
fn stop_invalidates_before_waiting_for_blocked_activation() {
    let mut provider = Fake::new(NetBird);
    let (started, entered) = mpsc::channel();
    let (release, wait) = mpsc::channel();
    provider.gate = Some((started, wait));
    let (m, log) = provider.running();
    thread::scope(|scope| {
        let activation = scope.spawn(|| m.acquire(HOST));
        entered.recv_timeout(TIMEOUT).unwrap();
        assert!(m.has_route());
        // Activation holds the provider lock until release below. An exit
        // lookup that waits for the provider would strand both threads.
        assert!(!m.allows_direct_exit(Some("10.0.0.1".parse().unwrap())));
        let stop = scope.spawn(|| m.disconnect(|_| {}));
        let deadline = Instant::now() + TIMEOUT;
        while m.active_provider().is_some() && Instant::now() < deadline {
            thread::yield_now()
        }
        assert_eq!(m.active_provider(), None);
        assert!(!m.has_route());
        assert_eq!(log.lock().unwrap().len(), 2);
        // Invalidation has published Stopped, but the provider is not gone.
        assert!(!m.allows_direct_exit(None));
        release.send(()).unwrap();
        assert_eq!(activation.join().unwrap().err(), Some(RouteError::Stale));
        stop.join().unwrap();
    });
    assert_eq!(
        *log.lock().unwrap(),
        [
            Start,
            Open(HOST.into(), PortMap::new(NetBird, HTTP).tcp()),
            Close(HOST.into()),
            Stop
        ]
    );
}
