//! common-c issues all three UDP SETUP callbacks synchronously inside
//! ArtemisStartConnection on the stream owner thread. Other threads have
//! no authority to map ports, even while a second connection is starting.
use crate::{ports::LOOPBACK, Lease, RouteError};
use std::{cell::RefCell, marker::PhantomData, rc::Rc, sync::Arc};

enum Binding {
    Direct(String),
    Usb(u16),
    Tunnel(Arc<Lease>),
}

thread_local! {
    static OWNER: RefCell<Option<Binding>> = const { RefCell::new(None) };
}

/// Install after negotiation and before Startup::connect on its owner thread.
/// Declare this guard before the stream so error paths drop the stream first.
/// The guard cannot move to another thread or outlive its lease.
#[must_use = "dropping this guard unbinds the stream's UDP listeners"]
pub struct StreamPorts(PhantomData<Rc<()>>);

impl StreamPorts {
    /// Explicit direct sessions accept only the address passed to common-c.
    pub fn direct(address: &str) -> Result<Self, RouteError> {
        if address.is_empty() || address.contains('\0') {
            return Err(RouteError::InvalidTarget);
        }
        Self::install(Binding::Direct(address.to_owned()))
    }

    /// The USB relay mirrors a fixed GameStream port plan on loopback.
    pub fn usb(http: u16) -> Result<Self, RouteError> {
        if !(1029..=65514).contains(&http) {
            return Err(RouteError::InvalidTarget);
        }
        Self::install(Binding::Usb(http))
    }

    /// Keep the exact route token, including across same-address reconnects.
    pub fn tunnel(lease: Arc<Lease>) -> Result<Self, RouteError> {
        lease.check_stream_ready()?;
        Self::install(Binding::Tunnel(lease))
    }

    fn install(binding: Binding) -> Result<Self, RouteError> {
        OWNER.with(|owner| {
            let mut current = owner.try_borrow_mut().map_err(|_| RouteError::Stale)?;
            if current.is_some() {
                return Err(RouteError::Refused("Stream owner already bound".into()));
            }
            *current = Some(binding);
            Ok(Self(PhantomData))
        })
    }

    /// Map a negotiated audio, video or control port. A zero advertisement
    /// means the host omitted the port. Only a direct binding can pass an
    /// external address through. A failed tunnel always returns an error.
    pub fn resolve(address: &str, local: u16, remote: u16) -> Result<u16, RouteError> {
        if !matches!(local, 47998..=48000) {
            return Err(RouteError::InvalidTarget);
        }
        OWNER
            .try_with(|owner| {
                // Reject reentrant callbacks before attempting another SDK lock.
                let current = owner.try_borrow_mut().map_err(|_| RouteError::Stale)?;
                match current.as_ref().ok_or(RouteError::Stale)? {
                    Binding::Direct(host) if host == address => {
                        Ok(if remote == 0 { local } else { remote })
                    }
                    Binding::Usb(http) if address == LOOPBACK => {
                        let expected = crate::ports::offset_port(*http, local);
                        if remote != 0 && remote != expected {
                            return Err(RouteError::InvalidTarget);
                        }
                        Ok(expected)
                    }
                    Binding::Tunnel(lease) if address == LOOPBACK => {
                        lease.proxy_udp_port(address, local, remote)
                    }
                    _ => Err(RouteError::InvalidTarget),
                }
            })
            .map_err(|_| RouteError::Stale)?
    }
}

impl Drop for StreamPorts {
    fn drop(&mut self) {
        // Releasing the final lease may stop SDK listeners. End the TLS
        // borrow before calling into provider teardown.
        let _ = OWNER.try_with(|owner| owner.take());
    }
}

#[cfg(all(feature = "test-switch-rtsp", not(target_os = "horizon")))]
static SETUP: std::sync::Mutex<Vec<[u16; 3]>> = std::sync::Mutex::new(Vec::new());

