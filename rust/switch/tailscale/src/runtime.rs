use crate::{
    lane::{Lane, Signal},
    login::{store, Launch, Prompt, Protection},
    relay::Relay,
    state::{Identity, Kdf},
    transport::{send_datagrams, take_datagrams, Network},
};
use artemis_remote::{
    ports::{split_target, Mapping, PortMap},
    Peer, Provider, ProviderId, Routes, Target,
};
use artemis_tailscale::{
    control::{parse_key, Directory},
    Key, CAPABILITY,
};
use std::{
    collections::VecDeque,
    net::{Ipv4Addr, SocketAddr, UdpSocket},
    ops::{Deref, DerefMut},
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
    sync::mpsc::{self, Receiver, RecvTimeoutError, Sender},
    sync::{Arc, Mutex},
    thread::{self, JoinHandle},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tsnx_core::{
    control::{client::ControlConfig, CAPABILITY_VERSION},
    engine::{Engine, EngineConfig, Event, Io},
    time::Instant as Tick,
};
use zeroize::Zeroizing;

#[path = "status.rs"]
mod status;
use status::Tracking;
pub use status::{Control, Monitor, Report, Transport};

const _: () = assert!(CAPABILITY_VERSION as u32 == CAPABILITY);

/// Explicit application configuration. No environment or account discovery.
#[derive(Clone)]
pub struct Config {
    pub root: PathBuf,
    pub host: String,
    pub port: u16,
    pub hostname: String,
    /// Canonical mkey. Empty permits fetching over authenticated TLS.
    pub control_key: String,
    /// None reuses an existing registration. An empty path tries the normal
    /// Artemis file locations, then an existing registration.
    pub auth_file: Option<PathBuf>,
}

fn create_engine(
    cfg: &Config,
    id: &Identity,
    auth_key: Option<Zeroizing<String>>,
) -> Result<Engine, String> {
    if cfg.port == 0
        || cfg.host.is_empty()
        || cfg.host.len() > 253
        || !cfg
            .host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".-".contains(&b))
    {
        return Err("invalid control host".into());
    }
    let pinned_key = if cfg.control_key.is_empty() {
        None
    } else {
        Some(
            parse_key("mkey:", cfg.control_key.trim())
                .filter(|k| *k != [0; 32])
                .ok_or("invalid control key")?,
        )
    };
    let mut seed = Zeroizing::new([0; 32]);
    getrandom::fill(&mut *seed).map_err(|_| "entropy unavailable")?;
    tsnx_core::rng::seed(&seed);
    let control = ControlConfig {
        url: format!("https://{}:{}", cfg.host, cfg.port),
        auth_key,
        hostname: cfg.hostname.clone(),
        extra_roots: vec![],
        pinned_key,
    };
    let mut engine = Engine::new(
        EngineConfig {
            control,
            machine_private: *id.machine(),
            node_private: *id.node(),
            disco_private: *id.disco(),
        },
        Tick::from_nanos(0),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| "invalid clock")?,
    )?;
    crate::udp::configure(engine.net());
    engine.set_accept_routes(true);
    Ok(engine)
}

