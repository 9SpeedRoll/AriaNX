//! Opt-in adapter for the fork's existing Switch TailscaleProvider.
//! The native worker owns settings, authentication, control and relay sockets.
//! Register the result of NativeProvider::open() with artemis_remote::Manager
//! and call Manager::poll on a worker to refresh asynchronous peer snapshots.
use artemis_remote::{
    ports::{split_target, Mapping, PortMap, Protocol},
    Peer, Provider, ProviderId, Routes, Target,
};
use std::{
    ffi::{c_char, c_void, CStr, CString},
    mem::MaybeUninit,
    ptr::NonNull,
};

#[repr(C)]
struct PeerView {
    id: *const c_char,
    name: *const c_char,
    address: *const c_char,
    os: *const c_char,
    ports: *const u16,
    port_count: usize,
    subnet_count: usize,
    online: bool,
}

extern "C" {
    fn ar_ts_create() -> *mut c_void;
    fn ar_ts_destroy(h: *mut c_void);
    fn ar_ts_start(h: *mut c_void) -> bool;
    fn ar_ts_stop(h: *mut c_void);
    fn ar_ts_refresh(h: *mut c_void, count: *mut usize) -> bool;
    fn ar_ts_peer(h: *mut c_void, index: usize, peer: *mut PeerView) -> bool;
    fn ar_ts_subnet(h: *mut c_void, index: usize, j: usize) -> *const c_char;
    fn ar_ts_activate(
        h: *mut c_void,
        id: *const c_char,
        peer: *const c_char,
        addr: *const c_char,
    ) -> bool;
    fn ar_ts_prepare(h: *mut c_void) -> bool;
    fn ar_ts_port(h: *mut c_void, port: u16, udp: bool) -> bool;
    fn ar_ts_deactivate(h: *mut c_void);
}

pub struct NativeProvider {
    handle: NonNull<c_void>,
    peers: Vec<Peer>,
    active: Option<Target>,
    started: bool,
}

// SAFETY: the handle is uniquely owned. Its methods are serialized through
// &mut self by Manager. Native provider state is internally synchronized.
unsafe impl Send for NativeProvider {}

impl NativeProvider {
    /// None on desktop or when the native build or capability gate is disabled.
    /// Construction alone never starts control or reads login files.
    pub fn open() -> Option<Self> {
        // SAFETY: factory returns null or a fresh owned TsHandle.
        NonNull::new(unsafe { ar_ts_create() }).map(Self::from_handle)
    }

    fn from_handle(handle: NonNull<c_void>) -> Self {
        Self {
            handle,
            peers: Vec::new(),
            active: None,
            started: false,
        }
    }

    fn snapshot(&mut self) -> Option<Vec<Peer>> {
        let h = self.handle.as_ptr();
        let mut count = 0;
        // SAFETY: native copies peers into the owned handle. Views and strings
        // live through the entire loop, until the next mutable provider call.
        if !unsafe { ar_ts_refresh(h, &mut count) } || count > 1024 {
            return None;
        }
        let mut peers = Vec::with_capacity(count);
        for index in 0..count {
            let mut view = MaybeUninit::<PeerView>::uninit();
            if !unsafe { ar_ts_peer(h, index, view.as_mut_ptr()) } {
                return None;
            }
            // SAFETY: a successful ar_ts_peer initializes every field and
            // guarantees non-null c_str pointers, and <=256 contiguous ports.
            let view = unsafe { view.assume_init() };
            let id = unsafe { CStr::from_ptr(view.id) }.to_str().ok()?.to_owned();
            let address = unsafe { CStr::from_ptr(view.address) }.to_str().ok()?;
            let name = unsafe { CStr::from_ptr(view.name) }
                .to_string_lossy()
                .into_owned();
            let os = unsafe { CStr::from_ptr(view.os) }
                .to_string_lossy()
                .into_owned();
            let tcp_ports = (view.port_count > 0).then(|| unsafe {
                std::slice::from_raw_parts(view.ports, view.port_count).to_vec()
            });
            let mut subnets = Vec::new();
            for j in 0..view.subnet_count {
                // SAFETY: indices come from the current snapshot and the
                // bridge returns either null or a string owned by that snapshot.
                let ptr = unsafe { ar_ts_subnet(h, index, j) };
                if ptr.is_null() {
                    return None;
                }
                subnets.push(unsafe { CStr::from_ptr(ptr) }.to_str().ok()?.to_owned());
            }
            peers.push(Peer {
                id,
                name,
                os,
                addresses: address.parse().into_iter().collect(),
                online: view.online,
                tcp_ports,
                subnets,
            });
        }
        Some(peers)
    }

