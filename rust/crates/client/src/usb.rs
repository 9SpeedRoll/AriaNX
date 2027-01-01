//! Aria Link is a temporary route. Only the routing hint is saved.
//! A new nonce requires fresh sockets, including for a previously paired PC.
use crate::{address::Address, control::Result};
use aria_usb_link::{Device, Link, TcpStats, UdpStats, MAX};
use artemis_discovery::DiscoveryCandidate;
use std::sync::Mutex;

#[cfg(any(test, target_os = "horizon"))]
pub(crate) const TEST_HOME: &str = "sdmc:/switch/AriaNX-USB-Test";

#[cfg(any(test, target_os = "horizon"))]
pub(crate) fn restartable(values: &[u32; 16]) -> bool {
    // Bulk only. Never replace a live, draining or failed worker.
    values[15] == 1 && values[14] == 1 && values[6] == 0
}

#[cfg(target_os = "horizon")]
pub(crate) fn restart_after_wake() {
    unsafe extern "C" {
        fn artemis_usb_status(values: *mut u32);
        fn artemis_usb_start();
    }
    let mut values = [0; 16];
    // SAFETY: the UI thread owns the probe and native start reaps before reuse.
    unsafe {
        artemis_usb_status(values.as_mut_ptr());
        if restartable(&values) {
            artemis_usb_start();
        }
    }
}

#[test]
fn only_cleanly_stopped_bulk_can_restart() {
    for (kind, state, error, expected) in [
        (1, 1, 0, true),
        (1, 0, 0, false),
        (1, 2, 0, false),
        (1, 1, 1, false),
        (0, 1, 0, false),
    ] {
        let mut values = [0; 16];
        values[15] = kind;
        values[14] = state;
        values[6] = error;
        assert_eq!(restartable(&values), expected);
    }
}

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
static DEVICE: Mutex<Option<Relay>> = Mutex::new(None);

#[derive(Default)]
struct Relay {
    device: Device,
    failure: Option<TcpStats>,
    failure_udp: Option<UdpStats>,
}

pub(crate) fn tcp_diagnostics() -> String {
    // Never wait on a socket operation. Copy only counters before formatting.
    let stats = match DEVICE.try_lock() {
        Ok(state) => match state.as_ref() {
            Some(relay) => relay.failure.unwrap_or_else(|| relay.device.tcp_stats()),
            None => return "TCP off".into(),
        },
        Err(_) => return "TCP busy".into(),
    };
    // A = accepted sockets, R = bytes read from the client, W = bytes written
    // back to it, X = resets. Leave room for the request in the 74-char notice.
    let counts = format!(
        "A{} R{} W{} X{}",
        stats.accepted, stats.read_bytes, stats.written_bytes, stats.resets
    );
    if stats.last_stage.is_empty() {
        counts
    } else {
        format!("{counts} {} {}", stats.last_stage, stats.last_errno)
    }
}

#[allow(dead_code)]
pub(crate) fn udp_stats() -> Option<UdpStats> {
    DEVICE.try_lock().ok().and_then(|state| {
        state.as_ref().map(|relay| {
            relay
                .failure_udp
                .unwrap_or_else(|| relay.device.udp_stats())
        })
    })
}

#[allow(dead_code)]
pub(crate) fn udp_diagnostics() -> String {
    // Never wait on a socket operation. Copy only counters before formatting.
    let stats = match DEVICE.try_lock() {
        Ok(state) => match state.as_ref() {
            Some(relay) => relay
                .failure_udp
                .unwrap_or_else(|| relay.device.udp_stats()),
            None => return "UDP off".into(),
        },
        Err(_) => return "UDP busy".into(),
    };
    format!(
        "S{} B{}({}/{}) D{} G{} NP{} RB{} SB{}",
        stats.sent_datagrams,
        stats.batched_sends,
        stats.batched_datagrams,
        stats.max_batch,
        stats.drop_total(),
        stats.video_rtp_gaps,
        stats.dropped_no_peer,
        stats.video_rcvbuf / 1024,
        stats.video_sndbuf / 1024,
    )
}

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

// Called from the single libnx worker. Never wait on the socket state from the UI.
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
    let relay = device.get_or_insert_with(Relay::default);
    match relay.device.exchange(data, out) {
        Ok(n) => {
            relay.failure = None;
            relay.failure_udp = None;
            *SESSION.lock().unwrap() = Ok(relay.device.link());
            n
        }
        Err(e) => {
            let errno = e.raw_os_error().unwrap_or(0);
            // reset() closes all sockets and discards the listener failure.
            // Ignore follow-up frames for a session that already failed.
            relay.failure.get_or_insert_with(|| {
                let mut stats = relay.device.tcp_stats();
                if stats.last_stage.is_empty() {
                    stats.last_stage = "link";
                    stats.last_errno = errno;
                }
                stats
            });
            relay
                .failure_udp
                .get_or_insert_with(|| relay.device.udp_stats());
            *SESSION.lock().unwrap() = Err(errno);
            relay.device.reset();
            0
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diagnostics_never_wait_and_preserve_counters_until_stop() {
        {
            let mut state = DEVICE.lock().unwrap();
            *state = Some(Relay {
                failure: Some(TcpStats {
                    accepted: 1,
                    read_bytes: 64,
                    written_bytes: 23,
                    resets: 1,
                    last_stage: "read",
                    last_errno: 35,
                    ..Default::default()
                }),
                ..Default::default()
            });
            assert_eq!(tcp_diagnostics(), "TCP busy");
        }
        let mut reply = vec![0; MAX];
        // SAFETY: valid disjoint buffers. A truncated frame cannot open sockets.
        let n = unsafe { artemis_link_exchange([0u8].as_ptr(), 1, reply.as_mut_ptr()) };
        assert_eq!(n, 0);
        assert_eq!(tcp_diagnostics(), "A1 R64 W23 X1 read 35");
        assert!(udp_diagnostics().starts_with("S0 B0(0/0) D0 G0 NP0"));
        artemis_link_reset();
        assert_eq!(tcp_diagnostics(), "TCP off");
        assert_eq!(udp_diagnostics(), "UDP off");
    }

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