type Reply = Result<(), String>;
enum Command {
    Verify(Target),
    Link(bool),
    Activate(Target, [Mapping; 3]),
    Ports(Target, Vec<Mapping>),
    Release(Target),
}
struct Request {
    command: Command,
    reply: mpsc::SyncSender<Reply>,
}
// A paused UI must never accumulate a queue of whole peer maps.
struct Update {
    local: Option<Ipv4Addr>,
    peers: Vec<Peer>,
}
#[derive(Default)]
struct Status {
    latest: Option<Update>,
    failed: bool,
}
type Snapshot = Arc<Mutex<Status>>;
struct Worker {
    commands: Sender<Request>,
    snapshots: Snapshot,
    join: JoinHandle<()>,
}
/// Constructing or registering this provider is inert. Only explicit selection
/// through Manager starts the background driver.
pub struct RustProvider {
    settings: Box<dyn FnMut() -> Option<(Config, Launch)> + Send>,
    local: Option<Ipv4Addr>,
    password: Option<Zeroizing<Vec<u8>>>,
    peers: Vec<Peer>,
    worker: Option<Worker>,
}
impl RustProvider {
    pub fn new(config: Config) -> Self {
        Self::from_settings(move || Some(config.clone()))
    }
    /// Read the selection exactly once on the lifecycle worker, including
    /// after a change of settings or a handoff from another provider.
    pub fn from_settings(mut settings: impl FnMut() -> Option<Config> + Send + 'static) -> Self {
        Self::from_launch(move || settings().map(|cfg| (cfg, Launch::default())))
    }
    /// Consume session-specific credentials after each explicit selection.
    pub fn from_launch(
        settings: impl FnMut() -> Option<(Config, Launch)> + Send + 'static,
    ) -> Self {
        Self {
            settings: Box::new(settings),
            local: None,
            password: None,
            peers: vec![],
            worker: None,
        }
    }
    pub fn unlock(&mut self, password: Zeroizing<Vec<u8>>) {
        self.password = Some(password);
    }
    fn request(&self, command: Command) -> Reply {
        let worker = self.worker.as_ref().ok_or("Tailscale stopped")?;
        let (reply, rx) = mpsc::sync_channel(0);
        worker
            .commands
            .send(Request { command, reply })
            .map_err(|_| "Tailscale worker exited")?;
        rx.recv_timeout(Duration::from_secs(3))
            .map_err(|e| match e {
                RecvTimeoutError::Timeout => "Tailscale worker timed out",
                RecvTimeoutError::Disconnected => "Tailscale worker exited",
            })?
    }
}
impl Drop for RustProvider {
    fn drop(&mut self) {
        self.stop();
    }
}
impl Provider for RustProvider {
    fn id(&self) -> ProviderId {
        ProviderId::Tailscale
    }
    fn available(&self) -> bool {
        self.worker
            .as_ref()
            .is_none_or(|w| !w.join.is_finished() && !w.snapshots.lock().unwrap().failed)
    }
    fn local_address(&self) -> Option<Ipv4Addr> {
        self.local.filter(|_| self.available())
    }
    fn ready(&self) -> bool {
        self.local_address().is_some()
    }
    fn routes_authoritative(&self) -> bool {
        self.ready()
            && !self.peers.is_empty()
            && self.worker.as_ref().is_some_and(|worker| {
                let status = worker.snapshots.lock().unwrap();
                !status.failed && status.latest.is_none()
            })
    }
    fn exit_routes(&self) -> Option<Routes<'_>> {
        let worker = self.worker.as_ref()?;
        let status = worker.snapshots.try_lock().ok()?;
        (self.local.is_some()
            && !self.peers.is_empty()
            && !worker.join.is_finished()
            && !status.failed
            && status.latest.is_none())
        .then(|| self.routes())
    }
    fn authorized(&self, target: &Target) -> bool {
        self.request(Command::Verify(target.clone())).is_ok()
    }
    fn link_changed(&mut self, online: bool) {
        let _ = self.request(Command::Link(online));
    }
    fn start(&mut self) -> Reply {
        if self.worker.is_some() {
            return Err("Tailscale already started".into());
        }
        let fallback = self.password.take();
        let (config, mut launch) = (self.settings)().ok_or("Tailscale settings missing")?;
        if launch.password.is_none() {
            launch.password = fallback;
        }
        let auth = launch.auth_key(&config)?;
        let store = store(&config.root);
        let mut password = launch.password;
        let id = store.load_or_create(password.as_ref().map(|p| p.as_slice()))?;
        // Node rotation must preserve the saved envelope. Only the explicit
        // offline change_protection operation may change an existing one.
        if store.protection()? == Protection::Plain {
            password = None;
        }
        let engine = create_engine(&config, &id, auth)?;
        let (commands, rx) = mpsc::channel();
        let snapshots = Snapshot::default();
        let tx = Arc::clone(&snapshots);
        let (started, ready) = mpsc::channel();
        let join = thread::Builder::new()
            .stack_size(1024 * 1024)
            .spawn(move || {
                let Ok(network) = Network::new() else {
                    return;
                };
                let mut driver = Driver {
                    engine: Held::new(engine),
                    sender: None,
                    tracking: Tracking::new(launch.monitor),
                    login: launch.prompt,
                    network,
                    dir: Directory::default(),
                    active: None,
                    snapshots: tx,
                    #[cfg(test)]
                    test_worker_only: false,
                };
                if started.send(()).is_err() {
                    return;
                }
                let mut identity = id;
                let save = |key: Key| {
                    let next = Identity::new(identity.machine(), &key, identity.disco());
                    if next.weak() {
                        return Err("invalid rotated identity");
                    }
                    store.save(
                        &next,
                        password.as_ref().map(|p| p.as_slice()),
                        Kdf::default(),
                    )?;
                    identity = next;
                    Ok(())
                };
                driver.run(rx, save);
            })
            .map_err(|_| "cannot spawn Tailscale worker")?;
        if ready.recv().is_err() {
            let _ = join.join();
            return Err("Tailscale network initialization failed".into());
        }
        self.worker = Some(Worker {
            commands,
            snapshots,
            join,
        });
        Ok(())
    }
    fn stop(&mut self) {
        self.password = None;
        if let Some(w) = self.worker.take() {
            drop(w.commands);
            let _ = w.join.join();
        }
        self.peers.clear();
        self.local = None;
    }
    fn poll(&mut self) {
        if let Some(w) = &self.worker {
            let mut status = w.snapshots.lock().unwrap();
            if let Some(update) = status.latest.take() {
                self.local = update.local;
                self.peers = update.peers;
            }
            if status.failed || w.join.is_finished() {
                self.local = None;
                self.peers.clear();
            }
        }
    }
    fn routes(&self) -> Routes<'_> {
        Routes::Tailscale(&self.peers)
    }
    fn activate(&mut self, target: &Target, tcp: [Mapping; 3]) -> Reply {
        if tcp != PortMap::new(self.id(), split_target(&target.address).1).tcp() {
            return Err("invalid TCP plan".into());
        }
        self.request(Command::Activate(target.clone(), tcp))
    }
    fn prepare(&mut self, target: &Target, udp: [Mapping; 6]) -> Reply {
        if udp != PortMap::new(self.id(), split_target(&target.address).1).udp() {
            return Err("invalid UDP plan".into());
        }
        self.request(Command::Ports(target.clone(), udp.to_vec()))
    }
    fn ensure_port(&mut self, target: &Target, port: Mapping) -> Reply {
        self.request(Command::Ports(target.clone(), vec![port]))
    }
    fn deactivate(&mut self, target: &Target) {
        let _ = self.request(Command::Release(target.clone()));
    }
}

