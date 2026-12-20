//! Only compiled for Switch with the corresponding SDK feature. ABI declarations
//! match app/src/vpn/wg_nx.h and the staged, patched netbird-switch header.
//! All raw handles and foreign string lifetimes are contained in this module.
use super::*;
use crate::Provider;
use std::{
    ffi::{c_char, c_int, CStr, CString},
    net::Ipv4Addr,
    sync::OnceLock,
};

fn owner() -> SdkOwner {
    static OWNER: OnceLock<SdkOwner> = OnceLock::new();
    OWNER.get_or_init(SdkOwner::default).clone()
}

/// A temporary, nul-terminated SDK input. Never include its contents in errors.
struct Input(Vec<u8>);
impl Input {
    fn new(text: &str) -> Option<Self> {
        if text.contains('\0') {
            return None;
        }
        let mut v = Vec::with_capacity(text.len() + 1);
        v.extend_from_slice(text.as_bytes());
        v.push(0);
        Some(Self(v))
    }
    fn ptr(&self) -> *const c_char {
        self.0.as_ptr().cast()
    }
}
impl Drop for Input {
    fn drop(&mut self) {
        self.0.fill(0);
        std::hint::black_box(&self.0);
    }
}

// SAFETY: caller provides an SDK-owned, nul-terminated string valid for the
// duration of this call, or null. No borrow escapes.
unsafe fn address(ptr: *const c_char) -> Option<Ipv4Addr> {
    if ptr.is_null() {
        return None;
    }
    unsafe { CStr::from_ptr(ptr) }
        .to_str()
        .ok()?
        .split('/')
        .next()?
        .parse()
        .ok()
}

#[cfg(feature = "switch-wireguard")]
pub fn native_wireguard(
    settings: impl Fn() -> Option<WireGuardSettings> + Send + 'static,
) -> Box<dyn Provider> {
    Box::new(WireGuardProvider::new(owner(), wg::Sdk, settings))
}

#[cfg(feature = "switch-wireguard")]
mod wg {
    use super::*;
    use crate::ports::Protocol;
    use std::{ffi::c_void, ptr::NonNull};

    type Handle = *mut c_void;
    extern "C" {
        fn wg_nx_is_real_backend() -> c_int;
        fn wg_nx_tunnel_create(config: *const c_char) -> Handle;
        fn wg_nx_tunnel_start(t: Handle) -> c_int;
        fn wg_nx_tunnel_address(t: Handle) -> *const c_char;
        fn wg_nx_tunnel_can_route(t: Handle, ip: *const c_char) -> c_int;
        fn wg_nx_tunnel_activate_route(t: Handle, key: *const c_char) -> c_int;
        fn wg_nx_tunnel_prepare_stream(t: Handle, key: *const c_char) -> c_int;
        fn wg_nx_tunnel_add_port(t: Handle, key: *const c_char, port: u16, udp: c_int) -> c_int;
        fn wg_nx_tunnel_deactivate_route(t: Handle, key: *const c_char);
        fn wg_nx_tunnel_destroy(t: Handle);
    }

    pub(super) struct Sdk;
    pub(super) struct Tunnel(NonNull<c_void>);
    // SAFETY: wg_nx supports calls on worker threads. The unique handle moves
    // under the provider operation mutex and is never accessed concurrently.
    unsafe impl Send for Tunnel {}

    impl WireGuardSdk for Sdk {
        type Tunnel = Tunnel;
        fn real_backend(&self) -> bool {
            unsafe { wg_nx_is_real_backend() == 1 }
        }
        fn create(&mut self, config: &str) -> Option<Tunnel> {
            let text = Input::new(config)?;
            // SAFETY: create copies the configuration before returning.
            NonNull::new(unsafe { wg_nx_tunnel_create(text.ptr()) }).map(Tunnel)
        }
    }

    // SAFETY: every call borrows a live, uniquely owned handle. wg_nx reads
    // target strings synchronously and never takes ownership of the CStrings.
    impl WireGuardTunnel for Tunnel {
        fn start(&mut self) -> bool {
            unsafe { wg_nx_tunnel_start(self.0.as_ptr()) == 0 }
        }
        fn address(&self) -> Option<Ipv4Addr> {
            unsafe { address(wg_nx_tunnel_address(self.0.as_ptr())) }
        }
        fn can_route(&self, ip: Ipv4Addr) -> bool {
            let ip = CString::new(ip.to_string()).unwrap();
            unsafe { wg_nx_tunnel_can_route(self.0.as_ptr(), ip.as_ptr()) == 1 }
        }
        fn activate(&mut self, key: &str) -> bool {
            CString::new(key).is_ok_and(|k| unsafe {
                wg_nx_tunnel_activate_route(self.0.as_ptr(), k.as_ptr()) == 0
            })
        }
        fn prepare(&mut self, key: &str) -> bool {
            CString::new(key).is_ok_and(|k| unsafe {
                wg_nx_tunnel_prepare_stream(self.0.as_ptr(), k.as_ptr()) == 0
            })
        }
        fn add_port(&mut self, key: &str, port: u16, protocol: Protocol) -> bool {
            CString::new(key).is_ok_and(|k| unsafe {
                wg_nx_tunnel_add_port(
                    self.0.as_ptr(),
                    k.as_ptr(),
                    port,
                    (protocol == Protocol::Udp).into(),
                ) == 0
            })
        }
        fn deactivate(&mut self, key: &str) {
            if let Ok(k) = CString::new(key) {
                unsafe { wg_nx_tunnel_deactivate_route(self.0.as_ptr(), k.as_ptr()) }
            }
        }
    }
    impl Drop for Tunnel {
        fn drop(&mut self) {
            // SAFETY: destroy stops the relay, stops the tunnel and frees it once.
            unsafe { wg_nx_tunnel_destroy(self.0.as_ptr()) }
        }
    }
}

