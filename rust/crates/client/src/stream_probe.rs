//! The sysmodule identifies active peers by first DNS label, never by IP.
//! Never infer a route from its global direct flag or from peer count.
use crate::hud::Tailscale;
use artemis_playback::telemetry::{Samples, Timings};

/// The app always asks for 512 KiB and there is no setting for it. Only
/// mention the buffer when the system gave less. Logs keep the exact size.
#[cfg(any(test, all(target_os = "horizon", feature = "switch-tailscale")))]
fn buffer_note(direct: bool, bytes: Option<u32>) -> String {
    match bytes {
        _ if !direct => " | Direct UDP off".into(),
        Some(n) if n >= 512 * 1024 => String::new(),
        Some(n) => format!(" | UDP buffer {} KiB", n / 1024),
        None => " | UDP buffer unknown".into(),
    }
}

#[cfg(all(target_os = "horizon", feature = "switch-tailscale"))]
pub(crate) fn builtin(
    monitor: &artemis_tsnx::Monitor,
) -> Option<(Tailscale, String, [String; 2], String)> {
    use artemis_tsnx::Transport;
    let (route, r) = monitor.stream()?;
    let (kind, path) = match route.transport {
        Some(Transport::Direct) => (Tailscale::Direct, "Direct"),
        Some(Transport::Derp) => (Tailscale::Derp, "DERP"),
        Some(Transport::PeerRelay) => (Tailscale::PeerRelay, "Peer relay"),
        Some(Transport::WaitingForRelay) => (Tailscale::Connecting, "Connecting"),
        None => (Tailscale::Unknown, "Unknown"),
    };
    let rtt = route
        .rtt_ms
        .map_or_else(|| "n/a".to_owned(), |n| format!("{n} ms"));
    let buffer = buffer_note(r.direct_enabled, r.socket_bytes);
    let age = r.age.map_or_else(
        || "n/a".to_owned(),
        |a| {
            format!(
                "{:.2}, {:.2}, {:.2} ms",
                a.mean_us as f64 / 1000.,
                a.p99_us as f64 / 1000.,
                a.max_us as f64 / 1000.
            )
        },
    );
    let title = format!("Built-in TS | {path} | Tunnel RTT {rtt}{buffer}");
    let lines = [
        format!(
            "UDP peak KiB socket {} / 512, pool {} / 2048 | Evictions {} + {} | Rejected {}",
            r.peak_socket.div_ceil(1024),
            r.peak_shared.div_ceil(1024),
            r.socket_evictions,
            r.budget_evictions,
            r.rejected
        ),
        format!(
            "To app {} | Forward errors {} | Queue to app avg, p99, max {age}",
            r.forwarded, r.forward_errors
        ),
    ];
    let mut log = format!(
        concat!(
            "Built-in UDP interval={} rcvbufBytes={} socketPeak={} poolPeak={} ",
            "socketEvict={} poolEvict={} rejected={} delivered={} forwardErr={} ",
            "sendBatches={} sendBatched={} sendFallback={} sendDisabled={} ",
            "videoQueued={} videoEvicted={} videoPeak={} ",
            "upstreamErr={} wrongSource={} drainLimit={} outerSendErr={} outerRecvErr={} ",
            "coreMask={:#x} outerPackets={} batches={} batched={} batchDisabled={} outerFull={} ",
            "ageSamples={} ageUsMeanP99Max={}"
        ),
        r.interval,
        r.socket_bytes
            .map_or_else(|| "n/a".to_owned(), |n| n.to_string()),
        r.peak_socket,
        r.peak_shared,
        r.socket_evictions,
        r.budget_evictions,
        r.rejected,
        r.forwarded,
        r.forward_errors,
        r.send_batches,
        r.send_batched,
        r.send_fallback,
        r.send_disabled,
        r.video_queued,
        r.video_evicted,
        r.video_peak,
        r.upstream_errors,
        r.unexpected_source,
        r.full_drains,
        r.tunnel_send_errors,
        r.tunnel_recv_errors,
        r.worker_cores,
        r.outer_packets,
        r.batch_calls,
        r.batched_packets,
        r.batch_disabled,
        r.outer_full,
        r.age.map_or(0, |a| a.samples),
        r.age.map_or_else(
            || "n/a".to_owned(),
            |a| format!("{},{},{}", a.mean_us, a.p99_us, a.max_us)
        )
    );
    let s = r.stages;
    if s.control.calls != 0 {
        use std::fmt::Write;
        log.push_str(" stageCallsTotalMaxUs");
        for (name, stage) in [
            ("control", s.control),
            ("recv", s.recv),
            ("ingest", s.ingest),
            ("relay", s.relay),
            ("flush", s.flush),
            ("wait", s.wait),
        ] {
            let _ = write!(
                log,
                " {name}={},{},{}",
                stage.calls, stage.total_us, stage.max_us
            );
        }
        let [dispatch, connect, streams] = s.slow_control_us;
        let _ = write!(
            log,
            " idleSkipped={} slowCtlUs={dispatch},{connect},{streams}",
            s.idle_skipped
        );
    }
    Some((kind, title, lines, log))
}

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

pub(crate) fn route(rows: &Peers, host: &str) -> Option<(Tailscale, String)> {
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
    let (kind, path) = match p[32] {
        0 if region != 0 => (Tailscale::Derp, format!("DERP #{region}")),
        0 => (Tailscale::Derp, "DERP".into()),
        1 => (Tailscale::Direct, "Direct".into()),
        2 => (Tailscale::PeerRelay, "Peer relay".into()),
        _ => return None,
    };
    let ms = if rtt == 0 {
        "n/a".into()
    } else {
        format!("{rtt} ms")
    };
    Some((
        kind,
        format!("Tailscale-nx (name match)  {path}  | Tunnel RTT {ms}"),
    ))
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
        let (kind, text) = route(&vec![p], "HOST.example").unwrap();
        assert_eq!(kind, Tailscale::Direct);
        assert!(text.contains("Direct  | Tunnel RTT n/a"));
        p[32] = 0;
        p[34] = 18;
        p[36] = 7;
        let (kind, text) = route(&vec![p], "host").unwrap();
        assert_eq!(kind, Tailscale::Derp);
        assert!(text.contains("DERP #7  | Tunnel RTT 18 ms"));
        p[32] = 2;
        let (kind, text) = route(&vec![p], "host").unwrap();
        assert_eq!(kind, Tailscale::PeerRelay);
        assert!(text.contains("Peer relay"));
        p[32] = 3;
        assert!(route(&vec![p], "host").is_none());
    }
    #[test]
    fn the_usual_buffer_stays_out_of_the_route_line() {
        assert_eq!(buffer_note(true, Some(524_288)), "");
        assert_eq!(buffer_note(true, Some(262_144)), " | UDP buffer 256 KiB");
        assert_eq!(buffer_note(true, None), " | UDP buffer unknown");
        assert_eq!(buffer_note(false, Some(524_288)), " | Direct UDP off");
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