/// The worker's engine. Empty only between lending and reclaiming it.
struct Held(Option<Box<Engine>>);
impl Held {
    fn new(engine: Engine) -> Self {
        Self(Some(Box::new(engine)))
    }
}
impl Deref for Held {
    type Target = Engine;
    fn deref(&self) -> &Engine {
        self.0.as_ref().expect("engine is lent to the sender")
    }
}
impl DerefMut for Held {
    fn deref_mut(&mut self) -> &mut Engine {
        self.0.as_mut().expect("engine is lent to the sender")
    }
}

type Route = (Target, Key, Relay);

/// Everything the control sender needs while the worker waits.
struct Loan {
    engine: Box<Engine>,
    route: Route,
    socket: Arc<UdpSocket>,
    deferred: VecDeque<Io>,
    #[cfg(all(test, not(target_os = "horizon")))]
    test_sends: Arc<[std::sync::atomic::AtomicUsize; 2]>,
}
impl Loan {
    fn send_control(&mut self, now: Tick) -> Outgoing {
        self.route.2.send_control(self.engine.net());
        self.engine.flush(now);
        let datagrams = take_datagrams(&mut self.engine, &mut self.deferred);
        #[cfg(all(test, not(target_os = "horizon")))]
        self.test_sends[1].fetch_add(datagrams.len(), Ordering::Relaxed);
        (Arc::clone(&self.socket), datagrams)
    }
}
type Outgoing = (Arc<UdpSocket>, Vec<(SocketAddr, Vec<u8>)>);