#[cfg(feature = "switch-netbird")]
pub fn native_netbird(
    settings: impl Fn() -> Option<NetBirdSettings> + Send + 'static,
) -> Box<dyn Provider> {
    Box::new(NetBirdProvider::new(owner(), nb::Sdk, settings))
}

#[cfg(feature = "switch-netbird")]
mod nb {
    use super::*;

    extern "C" {
        fn netbird_init(
            server: *const c_char,
            key: *const c_char,
            error: *mut c_char,
            len: usize,
        ) -> c_int;
        fn netbird_shutdown();
        fn netbird_poll();
        fn netbird_link_changed(online: bool);
        fn netbird_is_ready() -> c_int;
        fn netbird_recovering() -> bool;
        fn netbird_get_ip() -> *const c_char;
        fn netbird_get_peer_count() -> c_int;
        fn netbird_get_peer(
            i: c_int,
            ip: *mut c_char,
            ip_len: usize,
            name: *mut c_char,
            name_len: usize,
        ) -> bool;
        fn netbird_get_peer_identity(i: c_int, id: *mut c_char, len: usize) -> bool;
        fn netbird_proxy_start(ip: *const c_char, base: u16) -> c_int;
        fn netbird_proxy_start_udp(ip: *const c_char) -> c_int;
        fn netbird_proxy_map_port(local: u16, remote: u16);
        fn netbird_proxy_stop_udp();
        fn netbird_proxy_stop();
    }

    pub(super) struct Sdk;
    pub(super) struct Session;

    impl NetBirdSdk for Sdk {
        type Session = Session;
        fn available(&self) -> bool {
            true
        }
        fn login(&mut self, server: &str, key: &str) -> Option<Session> {
            let server = CString::new(server).ok()?;
            let key = Input::new(key)?;
            let mut error = [0u8; 256];
            // SAFETY: the SDK consumes strings synchronously and unwinds failed
            // init itself. Never surface its raw, potentially sensitive error.
            let rc = unsafe {
                netbird_init(
                    server.as_ptr(),
                    key.ptr(),
                    error.as_mut_ptr().cast(),
                    error.len(),
                )
            };
            error.fill(0);
            std::hint::black_box(&error);
            if rc == 0 {
                Some(Session)
            } else {
                None
            }
        }
    }

    fn identity(i: c_int) -> Option<String> {
        let mut id = [0u8; 96];
        // SAFETY: length is the exact writable buffer capacity.
        if !unsafe { netbird_get_peer_identity(i, id.as_mut_ptr().cast(), id.len()) } {
            return None;
        }
        let value = CStr::from_bytes_until_nul(&id).ok()?.to_str().ok()?;
        let hash = value.strip_prefix("netbird:wg:")?;
        (hash.len() == 64
            && hash
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()))
        .then(|| value.to_owned())
    }

    // SAFETY: private Session exists only after successful login while the
    // global SDK permit is held. The pump and all SDK operations serialize.
    impl NetBirdSession for Session {
        // The pinned core reads readiness flags and the in-memory login
        // table. Identity hashing is local. No polling, IPC or sockets.
        const NONBLOCKING_PEER_READS: bool = true;

        fn poll(&mut self) {
            unsafe { netbird_poll() }
        }
        fn link_changed(&mut self, online: bool) {
            unsafe { netbird_link_changed(online) }
        }
        fn ready(&self) -> bool {
            unsafe { netbird_is_ready() == 1 && !netbird_recovering() }
        }
        fn address(&self) -> Option<Ipv4Addr> {
            unsafe { address(netbird_get_ip()) }
        }
        fn peer_count(&self) -> usize {
            unsafe { netbird_get_peer_count() }.max(0) as usize
        }
        fn peer(&self, index: usize) -> Option<(Ipv4Addr, String, String)> {
            let i = c_int::try_from(index).ok()?;
            let id = identity(i)?;
            let mut ip = [0u8; 64];
            let mut name = [0u8; 256];
            // Check identity on both sides of the separate SDK address read.
            if !unsafe {
                netbird_get_peer(
                    i,
                    ip.as_mut_ptr().cast(),
                    ip.len(),
                    name.as_mut_ptr().cast(),
                    name.len(),
                )
            } || identity(i)? != id
            {
                return None;
            }
            let ip = CStr::from_bytes_until_nul(&ip)
                .ok()?
                .to_str()
                .ok()?
                .parse()
                .ok()?;
            let name = CStr::from_bytes_until_nul(&name)
                .ok()?
                .to_string_lossy()
                .into_owned();
            Some((ip, id, name))
        }
        fn start_tcp(&mut self, ip: Ipv4Addr, base: u16) -> bool {
            let ip = CString::new(ip.to_string()).unwrap();
            unsafe { netbird_proxy_start(ip.as_ptr(), base) == 0 }
        }
        fn start_udp(&mut self, ip: Ipv4Addr) -> bool {
            let ip = CString::new(ip.to_string()).unwrap();
            unsafe { netbird_proxy_start_udp(ip.as_ptr()) == 0 }
        }
        fn map_port(&mut self, local: u16, remote: u16) {
            unsafe { netbird_proxy_map_port(local, remote) }
        }
        fn stop_udp(&mut self) {
            unsafe { netbird_proxy_stop_udp() }
        }
        fn stop_tcp(&mut self) {
            unsafe { netbird_proxy_stop() }
        }
    }

    impl Drop for Session {
        fn drop(&mut self) {
            // SAFETY: last session reference, after pump join and proxy teardown.
            unsafe { netbird_shutdown() }
        }
    }
}
