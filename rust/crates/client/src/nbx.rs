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

// A failed status probe can mean a temporarily stalled sysmodule. Retry
// independently of video presentation, with a 12-second lease on the other side.
fn renew_lease(
    mut query: impl FnMut() -> Option<Info>,
    mut publish: impl FnMut(Option<(Info, u32)>),
    mut cancelled: impl FnMut(u64) -> bool,
) {
    let mut retry = 250;
    let mut previous = None;
    while !cancelled(0) {
        let delay = if let Some(info) = query() {
            let drops = info
                .drops
                .wrapping_sub(previous.replace(info.drops).unwrap_or(info.drops));
            publish(Some((info, drops)));
            retry = 250;
            5000
        } else {
            publish(None);
            previous = None;
            let delay = retry;
            retry = (retry * 2).min(2000);
            delay
        };
        if cancelled(delay) {
            break;
        }
    }
}

pub(crate) fn join_finished<T>(workers: &mut Vec<std::thread::JoinHandle<T>>) {
    let mut i = 0;
    while i < workers.len() {
        if workers[i].is_finished() {
            let _ = workers.swap_remove(i).join();
        } else {
            i += 1;
        }
    }
}

// Only final process shutdown may wait for live service calls. On timeout
// leave every outstanding handle owned and let the shim exit the process.
pub(crate) fn finish_workers<T>(
    workers: &std::sync::Mutex<Vec<std::thread::JoinHandle<T>>>,
    deadline: std::time::Instant,
) -> bool {
    loop {
        let Ok(mut group) = workers.try_lock() else {
            return false;
        };
        join_finished(&mut group);
        if group.is_empty() {
            return true;
        }
        drop(group);
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        if remaining.is_zero() {
            return false;
        }
        std::thread::sleep(remaining.min(std::time::Duration::from_millis(2)));
    }
}

#[test]
fn destroy_keeps_blocked_workers_owned_and_can_be_repeated() {
    use std::{
        sync::{mpsc, Mutex},
        time::{Duration, Instant},
    };
    let (send, wait) = mpsc::channel();
    let workers = Mutex::new(vec![std::thread::spawn(move || {
        wait.recv_timeout(Duration::from_secs(5))
    })]);
    assert!(!finish_workers(&workers, Instant::now()));
    assert_eq!(workers.lock().unwrap().len(), 1);
    send.send(()).unwrap();
    assert!(finish_workers(
        &workers,
        Instant::now() + Duration::from_secs(2)
    ));
    assert!(finish_workers(&workers, Instant::now()));
}

