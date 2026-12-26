//! Aria Link is a temporary route. Only the routing hint is saved.
//! A new nonce requires fresh sockets, including for a previously paired PC.
use crate::{address::Address, control::Result};
use aria_usb_link::{Device, Link, MAX};
use artemis_discovery::DiscoveryCandidate;
use std::sync::Mutex;

#[cfg(any(test, target_os = "horizon"))]
pub(crate) const TEST_HOME: &str = "sdmc:/switch/AriaNX-USB-Test";

/// Only a direct, single-argument launch of the separate test NRO opts in.
/// libnx packs a trailing NUL for every argument. Never derive a directory
/// from a supplied path or accept a profile selector from a shortcut.
#[cfg(any(test, target_os = "horizon"))]
pub(crate) fn test_profile(args: &[u8]) -> Option<&'static str> {
    match args.strip_prefix(b"sdmc:").unwrap_or(args) {
        b"/switch/AriaNX-USB-Test/AriaNX-USB-Test.nro\0" => Some(TEST_HOME),
        _ => None,
    }
}

// Keep the last socket failure visible until the next successful exchange or stop.
static SESSION: Mutex<std::result::Result<Option<Link>, i32>> = Mutex::new(Ok(None));
static DEVICE: Mutex<Option<Device>> = Mutex::new(None);

pub(crate) fn active() -> Option<Link> {
    SESSION.lock().unwrap().as_ref().ok().copied().flatten()
}

#[cfg(target_os = "horizon")]
pub(crate) fn status() -> (u32, u32) {
    match *SESSION.lock().unwrap() {
        Ok(live) => (live.map_or(0, |l| l.base.into()), 0),
        Err(errno) => (0, errno as u32),
    }
}

pub(crate) fn resolve(a: &Address, live: Option<Link>) -> Result<Option<Link>> {
    let name = a.host().trim_end_matches('.').to_ascii_lowercase();
    if !name.starts_with("usb-") || !name.ends_with(".invalid") {
        return Ok(None);
    }
    match live {
        Some(l) if l.name() == name && l.base == a.http_port() => Ok(Some(l)),
        _ => {
            Err("USB host offline. Open Aria Link on the PC and start the USB display link.".into())
        }
    }
}
pub(crate) fn current(link: Link, live: Option<Link>) -> bool {
    live == Some(link)
}
pub(crate) enum Service {
    Http(u16),
    Https(u16),
    Rtsp(u16),
}

impl Service {
    pub(crate) fn matches(self, link: Link) -> bool {
        let [http, https, rtsp] = artemis_remote::ports::tcp_ports(link.base);
        match self {
            Self::Http(port) => port == http,
            Self::Https(port) => port == https,
            Self::Rtsp(port) => port == rtsp,
        }
    }
}

pub(crate) fn candidate() -> Option<DiscoveryCandidate> {
    let link = active()?;
    let target = artemis_remote::ports::target_key(&link.name(), Some(link.base));
    let mut c = DiscoveryCandidate::direct(target);
    c.display_name = "Aria Link".into();
    c.priority = -2;
    Some(c)
}

// Called from the single libnx worker. Never lock the socket state from the UI.
#[no_mangle]
extern "C" fn artemis_link_reset() {
    *SESSION.lock().unwrap() = Ok(None);
    *DEVICE.lock().unwrap() = None;
}

#[no_mangle]
unsafe extern "C" fn artemis_link_exchange(bytes: *const u8, len: usize, reply: *mut u8) -> usize {
    if bytes.is_null() || reply.is_null() || len > MAX {
        return 0;
    }
    // SAFETY: bulk.c supplies non-overlapping static buffers after OUT completion
    // and before submitting IN. Neither reference escapes this call.
    let data = unsafe { std::slice::from_raw_parts(bytes, len) };
    let out = unsafe { std::slice::from_raw_parts_mut(reply, MAX) };
    let mut device = DEVICE.lock().unwrap();
    let d = device.get_or_insert_with(Device::default);
    match d.exchange(data, out) {
        Ok(n) => {
            *SESSION.lock().unwrap() = Ok(d.link());
            n
        }
        Err(e) => {
            *SESSION.lock().unwrap() = Err(e.raw_os_error().unwrap_or(0));
            d.reset();
            0
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_direct_usb_test_nro_selects_a_separate_profile() {
        let path = "/switch/AriaNX-USB-Test/AriaNX-USB-Test.nro";
        for prefix in ["sdmc:", ""] {
            assert_eq!(
                test_profile(format!("{prefix}{path}\0").as_bytes()),
                Some("sdmc:/switch/AriaNX-USB-Test")
            );
        }
        for args in [
            "",
            path,
            "/switch/AriaNX/AriaNX.nro\0",
            "/switch/AriaNX/AriaNX-USB-Test.nro\0",
            "/switch/AriaNX-USB-Test/AriaNX.nro\0",
            "/switch/AriaNX-USB-Test/AriaNX-USB-Test.nro.bak\0",
            "/switch/AriaNX-USB-Test/arianx-usb-test.nro\0",
            "/switch/AriaNX/../AriaNX-USB-Test/AriaNX-USB-Test.nro\0",
            "/switch//AriaNX-USB-Test/AriaNX-USB-Test.nro\0",
            "other:/switch/AriaNX-USB-Test/AriaNX-USB-Test.nro\0",
            "/switch/AriaNX/AriaNX.nro\0/switch/AriaNX-USB-Test/AriaNX-USB-Test.nro\0",
            "/switch/AriaNX-USB-Test/AriaNX-USB-Test.nro\0--profile=other\0",
        ] {
            assert_eq!(test_profile(args.as_bytes()), None, "{args:?}");
        }
    }

    #[test]
    fn route_is_scoped_to_a_live_cable_session() {
        let link = Link {
            nonce: 2,
            peer: 33,
            base: 47989,
        };
        let a: Address = link.name().parse().unwrap();
        assert!(resolve(&a, None).is_err());
        assert_eq!(resolve(&a, Some(link)).unwrap(), Some(link));
        let wrong: Address = format!("{}:47990", link.name()).parse().unwrap();
        assert!(resolve(&wrong, Some(link)).is_err());
        assert_eq!(
            resolve(&"pc.local".parse().unwrap(), Some(link)).unwrap(),
            None
        );
        assert!(!current(link, Some(Link { nonce: 3, ..link })));
        assert!(!current(link, None));
        assert!(current(link, Some(link)));
    }

    #[test]
    fn mapped_tcp_services_cannot_be_interchanged() {
        for base in [47989, 48589] {
            let link = Link {
                nonce: 2,
                peer: 33,
                base,
            };
            for port in [base, base - 5, base + 21, base + 1, 22] {
                assert_eq!(Service::Http(port).matches(link), port == base);
                assert_eq!(Service::Https(port).matches(link), port == base - 5);
                assert_eq!(Service::Rtsp(port).matches(link), port == base + 21);
            }
        }
    }
}
