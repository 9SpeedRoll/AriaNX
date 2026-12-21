//! NetBird NX intercepts normal sockets. Never create a second VPN or translate ports.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Info {
    path: u32,
    mtu: u32,
    peak_bytes: u32,
    drops: u32,
}

fn adaptive(enabled: bool, provider: artemis_remote::ProviderId, external: bool) -> bool {
    use artemis_remote::ProviderId::*;
    enabled
        && match provider {
            NetBird | Tailscale => true,
            Off => external,
            WireGuard => false,
        }
}

fn packet_size(info: Info, requested: i32) -> Option<i32> {
    // Leave space for IP, UDP and stream headers. Relay and pending paths
    // use the same conservative ceiling as the built-in NetBird provider.
    let ceiling = match info.path {
        1 => 1200,
        2 | 3 => 1024,
        _ => return None,
    };
    let payload = info.mtu.checked_sub(80)? & !15;
    (payload >= 256).then(|| requested.min(payload.min(ceiling) as i32))
}

#[cfg(all(target_os = "horizon", feature = "switch-media"))]
mod live {
    use super::*;
    use std::{
        net::Ipv4Addr,
        sync::{
            atomic::{AtomicBool, Ordering},
            mpsc, Mutex,
        },
        time::Duration,
    };

    extern "C" {
        fn artemis_set_adaptive_buffer(enabled: bool);
        fn artemis_nbx_query(ip: u32, playing: bool, info: *mut Info) -> bool;
    }
    // Moonlight owns one connection at a time. Reset the native flag even
    // when startup fails before any sockets are created.
    pub(crate) struct BufferMode;
    impl BufferMode {
        pub(crate) fn start(
            enabled: bool,
            provider: artemis_remote::ProviderId,
            external: bool,
        ) -> Self {
            unsafe { artemis_set_adaptive_buffer(adaptive(enabled, provider, external)) };
            Self
        }
    }
    impl Drop for BufferMode {
        fn drop(&mut self) {
            unsafe { artemis_set_adaptive_buffer(false) };
        }
    }

    static BUSY: AtomicBool = AtomicBool::new(false);
    static SAMPLE: Mutex<Option<(Info, u32)>> = Mutex::new(None);

    // Drop the sender to end monitoring. No join on the render or stream thread:
    // a service that stops replying must not block playback or shutdown.
    pub(crate) fn attach(
        address: &str,
        stream: &mut artemis_stream::StreamOptions,
    ) -> Option<mpsc::Sender<()>> {
        let ip = u32::from_ne_bytes(address.parse::<Ipv4Addr>().ok()?.octets());
        if BUSY.swap(true, Ordering::AcqRel) {
            return None;
        }
        let (stop, wait) = mpsc::channel();
        let (reply, first) = mpsc::channel();
        if std::thread::Builder::new()
            .name("nbx-monitor".into())
            .spawn(move || {
                let mut info = Info::default();
                if unsafe { artemis_nbx_query(ip, false, &mut info) }
                    && reply.send(info).is_ok()
                    && info.path != 4
                {
                    let mut previous = info.drops;
                    while let Err(mpsc::RecvTimeoutError::Timeout) =
                        wait.recv_timeout(Duration::from_secs(5))
                    {
                        if !unsafe { artemis_nbx_query(ip, true, &mut info) } {
                            break;
                        }
                        if let Ok(mut slot) = SAMPLE.lock() {
                            *slot = Some((info, info.drops.wrapping_sub(previous)));
                        }
                        previous = info.drops;
                    }
                }
                if let Ok(mut slot) = SAMPLE.lock() {
                    *slot = None;
                }
                BUSY.store(false, Ordering::Release);
            })
            .is_err()
        {
            BUSY.store(false, Ordering::Release);
            return None;
        }
        let info = first.recv_timeout(Duration::from_millis(120)).ok()?;
        // External Tailscale NX v3 has no path/MTU command. Keep the
        // negotiated packet size and use only the buffer policy.
        if info.path == 4 {
            return Some(stop);
        }
        stream.packet_size = packet_size(info, stream.packet_size)?;
        stream.network = 1; // STREAM_CFG_REMOTE; AUTO would replace the chosen size.
        Some(stop)
    }

    pub(crate) fn report() -> Option<String> {
        let (info, drops) = SAMPLE.try_lock().ok()?.take()?;
        let path = match info.path {
            1 => "direct",
            2 => "relay",
            _ => "pending",
        };
        Some(format!(
            "NetBird NX {path} mtu={} overlay_queue_peak_B={} overlay_drops={drops}",
            info.mtu, info.peak_bytes
        ))
    }
}
#[cfg(all(target_os = "horizon", feature = "switch-media"))]
pub(crate) use live::*;

#[test]
fn packet_limits() {
    let mut info = Info {
        mtu: 1280,
        ..Default::default()
    };
    assert_eq!(packet_size(info, 1392), None);
    info.path = 1;
    assert_eq!(packet_size(info, 1392), Some(1200));
    assert_eq!(packet_size(info, 960), Some(960));
    for path in [2, 3] {
        info.path = path;
        assert_eq!(packet_size(info, 1392), Some(1024));
    }
    info.mtu = 40;
    assert_eq!(packet_size(info, 1392), None);
}

#[test]
fn adaptive_requires_matching_provider_and_profile() {
    use artemis_remote::ProviderId::*;
    for provider in [NetBird, Tailscale] {
        assert!(adaptive(true, provider, false));
        assert!(!adaptive(false, provider, false));
    }
    assert!(!adaptive(true, WireGuard, false));
    assert!(!adaptive(true, Off, false));
    assert!(adaptive(true, Off, true));
    assert!(!adaptive(false, Off, true));
}