/// Sends Moonlight's control packets during the worker's idle wait. Without
/// it, the packets go out on the next worker turn.
struct ControlSender {
    lane: Arc<Lane<Loan>>,
    errors: Arc<AtomicU64>,
    join: Option<JoinHandle<()>>,
}
impl ControlSender {
    fn spawn(clock: Instant) -> Option<Self> {
        let lane = Arc::new(Lane::default());
        let errors = Arc::new(AtomicU64::new(0));
        let (serving, failed) = (Arc::clone(&lane), Arc::clone(&errors));
        // An engine turn can do the same work here as on the worker.
        let join = thread::Builder::new()
            .stack_size(1024 * 1024)
            .spawn(move || {
                #[cfg(target_os = "horizon")]
                crate::transport::prefer_worker_core();
                serving.serve(
                    |loan: &mut Loan| {
                        loan.send_control(Tick::from_nanos(clock.elapsed().as_nanos() as u64))
                    },
                    |(socket, datagrams)| {
                        failed.fetch_add(send_datagrams(&socket, datagrams), Ordering::Relaxed);
                    },
                );
            })
            .ok()?;
        Some(Self {
            lane,
            errors,
            join: Some(join),
        })
    }
}
impl Drop for ControlSender {
    fn drop(&mut self) {
        self.lane.stop();
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

struct Driver {
    engine: Held,
    sender: Option<ControlSender>,
    tracking: Tracking,
    login: Option<Prompt>,
    network: Network,
    dir: Directory,
    active: Option<Route>,
    snapshots: Snapshot,
    #[cfg(test)]
    test_worker_only: bool,
}
impl Driver {
    /// Lend the engine for one idle wait. False means a control packet
    /// arrived after the last drain and needs another turn first.
    fn lend(&mut self) -> bool {
        let Some(sender) = &self.sender else {
            return true;
        };
        let Some(socket) = self.network.direct_socket() else {
            return true;
        };
        let (Some(route), Some(engine)) = (self.active.take(), self.engine.0.take()) else {
            unreachable!("only an active route is lent");
        };
        let loan = Loan {
            engine,
            route,
            socket,
            deferred: std::mem::take(&mut self.network.deferred),
            #[cfg(all(test, not(target_os = "horizon")))]
            test_sends: Arc::clone(&self.network.test_early_sends),
        };
        match sender.lane.lend(loan) {
            Ok(()) => true,
            Err(loan) => {
                self.restore(loan);
                false
            }
        }
    }
    fn restore(&mut self, loan: Loan) {
        self.engine.0 = Some(loan.engine);
        self.active = Some(loan.route);
        self.network.deferred = loan.deferred;
    }
    fn reclaim(&mut self) {
        if self.engine.0.is_none() {
            let loan = self.sender.as_ref().unwrap().lane.reclaim();
            self.restore(loan);
        }
    }
    fn stop_route(&mut self) {
        if let Some((_, _, mut relay)) = self.active.take() {
            self.tracking.monitor.publish_udp(None);
            relay.stop(self.engine.net());
        }
    }
    fn resolve(&self, target: &Target) -> Option<(Ipv4Addr, Key)> {
        let ip = split_target(&target.address).0.parse::<Ipv4Addr>().ok()?;
        let route = self.dir.resolve(ip)?;
        let peer = self.dir.peers().get(&target.peer_id)?;
        if target.provider != ProviderId::Tailscale
            || route.peer_id != target.peer_id
            || route.peer_address != target.peer_address
            || peer.node_key == [0; 32]
            || !self.engine.addresses().contains(&self.dir.local()?.into())
            || self.engine.route_key(ip.into()) != Some(peer.node_key)
        {
            return None;
        }
        Some((ip, peer.node_key))
    }
    fn command(&mut self, c: Command, now: Tick) -> Reply {
        match c {
            Command::Link(online) => {
                self.tracking.offline = !online;
                self.tracking.since = now;
                self.tracking.recent = None;
                self.network.advertise(&mut self.engine, online, now);
                if online {
                    self.engine.network_up(now);
                }
                self.publish_status();
            }
            Command::Verify(target) => {
                let (_, key) = self.resolve(&target).ok_or("stale Tailscale peer")?;
                let (active, current, _) = self.active.as_ref().ok_or("no active route")?;
                if *active != target || *current != key {
                    return Err("stale Tailscale route".into());
                }
            }
            Command::Activate(target, ports) => {
                let (host, key) = self.resolve(&target).ok_or("stale Tailscale target")?;
                if self.active.is_some() {
                    return Err("route already in use".into());
                }
                let wake = self
                    .sender
                    .as_ref()
                    .map(|s| Arc::clone(&s.lane) as Arc<dyn Signal>);
                let mut relay = Relay::new(host).with_wake(wake);
                relay.bind(self.engine.net(), &ports)?;
                self.tracking.recent = None;
                self.engine.net().take_udp_pressure();
                self.network.udp_send_errors = 0;
                if let Some(sender) = &self.sender {
                    sender.errors.store(0, Ordering::Relaxed);
                }
                self.network.udp_recv_errors = 0;
                self.network.outer_packets = 0;
                self.network.batch_calls = 0;
                self.network.batched_packets = 0;
                self.network.outer_full = 0;
                self.network.stages = Default::default();
                self.network.timing = false;
                self.active = Some((target, key, relay));
                self.publish_status();
            }
            Command::Ports(target, ports) => {
                let (_, key) = self.resolve(&target).ok_or("stale Tailscale peer")?;
                let (current, k, relay) = self.active.as_mut().ok_or("no active route")?;
                if *current != target || *k != key {
                    return Err("stale Tailscale route".into());
                }
                relay.bind(self.engine.net(), &ports)?;
            }
            Command::Release(target) => {
                if self
                    .active
                    .as_ref()
                    .is_some_and(|(active, _, _)| active == &target)
                {
                    self.tracking.recent = self.active.as_ref().map(|(_, key, _)| *key);
                    self.stop_route();
                    // Queue the final ENet disconnect before acknowledging release.
                    self.engine.flush(now);
                    self.publish_status();
                }
            }
        }
        Ok(())
    }
    fn update(&mut self, bytes: &[u8]) -> bool {
        if self.dir.apply(bytes).is_err() {
            return false;
        }
        if self
            .active
            .as_ref()
            .is_some_and(|(target, key, _)| self.resolve(target).is_none_or(|(_, k)| k != *key))
        {
            self.stop_route();
        }
        let peers = self
            .dir
            .peers()
            .values()
            .map(|p| Peer {
                id: p.stable_id.clone(),
                name: p.hostname.clone(),
                addresses: p.addresses.clone(),
                online: p.online,
                os: p.os.clone(),
                tcp_ports: (!p.tcp_ports.is_empty()).then(|| p.tcp_ports.clone()),
                subnets: p
                    .subnets
                    .iter()
                    .map(|s| format!("{}/{}", s.address, s.prefix))
                    .collect(),
            })
            .collect();
        let local = self
            .dir
            .local()
            .filter(|ip| self.engine.addresses().contains(&(*ip).into()));
        self.snapshots.lock().unwrap().latest = Some(Update { peers, local });
        true
    }
    fn handle_event(
        &mut self,
        event: Event,
        save: &mut impl FnMut(Key) -> Result<(), &'static str>,
    ) -> bool {
        let keep_running = match event {
            Event::Control(up) => {
                self.tracking.control = if up {
                    Control::Connected
                } else {
                    Control::Retrying
                };
                true
            }
            Event::Map(json) => {
                self.login.as_ref().is_none_or(Prompt::authorized) && self.update(&json)
            }
            Event::NodeKeyChanged => save(self.engine.node_private_key()).is_ok(),
            Event::LoginUrl(url) => {
                let url = Zeroizing::new(url);
                let waiting = self.login.as_ref().is_some_and(|login| login.publish(url));
                self.tracking.control = if waiting {
                    Control::Approval
                } else {
                    Control::SignInRequired
                };
                waiting
            }
            Event::Authorized => {
                if self.tracking.control == Control::Approval {
                    self.tracking.control = Control::Connecting;
                }
                self.login.as_ref().is_none_or(Prompt::approve)
            }
            Event::Error(e) => {
                // Keep the engine's retry policy for transient control failures.
                if let Some(reason) = e.strip_prefix("control: ") {
                    let denied = matches!(
                        reason.strip_prefix("register: "),
                        Some(
                            "refused" | "HTTP 401" | "HTTP 403" | "not authorized and no login URL"
                        )
                    );
                    self.tracking.control = if denied {
                        Control::SignInRequired
                    } else {
                        Control::Retrying
                    };
                    !denied
                } else {
                    !e.starts_with("netmap:")
                }
            }
            Event::PeerPath { .. } => true,
            _ => return true,
        };
        if !keep_running {
            self.fail();
        } else {
            self.publish_status();
        }
        keep_running
    }
    fn fail(&mut self) {
        self.tracking.stop();
        if let Some(login) = &self.login {
            login.fail();
        }
        // Publish failure before shutdown waits on outstanding DNS jobs.
        // Never pass a login URL or raw SDK text back to the UI.
        *self.snapshots.lock().unwrap() = Status {
            latest: None,
            failed: true,
        };
    }
    fn run(
        &mut self,
        rx: Receiver<Request>,
        mut save: impl FnMut(Key) -> Result<(), &'static str>,
    ) {
        let clock = Instant::now();
        self.sender = ControlSender::spawn(clock);
        #[cfg(test)]
        if self.test_worker_only {
            self.sender = None;
        }
        let mut next_status = Tick::from_nanos(0);
        self.network
            .advertise(&mut self.engine, true, Tick::from_nanos(0));
        'drive: loop {
            if self.login.as_ref().is_some_and(|login| !login.active()) {
                self.fail();
                break;
            }
            let now = Tick::from_nanos(clock.elapsed().as_nanos() as u64);
            self.engine.handle_timeout(now);
            let saturated = self.network.pump(
                &mut self.engine,
                now,
                self.active.as_mut().map(|(_, _, r)| r),
            );
            while let Some(event) = self.engine.poll_event() {
                if !self.handle_event(event, &mut save) {
                    break 'drive;
                }
            }
            // A trusted path or RTT can expire without an engine event.
            if now >= next_status {
                self.publish_status();
                if let Some((_, _, relay)) = &mut self.active {
                    let mut r = relay.stats.snapshot(self.engine.net());
                    r.socket_bytes = self.network.rcvbuf;
                    r.direct_enabled = self.network.direct_enabled();
                    r.tunnel_send_errors = self.network.udp_send_errors
                        + self
                            .sender
                            .as_ref()
                            .map_or(0, |s| s.errors.load(Ordering::Relaxed));
                    r.tunnel_recv_errors = self.network.udp_recv_errors;
                    r.worker_cores = self.network.worker_cores;
                    r.outer_packets = self.network.outer_packets;
                    r.batch_calls = self.network.batch_calls;
                    r.batched_packets = self.network.batched_packets;
                    r.batch_disabled = self.network.batch_disabled;
                    r.outer_full = self.network.outer_full;
                    r.stages = std::mem::take(&mut self.network.stages);
                    self.tracking.monitor.publish_udp(Some(r));
                }
                self.network.timing =
                    self.tracking.monitor.take_timing_request() && self.active.is_some();
                next_status = now + Duration::from_secs(1);
            }
            let timing = self.network.timing && self.active.is_some();
            let mut waiting = None;
            let wait = if let Some((_, _, relay)) = &mut self.active {
                let start = timing.then(crate::udp::clock_us);
                if let Some(sender) = &self.sender {
                    sender.lane.begin_drain();
                }
                let sent = relay.pump(self.engine.net());
                self.network.stages.relay.finish(start);
                let start = timing.then(crate::udp::clock_us);
                self.engine.flush(now);
                self.network.stages.flush.finish(start);
                waiting = timing.then(crate::udp::clock_us);
                // Flush queues outer sends for the next engine I/O pass.
                // Relay work set aside during the receive must not wait either.
                let pending =
                    saturated || sent || !self.network.deferred.is_empty() || !self.lend();
                self.network.command_wait(pending)
            } else {
                Duration::from_millis(10)
            };
            let request = rx.recv_timeout(wait);
            self.reclaim();
            // The sender may have advanced the engine's clock during the wait.
            let now = Tick::from_nanos(clock.elapsed().as_nanos() as u64);
            self.network.stages.wait.finish(waiting);
            match request {
                Ok(request) => {
                    // A timed-out caller cannot own or later release a new relay.
                    let activating = matches!(&request.command, Command::Activate(..));
                    let result = self.command(request.command, now);
                    let activated = activating && result.is_ok();
                    if request.reply.send(result).is_err() && activated {
                        self.stop_route();
                        self.publish_status();
                    }
                }
                Err(RecvTimeoutError::Disconnected) => break,
                Err(RecvTimeoutError::Timeout) => {}
            }
        }
        self.tracking.stop();
        self.stop_route();
        // Join before the network and its socket are dropped.
        self.sender = None;
    }
}

/// Offline link probe. Drain the first work item without performing it.
pub fn probe() -> bool {
    let cfg = Config {
        host: "127.0.0.1".into(),
        port: 443,
        root: PathBuf::new(),
        hostname: "fixture".into(),
        control_key: String::new(),
        auth_file: None,
    };
    // Keep the full provider vtable in the link check without starting a worker.
    let id = Identity::new(&[1; 32], &[2; 32], &[3; 32]);
    let Ok(mut e) = create_engine(&cfg, &id, None) else {
        return false;
    };
    let provider: Box<dyn Provider> = Box::new(RustProvider::new(cfg));
    std::hint::black_box(provider);
    e.handle_timeout(Tick::from_nanos(1));
    matches!(e.poll_io(), Some(tsnx_core::engine::Io::Connect {host, port:443, ..}) if host=="127.0.0.1")
}

#[cfg(all(test, not(target_os = "horizon")))]
mod sender_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whitespace_is_a_bad_pin_and_never_disables_pinning() {
        let mut cfg = Config {
            host: "127.0.0.1".into(),
            port: 443,
            root: PathBuf::new(),
            hostname: "fixture".into(),
            control_key: " \t\r\n".into(),
            auth_file: None,
        };
        let id = Identity::new(&[1; 32], &[2; 32], &[3; 32]);
        assert_eq!(
            create_engine(&cfg, &id, None).err().as_deref(),
            Some("invalid control key")
        );
        cfg.control_key = format!(" mkey:{}\n", "01".repeat(32));
        assert!(create_engine(&cfg, &id, None).is_ok());
    }