#[test]
fn cleanup_only_joins_finished_workers() {
    use std::{
        sync::mpsc,
        thread,
        time::{Duration, Instant},
    };
    let (send, wait) = mpsc::channel();
    let mut workers = vec![thread::spawn(move || {
        let _ = wait.recv_timeout(Duration::from_secs(5));
    })];
    let deadline = Instant::now() + Duration::from_secs(4);
    for _ in 0..32 {
        workers.push(thread::spawn(|| {}));
        while !workers[1].is_finished() {
            assert!(Instant::now() < deadline);
            thread::yield_now();
        }
        join_finished(&mut workers);
        assert_eq!(workers.len(), 1);
    }
    send.send(()).unwrap();
    workers.pop().unwrap().join().unwrap();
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

    #[cfg(feature = "switch-private-tests")]
    static MATCHED: AtomicBool = AtomicBool::new(false);
    #[cfg(feature = "switch-private-tests")]
    pub(crate) fn matched() -> bool {
        MATCHED.load(Ordering::Acquire)
    }
    // Called on the authenticated app-list worker, never on the UI thread.
    #[cfg(feature = "switch-private-tests")]
    pub(crate) fn matches_peer(address: &str) -> bool {
        let Ok(ip) = address.parse::<Ipv4Addr>() else {
            return false;
        };
        let mut info = Info::default();
        unsafe { artemis_nbx_query(u32::from_ne_bytes(ip.octets()), false, &mut info) }
    }
    // Moonlight owns one connection at a time. Reset the native flag even
    // when startup fails before any sockets are created.
    pub(crate) struct BufferMode;
    impl BufferMode {
        pub(crate) fn start(enabled: bool, external: bool) -> Self {
            #[cfg(feature = "switch-private-tests")]
            MATCHED.store(external, Ordering::Release);
            unsafe { artemis_set_adaptive_buffer(adaptive(enabled, external)) };
            Self
        }
    }
    impl Drop for BufferMode {
        fn drop(&mut self) {
            #[cfg(feature = "switch-private-tests")]
            MATCHED.store(false, Ordering::Release);
            unsafe { artemis_set_adaptive_buffer(false) };
        }
    }

    // Horizon has no pthread_detach implementation. Retain handles until
    // join can reclaim their stacks without waiting for a live IPC call.
    static WORKERS: Mutex<Vec<std::thread::JoinHandle<()>>> = Mutex::new(Vec::new());
    pub(crate) fn finish_monitors(deadline: std::time::Instant) -> bool {
        finish_workers(&WORKERS, deadline)
    }

    pub(crate) fn reclaim_workers() {
        let mut workers = WORKERS.lock().unwrap_or_else(|e| e.into_inner());
        join_finished(&mut workers);
    }
    fn track(worker: std::thread::JoinHandle<()>) {
        WORKERS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(worker);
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
            reclaim_workers();
            if let Ok(worker) =
                std::thread::Builder::new()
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
                    })
            {
                track(worker);
            }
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

    pub(crate) struct Monitor {
        _stop: mpsc::Sender<()>,
        pub(crate) matched_at_setup: bool,
    }

    // Drop the sender to end monitoring. No join on the render or stream thread:
    // a service that stops replying must not block playback or shutdown.
    pub(crate) fn attach(
        address: &str,
        stream: &mut artemis_stream::StreamOptions,
        enabled: bool,
    ) -> Option<Monitor> {
        let ip = u32::from_ne_bytes(address.parse::<Ipv4Addr>().ok()?.octets());
        if BUSY.swap(true, Ordering::AcqRel) {
            return None;
        }
        let (stop, wait) = mpsc::channel();
        let (reply, first) = mpsc::channel();
        reclaim_workers();
        if let Ok(worker) = std::thread::Builder::new()
            .name("nbx-monitor".into())
            .spawn(move || {
                let mut info = Info::default();
                let mut matched = unsafe { artemis_nbx_query(ip, false, &mut info) };
                let _ = reply.send(matched.then_some(info));
                // A slow initial IPC reply must not disable monitoring for the session.
                // Only retry unmatched CGNAT destinations, never ordinary LAN streams.
                if !matched && (ip & 0xc0ff) == 0x4064 {
                    for ms in [250, 500, 1000, 2000, 2000, 2000] {
                        if !matches!(
                            wait.recv_timeout(Duration::from_millis(ms)),
                            Err(mpsc::RecvTimeoutError::Timeout)
                        ) {
                            break;
                        }
                        matched = unsafe { artemis_nbx_query(ip, false, &mut info) };
                        if matched {
                            break;
                        }
                    }
                }
                if matched && info.path != 4 {
                    renew_lease(
                        || unsafe { artemis_nbx_query(ip, true, &mut info) }.then_some(info),
                        |sample| {
                            if let Ok(mut slot) = SAMPLE.lock() {
                                *slot = sample;
                            }
                        },
                        |ms| {
                            !matches!(
                                wait.recv_timeout(Duration::from_millis(ms)),
                                Err(mpsc::RecvTimeoutError::Timeout)
                            )
                        },
                    );
                }
                if let Ok(mut slot) = SAMPLE.lock() {
                    *slot = None;
                }
                BUSY.store(false, Ordering::Release);
            })
        {
            track(worker);
        } else {
            BUSY.store(false, Ordering::Release);
            return None;
        }
        let info = first
            .recv_timeout(Duration::from_millis(120))
            .ok()
            .flatten();
        // The IPC heartbeat remains independent of socket and packet sizing.
        if let Some(size) = info.and_then(|i| packet_size(enabled, i, stream.packet_size)) {
            stream.packet_size = size;
            stream.network = 1; // STREAM_CFG_REMOTE preserves the chosen size.
        }
        Some(Monitor {
            _stop: stop,
            matched_at_setup: info.is_some(),
        })
    }

    pub(crate) fn report() -> Option<String> {
        let (info, drops) = SAMPLE.try_lock().ok()?.take()?;
        let path = match info.path {
            1 => "direct",
            2 => "relay",
            _ => "pending",
        };
        Some(format!(
            "Mesh Network VPN {path} mtu={} overlay_queue_peak_B={} overlay_drops={drops}",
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

#[test]
fn lease_retries_immediately_then_backs_off_and_recovers() {
    let mut attempts = [
        Some(10),
        None,
        None,
        None,
        None,
        None,
        Some(30),
        Some(33),
        None,
    ]
    .into_iter();
    let mut delays = Vec::new();
    let mut samples = Vec::new();
    renew_lease(
        || {
            attempts.next().unwrap().map(|drops| Info {
                drops,
                ..Default::default()
            })
        },
        |s| samples.push(s.map(|(_, d)| d)),
        |ms| {
            if ms != 0 {
                delays.push(ms);
            }
            delays.len() == 9
        },
    );
    assert_eq!(delays, [5000, 250, 500, 1000, 2000, 2000, 5000, 5000, 250]);
    assert_eq!(
        samples,
        [
            Some(0),
            None,
            None,
            None,
            None,
            None,
            Some(0),
            Some(3),
            None
        ]
    );
    renew_lease(|| panic!("cancelled"), |_| panic!("cancelled"), |_| true);
}