#[cfg(all(feature = "test-switch-rtsp", not(target_os = "horizon")))]
impl StreamPorts {
    /// Drain actual common-c calls, excluding direct tests of resolve().
    pub fn take_test_setup() -> Vec<[u16; 3]> {
        std::mem::take(&mut *SETUP.lock().unwrap())
    }
}

#[cfg(any(
    test,
    all(feature = "test-switch-rtsp", not(target_os = "horizon")),
    all(
        target_os = "horizon",
        target_arch = "aarch64",
        any(
            feature = "switch-wireguard",
            feature = "switch-netbird",
            feature = "switch-stream-ports"
        )
    )
))]
#[allow(unsafe_code)]
mod callback {
    use super::StreamPorts;
    #[cfg(all(feature = "test-switch-rtsp", not(target_os = "horizon")))]
    use super::SETUP;
    use std::ffi::{c_char, CStr};

    // SAFETY: common-c supplies the live, NUL-terminated serverInfo->address
    // during SETUP. No pointer escapes this call. The staged RTSP client
    // treats zero as a fatal handshake error before any port is used.
    #[cfg_attr(not(test), no_mangle)]
    unsafe extern "C" fn artemis_proxy_udp_port(
        address: *const c_char,
        local: u16,
        remote: u16,
    ) -> u16 {
        if address.is_null() {
            return 0;
        }
        std::panic::catch_unwind(|| {
            let Ok(host) = unsafe { CStr::from_ptr(address) }.to_str() else {
                return 0;
            };
            let mapped = StreamPorts::resolve(host, local, remote).unwrap_or(0);
            #[cfg(all(feature = "test-switch-rtsp", not(target_os = "horizon")))]
            {
                // One record is expected between RTSP requests. Keep one
                // extra to detect duplicate calls without unbounded storage.
                let mut setup = SETUP.lock().unwrap();
                if setup.len() < 2 {
                    setup.push([local, remote, mapped]);
                }
            }
            mapped
        })
        .unwrap_or(0)
    }

    #[test]
    fn usb_setup_uses_only_the_corresponding_loopback_lanes() {
        assert!(StreamPorts::usb(65515).is_err());
        let ip = c"127.0.0.1".as_ptr();
        for http in [47989, 48589] {
            let _guard = StreamPorts::usb(http).unwrap();
            for (local, delta) in [(47998, 9), (47999, 10), (48000, 11)] {
                let port = http + delta;
                // SAFETY: both addresses are static C strings.
                unsafe {
                    assert_eq!(artemis_proxy_udp_port(ip, local, 0), port);
                    assert_eq!(artemis_proxy_udp_port(ip, local, port), port);
                    assert_eq!(artemis_proxy_udp_port(ip, local, port + 1), 0);
                    assert_eq!(
                        artemis_proxy_udp_port(c"192.0.2.1".as_ptr(), local, port),
                        0
                    );
                }
            }
        }
        assert!(StreamPorts::resolve("127.0.0.1", 47998, 0).is_err());
    }

    #[test]
    fn abi_rejects_missing_binding_bad_input_and_unexpected_addresses() {
        let ip = c"192.0.2.1".as_ptr();
        // SAFETY: null is explicitly handled. All other inputs are static C strings.
        unsafe {
            assert_eq!(artemis_proxy_udp_port(ip, 48000, 52001), 0);
            let _direct = StreamPorts::direct("192.0.2.1").unwrap();
            assert_eq!(artemis_proxy_udp_port(std::ptr::null(), 48000, 52001), 0);
            assert_eq!(artemis_proxy_udp_port(c"\xff".as_ptr(), 48000, 52001), 0);
            assert_eq!(
                artemis_proxy_udp_port(c"127.0.0.1".as_ptr(), 48000, 52001),
                0
            );
            assert_eq!(artemis_proxy_udp_port(ip, 0, 52001), 0);
            assert_eq!(artemis_proxy_udp_port(ip, 48000, 52001), 52001);
            assert_eq!(artemis_proxy_udp_port(ip, 47998, 0), 47998);
        }
        // SAFETY: the address has static storage.
        assert_eq!(unsafe { artemis_proxy_udp_port(ip, 48000, 52001) }, 0);
    }
}