    pub(super) fn engine(id: &Identity) -> Engine {
        let cfg = Config {
            host: "127.0.0.1".into(),
            port: 443,
            root: PathBuf::new(),
            hostname: "fixture".into(),
            control_key: String::new(),
            auth_file: None,
        };
        create_engine(&cfg, id, None).unwrap()
    }

    pub(super) fn fixture() -> Driver {
        let id = Identity::new(&[1; 32], &[2; 32], &[3; 32]);
        Driver {
            test_worker_only: false,
            engine: Held::new(engine(&id)),
            sender: None,
            tracking: Tracking::new(Monitor::default()),
            login: None,
            network: Network::new().unwrap(),
            dir: Directory::default(),
            active: None,
            snapshots: Snapshot::default(),
        }
    }

    #[test]
    fn direct_endpoint_uses_bound_port_and_tracks_link_changes() {
        let mut d = fixture();
        let now = Tick::from_nanos(1);
        let socket = std::net::UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = socket.local_addr().unwrap().port();
        let endpoints = |engine: &mut Engine| {
            std::iter::from_fn(|| engine.poll_event())
                .filter_map(|event| match event {
                    Event::Endpoints(list) => Some(list),
                    _ => None,
                })
                .last()
        };
        let _ = endpoints(&mut d.engine);
        d.network.advertise(&mut d.engine, true, now);
        assert!(d.network.direct_enabled());
        // The fixture has no LAN address until its first connection.
        assert_eq!(endpoints(&mut d.engine), Some(vec![]));
        for ip in [Ipv4Addr::new(192, 0, 2, 1), Ipv4Addr::new(192, 0, 2, 2)] {
            crate::transport::advertise_udp(&mut d.engine, &socket, Some(ip), now);
            assert_eq!(endpoints(&mut d.engine), Some(vec![(ip, port).into()]));
        }
        crate::transport::advertise_udp(&mut d.engine, &socket, None, now);
        assert_eq!(endpoints(&mut d.engine), Some(vec![]));
        crate::transport::advertise_udp(&mut d.engine, &socket, Some(Ipv4Addr::UNSPECIFIED), now);
        assert_eq!(endpoints(&mut d.engine), None);
    }

