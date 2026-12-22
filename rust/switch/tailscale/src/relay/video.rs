//! Media and control attach before the first outbound packet. Only a live
//! built-in relay owning the negotiated port can accept that attachment.
use crate::{lane::Signal, udp::Stats};
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::time::Duration;

const CAP: usize = 256;
const SIZE: usize = 2048;

#[cfg(all(test, not(target_os = "horizon")))]
mod contention;

struct Ring {
    bytes: Vec<u8>,
    sizes: [u16; CAP],
    head: usize,
    len: usize,
    stopped: bool,
}
impl Ring {
    fn allocate(size: usize) -> Option<Self> {
        let mut bytes = Vec::new();
        bytes.try_reserve_exact(size).ok()?;
        bytes.resize(size, 0);
        Some(Self {
            bytes,
            sizes: [0; CAP],
            head: 0,
            len: 0,
            stopped: false,
        })
    }
}
pub(super) struct Inbox {
    client: u16,
    kind: u8,
    stride: usize,
    outgoing: Mutex<Ring>,
    state: Mutex<Ring>,
    ready: Condvar,
    // ENet only. RTP pings can wait for the next worker turn.
    wake: Option<Arc<dyn Signal>>,
}

#[derive(Default)]
struct Slot {
    wake: Option<Arc<dyn Signal>>,
    live: Weak<Inbox>,
    // Keep a closed ENet sender alive until the worker takes its final batch.
    closing: Option<Arc<Inbox>>,
}
type Link = Mutex<Slot>;
static PORTS: Mutex<Vec<(u16, Arc<Link>)>> = Mutex::new(Vec::new());

pub(super) struct Port(Arc<Link>);
impl Port {
    #[cfg(test)]
    pub(super) fn register(port: u16) -> Self {
        Self::with_wake(port, None)
    }

    pub(super) fn with_wake(port: u16, wake: Option<Arc<dyn Signal>>) -> Self {
        let link = Arc::new(Mutex::new(Slot {
            wake,
            ..Slot::default()
        }));
        PORTS.lock().unwrap().push((port, link.clone()));
        Self(link)
    }

    // Once per drain, outside the per-packet loop.
    pub(super) fn receiver(&self, client: u16) -> Option<Arc<Inbox>> {
        self.0
            .lock()
            .unwrap()
            .live
            .upgrade()
            .filter(|q| q.client == client)
    }

    pub(super) fn sender(&self) -> Option<Arc<Inbox>> {
        let mut slot = self.0.lock().unwrap();
        slot.closing
            .take()
            .or_else(|| slot.live.upgrade().filter(|q| q.client == 0))
    }

    /// Only queued ENet work. Leaves pings and received media to the worker.
    pub(super) fn control(&self) -> Option<Arc<Inbox>> {
        let mut slot = self.0.lock().unwrap();
        if slot.closing.is_some() {
            return slot.closing.take();
        }
        slot.live.upgrade().filter(|q| q.kind == 3)
    }

    pub(super) fn stop_control(&self) -> Option<Arc<Inbox>> {
        let q = self.sender().filter(|q| q.kind == 3)?;
        q.outgoing.lock().unwrap().stopped = true;
        Some(q)
    }

    pub(super) fn native(&self) -> Option<Arc<Inbox>> {
        self.receiver(0)
    }
}

impl Drop for Port {
    fn drop(&mut self) {
        PORTS
            .lock()
            .unwrap()
            .retain(|(_, link)| !Arc::ptr_eq(link, &self.0));
        if let Some(q) = self.0.lock().unwrap().live.upgrade() {
            q.outgoing.lock().unwrap().stopped = true;
            q.state.lock().unwrap().stopped = true;
            q.ready.notify_one();
        }
    }
}

impl Inbox {
    pub(super) fn drain(
        &self,
        net: &mut super::Netstack,
        overlay: super::SockId,
        remote: super::SocketAddr,
        buf: &mut [u8],
        stats: &mut Stats,
    ) {
        for _ in 0..crate::udp::DRAIN {
            match net.udp_recv_timed(overlay, buf) {
                Ok((n, src, queued)) if src == remote => self.push(&buf[..n], queued, stats),
                Ok(_) => stats.counters.unexpected_source += 1,
                Err(super::NetError::WouldBlock) => return,
                Err(_) => {
                    stats.counters.forward_errors += 1;
                    return;
                }
            }
        }
        stats.counters.full_drains += 1;
    }

    fn open(port: u16, client: u16) -> Option<Arc<Self>> {
        Self::attach(port, client, 0)
    }

    fn attach(port: u16, client: u16, kind: u8) -> Option<Arc<Self>> {
        let ports = PORTS.lock().unwrap();
        let (_, link) = ports.iter().find(|(p, _)| *p == port)?;
        let mut slot = link.lock().unwrap();
        if slot.live.upgrade().is_some() || (client == 0) != (kind != 0) || kind > 3 {
            return None;
        }
        let stride = if kind == 3 { 4096 } else { SIZE };
        let capacity = if kind == 3 { 64 } else { CAP };
        // Only ENet needs a burst of upstream datagrams. RTP sends pings.
        let outbound = match kind {
            0 => 0,
            3 => 64,
            _ => 16,
        };
        let q = Arc::new(Self {
            client,
            kind,
            stride,
            outgoing: Mutex::new(Ring::allocate(stride * outbound)?),
            state: Mutex::new(Ring::allocate(stride * capacity)?),
            ready: Condvar::new(),
            wake: slot.wake.clone().filter(|_| kind == 3),
        });
        slot.live = Arc::downgrade(&q);
        Some(q)
    }