    fn current(&self, target: &Target) -> bool {
        let (ip, port) = split_target(&target.address);
        self.started && self.routes().resolve(ip, Some(port)).as_ref() == Some(target)
    }
    fn require_active(&self, target: &Target) -> Result<(), String> {
        if self.active.as_ref() == Some(target) && self.current(target) {
            Ok(())
        } else {
            Err("stale Tailscale route".into())
        }
    }
}

impl Drop for NativeProvider {
    fn drop(&mut self) {
        // SAFETY: destroy stops any remaining worker and frees this unique handle once.
        unsafe { ar_ts_destroy(self.handle.as_ptr()) }
    }
}

impl Provider for NativeProvider {
    fn id(&self) -> ProviderId {
        ProviderId::Tailscale
    }
    fn available(&self) -> bool {
        // No handle exists until native availability passes.
        true
    }
    fn start(&mut self) -> Result<(), String> {
        if self.started {
            return Err("Tailscale already started".into());
        }
        // SAFETY: this is an idle owned handle. Failed starts stop native resources.
        if !unsafe { ar_ts_start(self.handle.as_ptr()) } {
            return Err("Tailscale start failed".into());
        }
        self.started = true;
        if let Some(peers) = self.snapshot() {
            self.peers = peers;
            Ok(())
        } else {
            self.stop();
            Err("Tailscale peer snapshot failed".into())
        }
    }
    fn stop(&mut self) {
        // SAFETY: stop is idempotent and leaves the handle allocated.
        unsafe { ar_ts_stop(self.handle.as_ptr()) }
        self.started = false;
        self.active = None;
        self.peers.clear();
    }
    fn poll(&mut self) {
        if !self.started {
            return;
        }
        if let Some(peers) = self.snapshot() {
            self.peers = peers;
            if let Some(target) = self.active.take() {
                if self.current(&target) {
                    self.active = Some(target);
                } else {
                    // SAFETY: this handle still owns the retired route.
                    unsafe { ar_ts_deactivate(self.handle.as_ptr()) }
                }
            }
        }
    }
    fn routes(&self) -> Routes<'_> {
        Routes::Tailscale(&self.peers)
    }
    fn activate(&mut self, target: &Target, tcp: [Mapping; 3]) -> Result<(), String> {
        let (_, base) = split_target(&target.address);
        if self.active.is_some()
            || !self.current(target)
            || PortMap::new(self.id(), base).tcp() != tcp
        {
            return Err("invalid Tailscale activation".into());
        }
        let id = CString::new(target.peer_id.as_str()).map_err(|_| "invalid stable ID")?;
        let peer = CString::new(target.peer_address.to_string()).unwrap();
        let addr = CString::new(target.address.as_str()).map_err(|_| "invalid host")?;
        // SAFETY: native copies the three input strings before returning.
        if !unsafe {
            ar_ts_activate(
                self.handle.as_ptr(),
                id.as_ptr(),
                peer.as_ptr(),
                addr.as_ptr(),
            )
        } {
            return Err("native Tailscale route refused".into());
        }
        self.active = Some(target.clone());
        Ok(())
    }
    fn prepare(&mut self, target: &Target, udp: [Mapping; 6]) -> Result<(), String> {
        self.require_active(target)?;
        let (_, base) = split_target(&target.address);
        if PortMap::new(self.id(), base).udp() != udp {
            return Err("invalid Tailscale UDP plan".into());
        }
        // SAFETY: the handle owns the checked target, no borrowed inputs.
        if !unsafe { ar_ts_prepare(self.handle.as_ptr()) } {
            return Err("Tailscale UDP preparation failed".into());
        }
        Ok(())
    }
    fn ensure_port(&mut self, target: &Target, port: Mapping) -> Result<(), String> {
        self.require_active(target)?;
        if port.local != port.remote || port.local == 0 {
            return Err("expected a mirrored Tailscale port".into());
        }
        // SAFETY: the handle owns the checked target, only scalar parameters cross.
        if !unsafe {
            ar_ts_port(
                self.handle.as_ptr(),
                port.remote,
                port.protocol == Protocol::Udp,
            )
        } {
            return Err("Tailscale port refused".into());
        }
        Ok(())
    }
    fn deactivate(&mut self, target: &Target) {
        if self.active.as_ref() == Some(target) {
            // SAFETY: the handle owns this route until deactivation.
            unsafe { ar_ts_deactivate(self.handle.as_ptr()) }
            self.active = None;
        }
    }
}

