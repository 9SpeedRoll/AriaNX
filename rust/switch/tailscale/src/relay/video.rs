//! The video receiver attaches before the first outbound ping. Only a live
//! built-in relay owning the negotiated port can accept that attachment.
use crate::udp::Stats;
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
pub(super) struct Inbox {
    client: u16,
    state: Mutex<Ring>,
    ready: Condvar,
}

type Link = Mutex<Weak<Inbox>>;
static PORTS: Mutex<Vec<(u16, Arc<Link>)>> = Mutex::new(Vec::new());

pub(super) struct Port(Arc<Link>);
impl Port {
    pub(super) fn register(port: u16) -> Self {
        let link = Arc::new(Mutex::new(Weak::new()));
        PORTS.lock().unwrap().push((port, link.clone()));
        Self(link)
    }

    // Once per drain, outside the per-packet loop.
    pub(super) fn receiver(&self, client: u16) -> Option<Arc<Inbox>> {
        self.0
            .lock()
            .unwrap()
            .upgrade()
            .filter(|q| q.client == client)
    }
}

impl Drop for Port {
    fn drop(&mut self) {
        PORTS
            .lock()
            .unwrap()
            .retain(|(_, link)| !Arc::ptr_eq(link, &self.0));
        if let Some(q) = self.0.lock().unwrap().upgrade() {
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
        let ports = PORTS.lock().unwrap();
        let (_, link) = ports.iter().find(|(p, _)| *p == port)?;
        let mut slot = link.lock().unwrap();
        if slot.upgrade().is_some() || client == 0 {
            return None;
        }
        let mut bytes = Vec::new();
        bytes.try_reserve_exact(SIZE * CAP).ok()?;
        bytes.resize(SIZE * CAP, 0);
        let q = Arc::new(Self {
            client,
            state: Mutex::new(Ring {
                bytes,
                sizes: [0; CAP],
                head: 0,
                len: 0,
                stopped: false,
            }),
            ready: Condvar::new(),
        });
        *slot = Arc::downgrade(&q);
        Some(q)
    }

    pub(super) fn push(&self, data: &[u8], queued: u64, stats: &mut Stats) {
        if data.is_empty() || data.len() > SIZE {
            stats.counters.forward_errors += 1;
            return;
        }
        #[cfg(all(test, not(target_os = "horizon")))]
        let enter = std::time::Instant::now();
        let mut r = self.state.lock().unwrap();
        #[cfg(all(test, not(target_os = "horizon")))]
        let acquired = std::time::Instant::now();
        // Never wait for capacity. Prefer fresh video if the reader stalls.
        if r.len == CAP {
            r.head = (r.head + 1) % CAP;
            r.len -= 1;
            stats.counters.video_evicted += 1;
        }
        let wake = r.len == 0;
        let tail = (r.head + r.len) % CAP;
        let start = tail * SIZE;
        r.bytes[start..start + data.len()].copy_from_slice(data);
        r.sizes[tail] = data.len() as u16;
        r.len += 1;
        stats.counters.video_peak = stats.counters.video_peak.max(r.len);
        #[cfg(all(test, not(target_os = "horizon")))]
        let exit = std::time::Instant::now();
        drop(r);
        if wake {
            self.ready.notify_one();
        }
        #[cfg(all(test, not(target_os = "horizon")))]
        contention::record(enter, acquired, None, exit);
        stats.counters.video_queued += 1;
        stats.sent(queued);
    }

    fn receive(&self, out: &mut [u8], timeout: Duration) -> i32 {
        #[cfg(all(test, not(target_os = "horizon")))]
        let enter = std::time::Instant::now();
        let mut r = self.state.lock().unwrap();
        #[cfg(all(test, not(target_os = "horizon")))]
        let (acquired, mut resumed) = (std::time::Instant::now(), None);
        if r.len == 0 && !r.stopped {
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
        let start = r.head * SIZE;
        let n = usize::from(r.sizes[r.head]).min(out.len());
        out[..n].copy_from_slice(&r.bytes[start..start + n]);
        r.head = (r.head + 1) % CAP;
        r.len -= 1;
        #[cfg(all(test, not(target_os = "horizon")))]
        {
            let exit = std::time::Instant::now();
            drop(r);
            contention::record(enter, acquired, resumed, exit);
        }
        n as i32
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
        unsafe { drop(Arc::from_raw(q)) };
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