    pub(super) fn push(&self, data: &[u8], queued: u64, stats: &mut Stats) {
        if data.is_empty() || data.len() > self.stride {
            stats.counters.forward_errors += 1;
            return;
        }
        #[cfg(all(test, not(target_os = "horizon")))]
        let enter = std::time::Instant::now();
        let mut r = self.state.lock().unwrap();
        #[cfg(all(test, not(target_os = "horizon")))]
        let acquired = std::time::Instant::now();
        // Never wait for capacity. Prefer fresh video if the reader stalls.
        let cap = r.bytes.len() / self.stride;
        if r.len == cap {
            if self.kind == 3 {
                stats.counters.forward_errors += 1;
                return;
            }
            r.head = (r.head + 1) % cap;
            r.len -= 1;
            if self.kind == 2 {
                stats.counters.forward_errors += 1;
            } else {
                stats.counters.video_evicted += 1;
            }
        }
        let wake = r.len == 0;
        let tail = (r.head + r.len) % cap;
        let start = tail * self.stride;
        r.bytes[start..start + data.len()].copy_from_slice(data);
        r.sizes[tail] = data.len() as u16;
        r.len += 1;
        if self.kind <= 1 {
            stats.counters.video_peak = stats.counters.video_peak.max(r.len);
        }
        #[cfg(all(test, not(target_os = "horizon")))]
        let exit = std::time::Instant::now();
        drop(r);
        if wake {
            self.ready.notify_one();
        }
        #[cfg(all(test, not(target_os = "horizon")))]
        contention::record(enter, acquired, None, exit);
        if self.kind <= 1 {
            stats.counters.video_queued += 1;
        }
        stats.sent(queued);
    }

    fn receive(&self, out: &mut [u8], timeout: Duration) -> i32 {
        #[cfg(all(test, not(target_os = "horizon")))]
        let enter = std::time::Instant::now();
        let mut r = self.state.lock().unwrap();
        #[cfg(all(test, not(target_os = "horizon")))]
        let (acquired, mut resumed) = (std::time::Instant::now(), None);
        if r.len == 0 && !r.stopped && !timeout.is_zero() {
            r = self
                .ready
                .wait_timeout_while(r, timeout, |r| r.len == 0 && !r.stopped)
                .unwrap()
                .0;
            #[cfg(all(test, not(target_os = "horizon")))]
            {
                resumed = Some(std::time::Instant::now());
            }
        }
        if r.stopped {
            return -1;
        }
        if r.len == 0 {
            return 0;
        }
        let start = r.head * self.stride;
        let truncated = self.kind == 3 && usize::from(r.sizes[r.head]) > out.len();
        let n = usize::from(r.sizes[r.head]).min(out.len());
        out[..n].copy_from_slice(&r.bytes[start..start + n]);
        r.head = (r.head + 1) % (r.bytes.len() / self.stride);
        r.len -= 1;
        #[cfg(all(test, not(target_os = "horizon")))]
        {
            let exit = std::time::Instant::now();
            drop(r);
            contention::record(enter, acquired, resumed, exit);
        }
        if truncated {
            -2
        } else {
            n as i32
        }
    }

    pub(super) fn upstream(
        &self,
        net: &mut super::Netstack,
        overlay: super::SockId,
        remote: super::SocketAddr,
        buf: &mut [u8],
        stats: &mut Stats,
    ) -> bool {
        let mut sent = false;
        // Never hold the producer lock across a virtual stack call.
        for _ in 0..64 {
            let mut r = self.outgoing.lock().unwrap();
            if r.len == 0 {
                break;
            }
            let start = r.head * self.stride;
            let n = r.sizes[r.head] as usize;
            buf[..n].copy_from_slice(&r.bytes[start..start + n]);
            r.head = (r.head + 1) % (r.bytes.len() / self.stride);
            r.len -= 1;
            drop(r);
            if net.udp_send_to(overlay, &buf[..n], remote).is_err() {
                stats.counters.upstream_errors += 1;
            } else {
                sent = true;
            }
        }
        sent
    }
}

// Native video (1), audio (2) and ENet (3) borrow the route's existing
// virtual UDP socket. No local source port is needed for these clients.
#[no_mangle]
pub(super) extern "C" fn tsnx_pipe_open(port: u16, kind: u8) -> *const Inbox {
    Inbox::attach(port, 0, kind).map_or(std::ptr::null(), Arc::into_raw)
}

