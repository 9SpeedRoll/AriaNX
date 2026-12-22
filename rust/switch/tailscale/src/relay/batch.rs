use crate::udp::Stats;
use std::net::{SocketAddr, UdpSocket};

const COUNT: usize = 16;
pub(super) const EXTRA: usize = COUNT * 2048;

// Metadata only. Pack directly into the relay scratch space, always leaving
// room for a full UDP datagram. Flush at the end of each listener drain.
#[derive(Default)]
pub(super) struct Batch {
    lengths: [u32; COUNT],
    queued: [u64; COUNT],
    count: usize,
    bytes: usize,
}

impl Batch {
    pub(super) fn space<'a>(&self, buf: &'a mut [u8]) -> &'a mut [u8] {
        &mut buf[self.bytes..self.bytes + 65536]
    }

    pub(super) fn push(&mut self, n: usize, queued: u64) -> bool {
        self.lengths[self.count] = n as u32;
        self.queued[self.count] = queued;
        self.count += 1;
        self.bytes += n;
        self.count == COUNT || self.bytes >= EXTRA || n == 0
    }

    pub(super) fn flush(
        &mut self,
        buf: &mut [u8],
        stats: &mut Stats,
        mut send: impl FnMut(&mut [u8], &[u32]) -> i32,
    ) {
        if self.count == 0 {
            return;
        }
        let mut accepted = 0;
        if self.count > 1
            && self.bytes <= EXTRA
            && self.lengths[self.count - 1] != 0
            && !stats.counters.send_disabled
        {
            stats.counters.send_batches += 1;
            let result = send(&mut buf[..self.bytes], &self.lengths[..self.count]);
            if result < 0 {
                stats.counters.send_disabled = true;
            }
            accepted = (result.max(0) as usize).min(self.count);
            stats.counters.send_batched += accepted as u64;
            stats.counters.send_fallback += (self.count - accepted) as u64;
        }
        let mut offset = 0;
        for i in 0..self.count {
            let end = offset + self.lengths[i] as usize;
            if i < accepted || send(&mut buf[offset..end], &self.lengths[i..=i]) == 1 {
                stats.sent(self.queued[i]);
            } else {
                stats.counters.forward_errors += 1;
            }
            offset = end;
        }
        self.count = 0;
        self.bytes = 0;
    }
}

pub(super) fn send(socket: &UdpSocket, dst: SocketAddr, bytes: &mut [u8], lengths: &[u32]) -> i32 {
    if lengths.len() == 1 {
        return i32::from(matches!(socket.send_to(bytes, dst), Ok(n) if n == bytes.len()));
    }
    #[cfg(target_os = "horizon")]
    if dst.ip() == std::net::Ipv4Addr::LOCALHOST {
        use std::os::fd::AsRawFd;
        extern "C" {
            fn artemis_tsnx_forward(
                fd: i32,
                port: u16,
                data: *mut u8,
                bytes: usize,
                lengths: *const u32,
                count: usize,
            ) -> i32;
        }
        // SAFETY: synchronous send with live socket, payload and length table.
        return unsafe {
            artemis_tsnx_forward(
                socket.as_raw_fd(),
                dst.port(),
                bytes.as_mut_ptr(),
                bytes.len(),
                lengths.as_ptr(),
                lengths.len(),
            )
        };
    }
    -1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_order_and_boundaries_after_short_or_failed_sends() {
        for result in [-1, 0, 1, 2, 3] {
            let mut stats = Stats::default();
            let mut buf = vec![0; 65536 + EXTRA];
            let mut out = Batch::default();
            let mut seen = Vec::new();
            let mut send = |bytes: &mut [u8], lengths: &[u32]| {
                let n = if lengths.len() == 1 { 1 } else { result };
                let mut offset = 0;
                for &len in lengths.iter().take(n.max(0) as usize) {
                    let end = offset + len as usize;
                    assert!(bytes[offset..end].iter().all(|&x| x == seen.len() as u8));
                    seen.push(len);
                    offset = end;
                }
                n
            };
            let sizes = [100, 1040, 1500, 10, 65507, 0, 1];
            for (i, &size) in sizes.iter().enumerate() {
                out.space(&mut buf)[..size as usize].fill(i as u8);
                if out.push(size as usize, 0) || i == 2 {
                    out.flush(&mut buf, &mut stats, &mut send);
                }
            }
            out.flush(&mut buf, &mut stats, send);
            assert_eq!(seen, sizes);
            assert_eq!(stats.counters.send_disabled, result < 0);
            assert_eq!(stats.counters.forwarded, 7);
        }
    }
}
