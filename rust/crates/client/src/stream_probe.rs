//! The sysmodule identifies active peers by first DNS label, never by IP.
//! Never infer a route from its global direct flag or from peer count.
use artemis_playback::telemetry::{Samples, Timings};

pub(crate) type Peers = Vec<[u8; 40]>;
#[cfg(target_os = "horizon")]
pub(crate) static QUERY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[cfg(target_os = "horizon")]
pub(crate) fn peers() -> Peers {
    if !QUERY.load(std::sync::atomic::Ordering::Relaxed) {
        return Vec::new();
    }
    unsafe extern "C" {
        fn ariaActivePeers(out: *mut u8) -> i32;
    }
    let mut rows = vec![[0u8; 40]; 32];
    // SAFETY: command 5 writes at most 32 records of 40 bytes.
    let n = unsafe { ariaActivePeers(rows.as_mut_ptr().cast()) };
    rows.truncate(n.max(0) as usize);
    rows
}

pub(crate) fn route(rows: &Peers, host: &str) -> Option<String> {
    let label = host.trim().split('.').next()?;
    if label.is_empty() || label.len() >= 31 {
        return None;
    }
    let mut matches = rows.iter().filter(|row| {
        let Some(end) = row[..32].iter().position(|b| *b == 0) else {
            return false;
        };
        row[..end].eq_ignore_ascii_case(label.as_bytes())
    });
    let p = matches.next()?;
    if matches.next().is_some() {
        return None;
    }
    let rtt = u16::from_le_bytes([p[34], p[35]]);
    let region = u32::from_le_bytes(p[36..40].try_into().ok()?);
    let path = match p[32] {
        0 if region != 0 => format!("DERP #{region}"),
        0 => "DERP".into(),
        1 => "Direct".into(),
        2 => "Peer relay".into(),
        _ => return None,
    };
    let ms = if rtt == 0 {
        "n/a".into()
    } else {
        format!("{rtt} ms")
    };
    Some(format!("Tailscale-nx (name match)  {path}  | RTT {ms}"))
}

#[derive(Default)]
pub(crate) struct Probe {
    pub frames: [u32; 6],
    pub timings: Timings,
    pub fence: Samples,
    pub present: Samples,
}

fn show(stats: Option<[f64; 3]>) -> String {
    stats.map_or_else(
        || "n/a".into(),
        // Keep each decimal separate. The diagnostic privacy filter treats
        // three dots in one slash-delimited token as a possible address.
        |[avg, p95, p99]| format!("{avg:.2}, {p95:.2}, {p99:.2}"),
    )
}
fn peak(us: Option<u64>) -> String {
    us.map_or_else(|| "n/a".into(), |v| format!("{:.2}", v as f64 / 1000.))
}
impl Probe {
    pub fn lines(
        &mut self,
        span: u64,
        packets: [u32; 5],
        hid: Option<u64>,
        input: Option<u64>,
    ) -> Vec<String> {
        let [udp, data, expected, fec, missing] = packets;
        let [size, number, no_parity, assembled, idr, rfi] = self.frames;
        let peak_frame = if size == 0 {
            "n/a".to_owned()
        } else {
            let protection = if no_parity == 1 { "no parity" } else { "FEC" };
            format!("#{number} {size} pkts ({protection})")
        };
        let t = &mut self.timings;
        let jitter = show(t.jitter.summarize());
        let decode = show(t.decode.summarize());
        let queue = show(t.queue.summarize());
        let fence = show(self.fence.summarize());
        let present = show(self.present.summarize());
        vec![
            format!("Video {span} ms | UDP {udp} | data {data} | block data expected {expected} | FEC repaired {fec} | missing {missing}"),
            format!("Avg/p95/p99 ms | Arrival jitter {jitter} | Decode {decode}"),
            format!("Queue {queue} | Fence {fence} | Present {present} ms"),
            format!("Observed peak {peak_frame} | Assembled {assembled} | Dropped waiting IDR {idr}, RFI {rfi}"),
            format!("Peak HID gap {} ms | Input queue {} ms",peak(hid),peak(input)),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn route_requires_unique_name_and_preserves_missing_rtt() {
        let mut p = [0; 40];
        p[..4].copy_from_slice(b"host");
        p[32] = 1;
        assert!(route(&vec![p], "other").is_none());
        assert!(route(&vec![p, p], "host").is_none());
        assert!(route(&vec![p], "HOST.example")
            .unwrap()
            .contains("Direct  | RTT n/a"));
        p[32] = 0;
        p[34] = 18;
        p[36] = 7;
        assert!(route(&vec![p], "host")
            .unwrap()
            .contains("DERP #7  | RTT 18 ms"));
        p[32] = 2;
        assert!(route(&vec![p], "host").unwrap().contains("Peer relay"));
    }
    #[test]
    fn intervals_do_not_reuse_stale_values() {
        let mut p = Probe::default();
        p.fence.push(1230);
        let rows = p.lines(1000, [75, 60, 65, 3, 2], None, Some(500));
        assert!(rows[0].contains("FEC repaired 3 | missing 2"));
        assert!(rows[2].contains("Fence 1.23"));
        assert!(rows[3].contains("peak n/a"));
        assert!(p.lines(1000, [0; 5], None, None)[2].contains("Fence n/a"));
    }
}
