//! Only launched by Aria Link. The parent's stdin pipe is a lifetime lease.
use super::*;
use aria_usb_link::{Host, Link, MAX};
use std::{io::Read, sync::mpsc, thread};

// Inspect only headers produced locally by Host::send. UDP lane 0 carries
// host video. Host::streaming() alone also includes pre-stream control pings.
fn video(mut packet: &[u8]) -> bool {
    packet = packet.get(32..).unwrap_or_default();
    while packet.len() >= 5 {
        let n = u16::from_le_bytes([packet[3], packet[4]]) as usize;
        if n > packet.len() - 5 {
            return false;
        }
        if packet[..3] == [5, 0, 0] && n > 0 {
            return true;
        }
        packet = &packet[5 + n..];
    }
    false
}

struct Meter {
    since: Option<Instant>,
    last_video: Instant,
    window: Instant,
    sent: u64,
    received: u64,
}

impl Meter {
    fn new(now: Instant) -> Self {
        Self {
            since: None,
            last_video: now,
            window: now,
            sent: 0,
            received: 0,
        }
    }
    // Count successful USB transfer bytes, including the Aria Link envelope.
    // The actual elapsed interval avoids drift when either machine is busy.
    fn add(
        &mut self,
        now: Instant,
        video: bool,
        sent: usize,
        received: usize,
    ) -> Option<(u64, u64, u64)> {
        if video {
            if self.since.is_none() {
                self.since = Some(now);
                self.window = now;
            }
            self.last_video = now;
        }
        let start = self.since?;
        if now.duration_since(self.last_video) >= Duration::from_secs(2) {
            *self = Self::new(now);
            return Some((0, 0, 0));
        }
        self.sent += sent as u64;
        self.received += received as u64;
        let elapsed = now.duration_since(self.window);
        if elapsed < Duration::from_secs(1) {
            return None;
        }
        let bps = |bytes: u64| (bytes as f64 * 8. / elapsed.as_secs_f64()).round() as u64;
        let sample = (
            now.duration_since(start).as_millis() as u64,
            bps(self.sent),
            bps(self.received),
        );
        self.window = now;
        self.sent = 0;
        self.received = 0;
        Some(sample)
    }
}

pub fn run() -> Outcome<()> {
    let mut args = env::args().skip(2);
    let link = Link {
        base: args.next().ok_or("missing port")?.parse()?,
        peer: args.next().ok_or("missing peer")?.parse()?,
        nonce: args.next().ok_or("missing nonce")?.parse()?,
    };
    let mut host = Host::new(link)?;
    let (stop, closed) = mpsc::channel();
    thread::spawn(move || {
        let _ = std::io::stdin().read(&mut [0]);
        let _ = stop.send(());
    });
    let (mut output, mut input) = open_pipes(true)?;
    let mut tx = output.allocate(MAX);
    let mut rx = input.allocate(MAX);
    let mut packet = [0; MAX];
    let mut started = false;
    let mut meter = Meter::new(Instant::now());
    let mut last_udp_events = (0u32, 0u32);
    let mut last_udp_activity = (0u32, 0u32);
    let mut reported_grants = false;
    let mut last_udp_report: Option<Instant> = None;
    enum Report {
        Traffic(u64, u64, u64),
        Udp(aria_usb_link::UdpStats),
    }
    // Never block a USB transaction on a slow or suspended GUI process.
    let (report, samples) = mpsc::sync_channel::<Report>(8);
    thread::spawn(move || {
        for item in samples {
            match item {
                Report::Traffic(ms, tx, rx) => {
                    if writeln!(std::io::stdout(), "ARIA_LINK_TRAFFIC {ms} {tx} {rx}").is_err() {
                        break;
                    }
                }
                Report::Udp(udp) => {
                    // Older companions ignore unrecognized stdout lines cleanly;
                    // updated companions parse this into typed telemetry without
                    // stderr log spam in the GUI process.
                    if writeln!(
                        std::io::stdout(),
                        "ARIA_LINK_UDP {} {} {} {} {} {} {} {} {} {} {}",
                        udp.video_rcvbuf,
                        udp.video_sndbuf,
                        udp.sent_datagrams,
                        udp.send_would_block,
                        udp.send_errors,
                        udp.recv_errors,
                        udp.dropped_oversized,
                        udp.video_rtp_packets,
                        udp.video_rtp_gaps,
                        udp.max_batch,
                        udp.last_errno
                    )
                    .is_err()
                    {
                        break;
                    }
                }
            }
        }
    });
    while matches!(closed.try_recv(), Err(mpsc::TryRecvError::Empty)) {
        let n = host.send(&mut packet)?;
        tx.clear();
        tx.extend_from_slice(&packet[..n]);
        let sent = output.transfer_blocking(tx, TIMEOUT);
        sent.status?;
        if sent.actual_len != n {
            return Err("short USB write".into());
        }
        tx = sent.buffer;
        rx.clear();
        let reply = input.transfer_blocking(rx, TIMEOUT);
        reply.status?;
        host.receive(&reply.buffer)?;
        rx = reply.buffer;
        if !started {
            println!("ARIA_LINK_READY");
            std::io::stdout().flush()?;
            started = true;
        }
        let now = Instant::now();
        if let Some((ms, tx_bps, rx_bps)) = meter.add(now, video(&packet[..n]), n, rx.len()) {
            let _ = report.try_send(Report::Traffic(ms, tx_bps, rx_bps));
        }
        let udp = host.udp_stats();
        let events = (udp.drop_total(), udp.video_rtp_gaps);
        let activity = (udp.sent_datagrams, udp.video_rtp_packets);
        let initial_grants = !reported_grants && (udp.video_rcvbuf > 0 || udp.video_sndbuf > 0);
        let event_changed = events != last_udp_events
            && last_udp_report.is_none_or(|t| now.duration_since(t) >= Duration::from_secs(1));
        let periodic_active = activity != last_udp_activity
            && last_udp_report.is_some_and(|t| now.duration_since(t) >= Duration::from_secs(5));
        if (initial_grants || event_changed || periodic_active)
            && report.try_send(Report::Udp(udp)).is_ok()
        {
            if initial_grants {
                reported_grants = true;
            }
            last_udp_events = events;
            last_udp_activity = activity;
            last_udp_report = Some(now);
        }
        // The Switch can send a new OPEN or input in every response.
        // While idle, use a timed wait rather than polling an entire core.
        if host.idle() && closed.recv_timeout(Duration::from_millis(8)).is_ok() {
            break;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_video_starts_the_meter_and_silence_clears_it() {
        let start = Instant::now();
        let mut meter = Meter::new(start);
        // TLS bytes and a control packet alone must not start the live view.
        let mut packet = vec![0; 32];
        packet.extend_from_slice(&[2, 1, 0, 3, 0, 5, 0, 0, 5, 1, 0, 1, 0, 1]);
        assert!(!video(&packet));
        packet.extend_from_slice(&[5, 0, 0, 1, 0, 1]);
        assert!(video(&packet));
        assert!(!video(&packet[..packet.len() - 1]));
        assert_eq!(meter.add(start, false, 300, 40), None);
        assert_eq!(meter.add(start, true, 1_000, 100), None);
        let t = start + Duration::from_millis(1250);
        assert_eq!(meter.add(t, true, 1_500, 25), Some((1250, 16000, 800)));
        assert_eq!(
            meter.add(t + Duration::from_secs(2), false, 32, 32),
            Some((0, 0, 0))
        );
        assert_eq!(meter.add(t + Duration::from_secs(3), false, 32, 32), None);
    }
}