#[no_mangle]
pub(super) unsafe extern "C" fn tsnx_pipe_send(
    q: *const Inbox,
    data: *const u8,
    len: usize,
) -> i32 {
    if q.is_null() || data.is_null() || len == 0 || len > 4096 {
        return -1;
    }
    // SAFETY: the caller owns the pipe until all sender threads have joined.
    let (q, bytes) = unsafe { (&*q, std::slice::from_raw_parts(data, len)) };
    let mut r = q.outgoing.lock().unwrap();
    if r.stopped || len > q.stride || q.kind == 0 {
        return -1;
    }
    let cap = r.bytes.len() / q.stride;
    if r.len == cap {
        return 0;
    }
    let tail = (r.head + r.len) % cap;
    let start = tail * q.stride;
    r.bytes[start..start + len].copy_from_slice(bytes);
    r.sizes[tail] = len as u16;
    r.len += 1;
    drop(r);
    if let Some(wake) = &q.wake {
        wake.signal();
    }
    len as i32
}

#[no_mangle]
pub(super) unsafe extern "C" fn tsnx_pipe_wait(q: *const Inbox, ms: u32) -> i32 {
    if q.is_null() {
        return -1;
    }
    // SAFETY: ENet owns the pipe until its host is destroyed.
    let q = unsafe { &*q };
    let r = q.state.lock().unwrap();
    if ms == 0 {
        return if r.stopped { -1 } else { i32::from(r.len != 0) };
    }
    let (r, _) = q
        .ready
        .wait_timeout_while(r, Duration::from_millis(ms.into()), |r| {
            !r.stopped && r.len == 0
        })
        .unwrap();
    if r.stopped {
        -1
    } else {
        i32::from(r.len != 0)
    }
}

// One strong reference is transferred to VideoRecv. The producer borrows
// its own strong reference for a drain, so thread teardown cannot free it.
#[no_mangle]
pub(super) extern "C" fn tsnx_video_open(port: u16, client: u16) -> *const Inbox {
    Inbox::open(port, client).map_or(std::ptr::null(), Arc::into_raw)
}

#[no_mangle]
pub(super) unsafe extern "C" fn tsnx_video_read(
    q: *const Inbox,
    data: *mut u8,
    len: i32,
    timeout: i32,
) -> i32 {
    if q.is_null() || data.is_null() || len <= 0 || timeout < 0 {
        return -1;
    }
    // SAFETY: VideoRecv owns the handle and its writable receive buffer until return.
    unsafe {
        (&*q).receive(
            std::slice::from_raw_parts_mut(data, len as usize),
            Duration::from_millis(timeout as u64),
        )
    }
}

#[no_mangle]
pub(super) unsafe extern "C" fn tsnx_video_close(q: *const Inbox) {
    if !q.is_null() {
        // SAFETY: called exactly once on failed thread creation or receiver exit.
        let q = unsafe { Arc::from_raw(q) };
        if q.kind == 3 {
            // Resolve by identity, never by a port number reused by a new route.
            for (_, link) in PORTS.lock().unwrap().iter() {
                let mut slot = link.lock().unwrap();
                if std::ptr::eq(slot.live.as_ptr(), Arc::as_ptr(&q)) {
                    if q.outgoing.lock().unwrap().len != 0 {
                        slot.closing = Some(q);
                    }
                    break;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounded_fifo_and_fresh_session() {
        let port = Port::register(3211);
        let mut stats = Stats::default();
        let q = Inbox::open(3211, 55).unwrap();
        assert!(port.receiver(56).is_none());
        assert!(Inbox::open(3211, 56).is_none());
        let mut buf = [0; 2];
        assert_eq!(q.receive(&mut buf, Duration::ZERO), 0);
        for n in 0..CAP + 3 {
            q.push(&(n as u16).to_le_bytes(), 0, &mut stats);
        }
        assert_eq!(stats.counters.video_evicted, 3);
        for n in 3..CAP + 3 {
            assert_eq!(q.receive(&mut buf, Duration::ZERO), 2);
            assert_eq!(u16::from_le_bytes(buf) as usize, n);
        }
        q.push(b"old", 0, &mut stats);
        drop(q);
        let fresh = Inbox::open(3211, 55).unwrap();
        assert_eq!(fresh.receive(&mut buf, Duration::ZERO), 0);
        drop(port);
        assert_eq!(fresh.receive(&mut buf, Duration::ZERO), -1);
        assert!(Inbox::open(3211, 55).is_none());
    }

    #[test]
    fn reader_wakes_for_packet_and_shutdown() {
        let port = Port::register(3212);
        let q = Inbox::open(3212, 56).unwrap();
        let reader = std::thread::spawn(move || {
            let mut buf = [0; SIZE];
            assert_eq!(q.receive(&mut buf, Duration::from_secs(2)), 1040);
            assert_eq!(buf[..1040], [7; 1040]);
            assert_eq!(q.receive(&mut buf, Duration::from_secs(2)), -1);
        });
        let producer = port.receiver(56).unwrap();
        producer.push(&[7; 1040], 0, &mut Stats::default());
        let until = std::time::Instant::now() + Duration::from_secs(2);
        while producer.state.lock().unwrap().len != 0 {
            assert!(std::time::Instant::now() < until);
            std::thread::yield_now();
        }
        drop(port);
        reader.join().unwrap();
    }
}