    #[test]
    fn exit_requires_a_current_uncontended_peer_snapshot() {
        let mut provider = RustProvider::from_settings(|| None);
        assert!(provider.exit_routes().is_none());
        let (commands, rx) = mpsc::channel();
        let snapshots = Snapshot::default();
        provider.worker = Some(Worker {
            commands,
            snapshots: snapshots.clone(),
            join: thread::spawn(move || {
                assert!(rx.recv().is_err(), "exit must not command the worker");
            }),
        });
        provider.local = Some(Ipv4Addr::LOCALHOST);
        assert!(provider.exit_routes().is_none());
        provider.peers.push(Peer {
            id: "router".into(),
            addresses: vec![Ipv4Addr::new(100, 64, 0, 1)],
            subnets: vec!["192.0.2.0/24".into()],
            ..Peer::default()
        });
        let routes = provider.exit_routes().unwrap();
        assert!(routes.resolve("192.0.2.5", None).is_some());
        assert!(routes.resolve("10.0.0.1", None).is_none());
        let mut state = snapshots.lock().unwrap();
        assert!(provider.exit_routes().is_none());
        state.latest = Some(Update {
            local: None,
            peers: vec![],
        });
        drop(state);
        assert!(provider.exit_routes().is_none());
        provider.poll();
        assert!(provider.exit_routes().is_none());
        let worker = provider.worker.take().unwrap();
        drop(worker.commands);
        worker.join.join().unwrap();
    }

    #[test]
    fn launch_slot_is_consumed_even_when_start_fails_before_network_io() {
        let (launch, handle) = Launch::interactive();
        let mut slot = Some((crate::login::tests::config(), launch));
        let mut provider = RustProvider::from_launch(move || slot.take());
        handle.cancel();
        assert_eq!(provider.start().unwrap_err(), "Tailscale login cancelled");
        assert_eq!(provider.start().unwrap_err(), "Tailscale settings missing");
        assert!(!provider.ready());
        assert!(provider.worker.is_none());
    }