#[cfg(all(test, not(target_os = "horizon")))]
mod tests {
    use super::*;
    use artemis_remote::{Manager, PeerVerdict, RouteError, TunnelStatus};
    extern "C" {
        fn ar_ts_fixture() -> *mut c_void;
    }
    fn fixture() -> NativeProvider {
        // SAFETY: the test factory returns a fresh handle with simulated WGX.
        NativeProvider::from_handle(NonNull::new(unsafe { ar_ts_fixture() }).unwrap())
    }
    #[test]
    fn desktop_cannot_start_native_vpn() {
        assert!(NativeProvider::open().is_none());
    }

    #[test]
    fn manager_drives_native_directory_and_simulated_wgx() {
        let ts = ProviderId::Tailscale;
        let m = Manager::new(vec![Box::new(fixture())]).unwrap();
        assert_eq!(m.select(ts, |_| {}), TunnelStatus::Running);
        m.poll();
        assert_eq!(m.peers()[0].verdict(), PeerVerdict::Host);
        assert_eq!(
            m.acquire_peer(ts, "old-id", "127.0.0.2").err(),
            Some(RouteError::WrongPeer)
        );
        let lease = m.acquire_peer(ts, "fixture", "127.0.1.9:48989").unwrap();
        assert_eq!(lease.target().peer_address.to_string(), "127.0.0.2");
        assert_eq!(lease.connect_address(), Ok("127.0.0.1:48989"));
        assert_eq!(lease.ensure_port(Protocol::Tcp, 47984, 51234), Ok(51234));
        lease.prepare_for_streaming().unwrap();
        assert_eq!(lease.ensure_port(Protocol::Udp, 48000, 55000), Ok(55000));
        let replacement = m.acquire_peer(ts, "fixture", "127.0.0.2").unwrap();
        assert!(!lease.is_active());
        drop(lease);
        assert!(replacement.prepare_for_streaming().is_ok());
        m.disconnect(|_| {});
        assert!(!replacement.is_active());
        assert!(m.peers().is_empty());
        assert_eq!(m.select(ts, |_| {}), TunnelStatus::Running);
        assert!(m.acquire_peer(ts, "fixture", "127.0.0.2").is_ok());
    }
    #[test]
    fn stale_snapshot_must_pass_native_resolution() {
        let mut p = fixture();
        p.start().unwrap();
        p.peers[0].id = "recycled".into();
        let target = p.routes().resolve("127.0.0.2", None).unwrap();
        assert!(p
            .activate(&target, PortMap::new(p.id(), 47989).tcp())
            .is_err());
        p.poll();
        let target = p.routes().resolve("127.0.0.2", None).unwrap();
        p.activate(&target, PortMap::new(p.id(), 47989).tcp())
            .unwrap();
        p.stop();
    }
}
