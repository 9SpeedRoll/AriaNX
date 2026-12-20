use super::{Permit, SdkOwner};
use crate::{
    config::{validate_netbird_login, Secret},
    ports::{split_target, Mapping, HTTP},
    Peer, Provider, ProviderId, Routes, Target,
};
use std::{
    net::Ipv4Addr,
    sync::{mpsc, Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

mod watchdog;
pub use watchdog::{NetBirdPumpReport, NetBirdWatchdog};

/// Live NetBird uses management login. Static offline bundles are converted
/// explicitly by config::netbird_static_config and never trigger a login.
pub struct NetBirdSettings {
    pub server: String,
    pub setup_key: Secret,
}

pub trait NetBirdSdk: Send {
    type Session: NetBirdSession;
    fn available(&self) -> bool;
    /// Failed login must unwind any partial native initialization.
    fn login(&mut self, server: &str, setup_key: &str) -> Option<Self::Session>;
}

/// Drop shuts down the SDK after proxy teardown and pump join.
pub trait NetBirdSession: Send + 'static {
    /// Opt in only if ready, peer_count and peer are nonblocking local reads.
    const NONBLOCKING_PEER_READS: bool = false;

    fn poll(&mut self);
    fn link_changed(&mut self, online: bool);
    fn ready(&self) -> bool;
    fn address(&self) -> Option<Ipv4Addr>;
    fn peer_count(&self) -> usize;
    /// Only authenticated peers with a stable SDK identity are eligible.
    fn peer(&self, index: usize) -> Option<(Ipv4Addr, String, String)>;
    fn start_tcp(&mut self, ip: Ipv4Addr, base: u16) -> bool;
    fn start_udp(&mut self, ip: Ipv4Addr) -> bool;
    fn map_port(&mut self, local: u16, remote: u16);
    fn stop_udp(&mut self);
    fn stop_tcp(&mut self);
}

const MAX_PEERS: usize = 256;
const PROXY_ERROR: &str = "artemis/settings/netbird_proxy_failed";
const REFUSED: &str = "artemis/settings/netbird_route_refused";

struct Running<T: NetBirdSession> {
    session: Arc<Mutex<T>>,
    watchdog: NetBirdWatchdog,
    stop: mpsc::Sender<()>,
    pump: Option<thread::JoinHandle<()>>,
    active: Option<Target>,
    udp: bool,
    _permit: Permit,
}

impl<T: NetBirdSession> Running<T> {
    fn start(session: T, permit: Permit) -> Result<Self, String> {
        let session = Arc::new(Mutex::new(session));
        let worker = session.clone();
        let watchdog = NetBirdWatchdog::new();
        let monitor = watchdog.clone();
        let (stop, rx) = mpsc::channel();
        let pump = thread::Builder::new()
            .name("netbird-poll".into())
            .spawn(move || {
                let mut window = Instant::now();
                while let Err(mpsc::RecvTimeoutError::Timeout) =
                    rx.recv_timeout(Duration::from_millis(5))
                {
                    let sample = {
                        let mut sdk = worker.lock().unwrap();
                        sdk.poll();
                        (window.elapsed() >= watchdog::INTERVAL).then(|| {
                            window = Instant::now();
                            (sdk.ready(), sdk.peer_count())
                        })
                    };
                    // Never hold the diagnostics lock across an SDK call.
                    monitor.completed(sample);
                }
            })
            .map_err(|_| "Could not start NetBird pump")?;
        Ok(Self {
            session,
            watchdog,
            stop,
            pump: Some(pump),
            active: None,
            udp: false,
            _permit: permit,
        })
    }

    fn close_proxy(&mut self) {
        if self.active.take().is_some() {
            let mut sdk = self.session.lock().unwrap_or_else(|e| e.into_inner());
            sdk.stop_udp();
            sdk.stop_tcp();
            self.udp = false;
        }
    }
}

impl<T: NetBirdSession> Drop for Running<T> {
    fn drop(&mut self) {
        self.close_proxy();
        let _ = self.stop.send(());
        if let Some(pump) = self.pump.take() {
            let _ = pump.join();
        }
        // The final session Arc drops before the exclusive permit.
    }
}

pub struct NetBirdProvider<S: NetBirdSdk> {
    owner: SdkOwner,
    sdk: S,
    settings: Box<dyn Fn() -> Option<NetBirdSettings> + Send>,
    running: Option<Running<S::Session>>,
    peers: Vec<Peer>,
}

fn bound(sdk: &impl NetBirdSession, t: &Target) -> bool {
    let (host, _) = split_target(&t.address);
    if t.provider != ProviderId::NetBird
        || t.peer_id.trim().is_empty()
        || host.parse::<Ipv4Addr>() != Ok(t.peer_address)
        || !sdk.ready()
    {
        return false;
    }
    let mut found = false;
    for i in 0..sdk.peer_count().min(MAX_PEERS) {
        if let Some((ip, id, _)) = sdk.peer(i) {
            if ip == t.peer_address {
                if id != t.peer_id {
                    return false;
                }
                found = true;
            }
        }
    }
    found
}

impl<S: NetBirdSdk> NetBirdProvider<S> {
    pub fn new(
        owner: SdkOwner,
        sdk: S,
        settings: impl Fn() -> Option<NetBirdSettings> + Send + 'static,
    ) -> Self {
        Self {
            owner,
            sdk,
            settings: Box::new(settings),
            running: None,
            peers: vec![],
        }
    }
    fn current_peers(&self, session: &S::Session) -> bool {
        // The SDK pump can change ownership between one-second mesh refreshes.
        // A truncated or partially unreadable table cannot exclude an address.
        if !session.ready() {
            return false;
        }
        let count = session.peer_count();
        count > 0
            && count == self.peers.len()
            && self.peers.iter().enumerate().all(|(i, peer)| {
                session
                    .peer(i)
                    .is_some_and(|(ip, id, _)| peer.id == id && peer.addresses.as_slice() == [ip])
            })
    }
    fn active(&mut self, t: &Target) -> Result<&mut Running<S::Session>, String> {
        self.running
            .as_mut()
            .filter(|r| r.active.as_ref() == Some(t))
            .ok_or_else(|| REFUSED.into())
    }
}

impl<S: NetBirdSdk> Provider for NetBirdProvider<S> {
    fn id(&self) -> ProviderId {
        ProviderId::NetBird
    }
    fn available(&self) -> bool {
        self.sdk.available()
    }
    fn start(&mut self) -> Result<(), String> {
        self.stop();
        if !self.available() {
            return Err("artemis/settings/netbird_unavailable".into());
        }
        let settings = (self.settings)().ok_or("NetBird is not selected")?;
        let key = settings.setup_key.expose();
        validate_netbird_login(settings.server.trim(), key.trim())?;
        if settings.server.contains('\0') || key.contains('\0') {
            return Err("Invalid NetBird settings".into());
        }
        let permit = self.owner.claim()?;
        let session = self
            .sdk
            .login(&settings.server, key)
            .ok_or("artemis/settings/netbird_login_failed")?;
        drop(settings);
        self.running = Some(Running::start(session, permit)?);
        self.refresh_peers();
        Ok(())
    }
    fn stop(&mut self) {
        self.running = None;
        self.peers.clear();
    }
    fn netbird_watchdog(&self) -> Option<NetBirdWatchdog> {
        self.running.as_ref().map(|r| r.watchdog.clone())
    }
    fn ready(&self) -> bool {
        self.running
            .as_ref()
            .is_some_and(|r| r.session.lock().unwrap().ready())
    }
    fn local_address(&self) -> Option<Ipv4Addr> {
        self.running.as_ref()?.session.lock().unwrap().address()
    }
    fn link_changed(&mut self, online: bool) {
        if let Some(r) = &self.running {
            r.session.lock().unwrap().link_changed(online);
        }
    }
    fn refresh_peers(&mut self) {
        self.peers.clear();
        let Some(r) = &self.running else { return };
        let sdk = r.session.lock().unwrap();
        if !sdk.ready() {
            return;
        }
        for index in 0..sdk.peer_count().min(MAX_PEERS) {
            let Some((ip, id, name)) = sdk.peer(index) else {
                continue;
            };
            if id.trim().is_empty() {
                continue;
            }
            self.peers.push(Peer {
                id,
                name: if name.is_empty() {
                    ip.to_string()
                } else {
                    name
                },
                addresses: vec![ip],
                online: true,
                ..Peer::default()
            });
        }
    }
    fn routes_authoritative(&self) -> bool {
        let Some(running) = &self.running else {
            return false;
        };
        let session = running.session.lock().unwrap();
        self.current_peers(&session)
    }
    fn exit_routes(&self) -> Option<Routes<'_>> {
        if !S::Session::NONBLOCKING_PEER_READS {
            return None;
        }
        let session = self.running.as_ref()?.session.try_lock().ok()?;
        self.current_peers(&session).then(|| self.routes())
    }
    fn routes(&self) -> Routes<'_> {
        Routes::NetBird(&self.peers)
    }
    fn authorized(&self, t: &Target) -> bool {
        self.running
            .as_ref()
            .is_some_and(|r| bound(&*r.session.lock().unwrap(), t))
    }
    fn activate(&mut self, t: &Target, tcp: [Mapping; 3]) -> Result<(), String> {
        let r = self.running.as_mut().ok_or(REFUSED)?;
        let mut sdk = r.session.lock().unwrap();
        let (_, base) = split_target(&t.address);
        if r.active.is_some() || !bound(&*sdk, t) || tcp[0].local != HTTP || tcp[0].remote != base {
            return Err(REFUSED.into());
        }
        let opened = sdk.start_tcp(t.peer_address, base);
        if !opened || !bound(&*sdk, t) {
            sdk.stop_udp();
            sdk.stop_tcp();
            return Err(if opened { REFUSED } else { PROXY_ERROR }.into());
        }
        r.active = Some(t.clone());
        Ok(())
    }
    fn prepare(&mut self, t: &Target, _udp: [Mapping; 6]) -> Result<(), String> {
        let r = self.active(t)?;
        let mut sdk = r.session.lock().unwrap();
        if !bound(&*sdk, t) {
            return Err(REFUSED.into());
        }
        if r.udp {
            sdk.stop_udp();
            r.udp = false;
        }
        if !sdk.start_udp(t.peer_address) {
            sdk.stop_udp();
            return Err(PROXY_ERROR.into());
        }
        r.udp = true;
        Ok(())
    }
    fn ensure_port(&mut self, t: &Target, port: Mapping) -> Result<(), String> {
        let r = self.active(t)?;
        let mut sdk = r.session.lock().unwrap();
        if !bound(&*sdk, t) || port.local == 0 {
            return Err(REFUSED.into());
        }
        sdk.map_port(port.local, port.remote);
        Ok(())
    }
    fn deactivate(&mut self, t: &Target) {
        if let Ok(r) = self.active(t) {
            r.close_proxy()
        }
    }
}