    #[test]
    fn interactive_login_waits_for_approval_and_map_without_dialing() {
        use crate::LoginStatus;
        let mut d = fixture();
        let (mut launch, handle) = Launch::interactive();
        assert!(launch
            .auth_key(&crate::login::tests::config())
            .unwrap()
            .is_none());
        d.login = launch.prompt;
        let monitor = launch.monitor;
        d.tracking = Tracking::new(monitor.clone());
        assert_eq!(handle.status(), LoginStatus::Starting);
        assert!(d.handle_event(
            Event::Error("control: register: HTTP 503".into()),
            &mut |_| Ok(())
        ));
        for path in ["first", "second"] {
            let url = format!("https://control.example.invalid/a/{path}");
            assert!(d.handle_event(Event::LoginUrl(url.clone()), &mut |_| Ok(())));
            assert_eq!(handle.status(), LoginStatus::Waiting);
            assert_eq!(monitor.read().control, Control::Approval);
            assert_eq!(handle.take_url().unwrap().as_str(), url);
            assert!(handle.take_url().is_none());
            assert!(!d.snapshots.lock().unwrap().failed);
            assert!(d.snapshots.lock().unwrap().latest.is_none());
        }
        assert!(d.handle_event(Event::Authorized, &mut |_| Ok(())));
        assert_eq!(monitor.read().control, Control::Connecting);
        assert_eq!(handle.status(), LoginStatus::Authorized);
        handle.cancel();
        assert_eq!(handle.status(), LoginStatus::Authorized);
        let full = br#"{"Node":{"Addresses":["127.0.0.1/32"]},"Peers":[]}"#;
        d.engine.fixture_map(full).unwrap();
        assert!(d.handle_event(Event::Map(full.to_vec()), &mut |_| Ok(())));
        assert_eq!(
            d.snapshots.lock().unwrap().latest.as_ref().unwrap().local,
            Some(Ipv4Addr::LOCALHOST)
        );
        drop(d);
        assert_eq!(handle.status(), LoginStatus::Stopped);
    }

