//! NetBird NX intercepts normal sockets. Never create a second VPN or translate ports.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Info {
    path: u32,
    mtu: u32,
    peak_bytes: u32,
    drops: u32,
}

fn adaptive(enabled: bool, external_nx: bool) -> bool {
    enabled && external_nx
}

fn packet_size(enabled: bool, info: Info, requested: i32) -> Option<i32> {
    if !enabled {
        return None;
    }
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
        fn artemis_nx_available() -> bool;
        fn artemis_set_adaptive_buffer(enabled: bool);
        fn artemis_nbx_query(ip: u32, playing: bool, info: *mut Info) -> bool;
    }
    /// Called on the host connection worker, never from a display frame.
    pub(crate) fn tailscale_routes(ip: Ipv4Addr) -> bool {
        let mut info = Info::default();
        // SAFETY: the native query writes one Info synchronously. Path 4 is
        // exclusive to connected, routing Tailscale NX and excludes our own IP.
        let found = unsafe { artemis_nbx_query(u32::from_ne_bytes(ip.octets()), false, &mut info) };
        found && info.path == 4
    }

    // Moonlight owns one connection at a time. Reset the native flag even
    // when startup fails before any sockets are created.
    pub(crate) struct BufferMode;
    impl BufferMode {
        pub(crate) fn start(enabled: bool, external: bool) -> Self {
            unsafe { artemis_set_adaptive_buffer(adaptive(enabled, external)) };
            Self
        }
    }
    impl Drop for BufferMode {
        fn drop(&mut self) {
            unsafe { artemis_set_adaptive_buffer(false) };
        }
    }

    // Never wait on system IPC from a UI frame. A blocked or exited
    // worker loses its positive result after two missed refreshes.
    pub(crate) struct Availability {
        stop: mpsc::Sender<()>,
        result: std::sync::Arc<Mutex<Option<std::time::Instant>>>,
    }

    impl Availability {
        pub(crate) fn watch() -> Self {
            let (stop, wait) = mpsc::channel();
            let result = std::sync::Arc::new(Mutex::new(None));
            let sample = result.clone();
            let _ = std::thread::Builder::new()
                .name("nx-status".into())
                .spawn(move || loop {
                    let ready = unsafe { artemis_nx_available() };
                    if let Ok(mut value) = sample.lock() {
                        *value = ready.then(std::time::Instant::now);
                    }
                    if !matches!(
                        wait.recv_timeout(Duration::from_secs(2)),
                        Err(mpsc::RecvTimeoutError::Timeout)
                    ) {
                        break;
                    }
                });
            Self { stop, result }
        }

        pub(crate) fn ready(&self) -> bool {
            self.result.try_lock().ok().is_some_and(|sample| {
                sample.is_some_and(|at| at.elapsed() < Duration::from_secs(5))
            })
        }
    }
    impl Drop for Availability {
        fn drop(&mut self) {
            let _ = self.stop.send(());
        }
    }

    static BUSY: AtomicBool = AtomicBool::new(false);
    static SAMPLE: Mutex<Option<(Info, u32)>> = Mutex::new(None);

    // Drop the sender to end monitoring. No join on the render or stream thread:
    // a service that stops replying must not block playback or shutdown.
    pub(crate) fn attach(
        address: &str,
        stream: &mut artemis_stream::StreamOptions,
        enabled: bool,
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
        // The IPC heartbeat remains independent of socket and packet sizing.
        if let Some(size) = packet_size(enabled, info, stream.packet_size) {
            stream.packet_size = size;
            stream.network = 1; // STREAM_CFG_REMOTE preserves the chosen size.
        }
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
    assert_eq!(packet_size(true, info, 1392), None);
    info.path = 1;
    assert_eq!(packet_size(true, info, 1392), Some(1200));
    assert_eq!(packet_size(true, info, 960), Some(960));
    for path in [2, 3] {
        info.path = path;
        assert_eq!(packet_size(true, info, 1392), Some(1024));
    }
    for path in 0..=4 {
        info.path = path;
        assert_eq!(packet_size(false, info, 1392), None);
    }
    assert_eq!(packet_size(true, info, 1392), None);
    info.path = 1;
    info.mtu = 40;
    assert_eq!(packet_size(true, info, 1392), None);
}

#[test]
fn adaptive_requires_external_nx_and_profile() {
    assert!(!adaptive(true, false));
    assert!(!adaptive(false, false));
    assert!(adaptive(true, true));
    assert!(!adaptive(false, true));
}