    #[test]
    fn cancelled_or_invalid_login_never_becomes_ready() {
        use crate::LoginStatus;
        for event in [
            Event::LoginUrl("https://untrusted.invalid/a/fixture".into()),
            Event::Map(br#"{"Peers":[]}"#.to_vec()),
            Event::Error("control: register: refused".into()),
        ] {
            let mut d = fixture();
            let (mut launch, handle) = Launch::interactive();
            launch.auth_key(&crate::login::tests::config()).unwrap();
            d.login = launch.prompt;
            assert!(!d.handle_event(event, &mut |_| Ok(())));
            assert_eq!(handle.status(), LoginStatus::Failed);
            assert!(handle.take_url().is_none());
        }
        let mut d = fixture();
        let (mut launch, handle) = Launch::interactive();
        launch.auth_key(&crate::login::tests::config()).unwrap();
        d.login = launch.prompt;
        assert!(d.handle_event(
            Event::LoginUrl("https://control.example.invalid/a/fixture".into()),
            &mut |_| Ok(())
        ));
        handle.cancel();
        assert!(handle.take_url().is_none());
        assert!(!d.handle_event(Event::Authorized, &mut |_| Ok(())));
        assert_eq!(handle.status(), LoginStatus::Cancelled);
    }

    #[test]
    fn terminal_events_publish_failure_before_worker_exit() {
        for event in [
            Event::LoginUrl("fixture".into()),
            Event::NodeKeyChanged,
            Event::Map(b"invalid".to_vec()),
            Event::Error("netmap: bad map".into()),
        ] {
            let mut d = fixture();
            assert!(d.handle_event(Event::Error("control: transient".into()), &mut |_| Ok(())));
            assert!(d.handle_event(Event::NodeKeyChanged, &mut |_| Ok(())));
            assert!(!d.snapshots.lock().unwrap().failed);
            assert!(!d.handle_event(event, &mut |_| Err("write failed")));
            assert!(d.snapshots.lock().unwrap().failed);
        }
    }

    #[test]
    fn sign_in_required_survives_worker_cleanup_without_revealing_the_challenge() {
        for event in [
            Event::LoginUrl("https://example.invalid/private-fixture".into()),
            Event::Error("control: register: HTTP 403".into()),
        ] {
            let mut d = fixture();
            assert!(!d.handle_event(event, &mut |_| Ok(())));
            d.tracking.stop();
            assert_eq!(
                d.tracking.monitor.read(),
                Report {
                    control: Control::SignInRequired,
                    ..Report::default()
                }
            );
        }
    }

    #[test]
    fn selected_peer_status_tracks_expiry_reconnect_and_link_changes_offline() {
        let mut d = fixture();
        let report = d.tracking.monitor.clone();
        let json = br#"{"Node":{"Addresses":["127.0.0.1/32"]},"Peers":[
            {"ID":1,"StableID":"pc","Name":"same.first.invalid","Online":true,
             "Key":"nodekey:0707070707070707070707070707070707070707070707070707070707070707",
             "Addresses":["127.0.0.2/32"]},
            {"ID":2,"StableID":"other","Name":"same.second.invalid","Online":true,
             "Key":"nodekey:0808080808080808080808080808080808080808080808080808080808080808",
             "Addresses":["127.0.0.3/32"]}]}"#;
        d.engine.fixture_map(json).unwrap();
        assert!(d.update(json));
        let peers = d.snapshots.lock().unwrap().latest.take().unwrap().peers;
        let target = Routes::Tailscale(&peers)
            .resolve("127.0.0.2", None)
            .unwrap();
        let (ip, key) = d.resolve(&target).unwrap();
        d.active = Some((target.clone(), key, Relay::new(ip)));
        let tick = |s| Tick::from_nanos(s * 1_000_000_000u64);
        let endpoint = Some((Ipv4Addr::LOCALHOST, 9999).into());
        d.engine.fixture_path(2, tick(1), endpoint);
        assert!(d.handle_event(Event::Control(true), &mut |_| Ok(())));
        assert_eq!(report.read().transport, None);
        d.engine.fixture_path(1, tick(2), endpoint);
        assert!(d.handle_event(Event::Control(false), &mut |_| Ok(())));
        assert_eq!(
            report.read(),
            Report {
                control: Control::Retrying,
                transport: Some(Transport::Direct),
                recent: false,
                rtt_ms: Some(4),
            }
        );
        d.command(Command::Verify(target.clone()), tick(2)).unwrap();
        assert!(d.handle_event(Event::Control(true), &mut |_| Ok(())));
        assert_eq!(report.read().control, Control::Connected);
        // Only advance the engine clock through a second peer. No UDP or
        // control traffic is sent, and a selected DERP region isn't proof
        // that the relay is connected.
        d.engine.fixture_path(2, tick(9), endpoint);
        d.publish_status();
        assert_eq!(report.read().transport, Some(Transport::WaitingForRelay));
        assert_eq!(report.read().rtt_ms, None);
        d.engine.fixture_path(1, tick(10), endpoint);
        d.command(Command::Link(false), tick(11)).unwrap();
        assert_eq!(report.read().control, Control::Offline);
        assert_eq!(report.read().transport, None);
        d.command(Command::Link(true), tick(12)).unwrap();
        assert_eq!(report.read().transport, None);
        d.engine.fixture_path(1, tick(13), endpoint);
        d.command(Command::Release(target), tick(13)).unwrap();
        assert!(report.read().recent);
        assert_eq!(report.read().transport, Some(Transport::Direct));
        d.engine.fixture_path(2, tick(60), endpoint);
        d.publish_status();
        assert_eq!(report.read().transport, None);
        d.fail();
        assert_eq!(report.read().control, Control::Stopped);
        assert_eq!(Launch::default().monitor().read(), Report::default());
    }

    #[test]
    fn real_engine_routes_reauthorize_after_rotation_and_retire_on_removal() {
        let mut d = fixture();
        let full = br#"{"Node":{"Addresses":["127.0.0.1/32"]},"Peers":[{
          "ID":42,"StableID":"pc","Name":"game","Online":true,
          "Key":"nodekey:0707070707070707070707070707070707070707070707070707070707070707",
          "Addresses":["127.0.0.2/32"],"AllowedIPs":["127.0.1.0/24","0.0.0.0/0"]}]}"#;
        d.engine.fixture_map(full).unwrap();
        assert!(d.update(full));
        let update = d.snapshots.lock().unwrap().latest.take().unwrap();
        assert_eq!(update.local, Some(Ipv4Addr::LOCALHOST));
        let routes = Routes::Tailscale(&update.peers);
        assert!(routes.resolve("127.0.2.1", None).is_none());
        let target = routes.resolve("127.0.1.9", None).unwrap();
        let (ip, key) = d.resolve(&target).unwrap();
        assert_eq!(key, [7; 32]);
        let mut stale = target.clone();
        stale.peer_id = "stale".into();
        assert!(d.resolve(&stale).is_none());
        let now = Tick::from_nanos(2);
        assert!(d.command(Command::Verify(target.clone()), now).is_err());
        d.active = Some((target.clone(), key, Relay::new(ip)));
        d.command(Command::Verify(target.clone()), now).unwrap();
        let rotate = br#"{"PeersChangedPatch":[{"NodeID":42,
          "Key":"nodekey:0808080808080808080808080808080808080808080808080808080808080808"}]}"#;
        d.engine.fixture_map(rotate).unwrap();
        assert!(d.update(rotate));
        assert!(d.active.is_none());
        assert!(d.command(Command::Verify(target.clone()), now).is_err());
        let (_, key) = d.resolve(&target).unwrap();
        assert_eq!(key, [8; 32]);
        let listener = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        let mapping = Mapping {
            protocol: artemis_remote::ports::Protocol::Tcp,
            local: port,
            remote: port,
        };
        d.command(Command::Activate(target.clone(), [mapping; 3]), now)
            .unwrap();
        d.command(Command::Verify(target.clone()), now).unwrap();
        let remove = br#"{"PeersRemoved":[42]}"#;
        d.engine.fixture_map(remove).unwrap();
        assert!(d.update(remove));
        assert!(d.active.is_none());
        assert!(d.command(Command::Verify(target), now).is_err());
        assert!(d
            .snapshots
            .lock()
            .unwrap()
            .latest
            .take()
            .unwrap()
            .peers
            .is_empty());
    }
    #[test]
    fn initial_control_work_stays_offline() {
        assert!(super::probe());
    }
}
