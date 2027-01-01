//! USB ownership lives in a short-lived helper. All process management and
//! streaming host checks run on Aria Link's worker, never the GPUI thread.
use crate::link::{State, server_info};
use std::{
    io::{self, BufRead, BufReader, Read},
    net::{Ipv4Addr, SocketAddrV4},
    process::{Child, Command, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

pub const DEFAULT_PORT: u16 = 47989;
const VALID_PORTS: std::ops::RangeInclusive<u16> = 1029..=65514;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Traffic {
    pub elapsed_ms: u64,
    pub to_switch_bps: u64,
    pub to_pc_bps: u64,
}
impl Traffic {
    fn parse(line: &str) -> Option<Self> {
        let mut fields = line
            .strip_prefix("ARIA_LINK_TRAFFIC ")?
            .split_ascii_whitespace();
        let data = Self {
            elapsed_ms: fields.next()?.parse().ok()?,
            to_switch_bps: fields.next()?.parse().ok()?,
            to_pc_bps: fields.next()?.parse().ok()?,
        };
        fields.next().is_none().then_some(data)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct UdpTelemetry {
    pub video_rcvbuf: u32,
    pub video_sndbuf: u32,
    pub sent_datagrams: u32,
    pub send_would_block: u32,
    pub send_errors: u32,
    pub recv_errors: u32,
    pub dropped_oversized: u32,
    pub video_rtp_packets: u32,
    pub video_rtp_gaps: u32,
    pub max_batch: u16,
    pub last_errno: i32,
}
impl UdpTelemetry {
    fn parse(line: &str) -> Option<Self> {
        let mut fields = line
            .strip_prefix("ARIA_LINK_UDP ")?
            .split_ascii_whitespace();
        let data = Self {
            video_rcvbuf: fields.next()?.parse().ok()?,
            video_sndbuf: fields.next()?.parse().ok()?,
            sent_datagrams: fields.next()?.parse().ok()?,
            send_would_block: fields.next()?.parse().ok()?,
            send_errors: fields.next()?.parse().ok()?,
            recv_errors: fields.next()?.parse().ok()?,
            dropped_oversized: fields.next()?.parse().ok()?,
            video_rtp_packets: fields.next()?.parse().ok()?,
            video_rtp_gaps: fields.next()?.parse().ok()?,
            max_batch: fields.next()?.parse().ok()?,
            last_errno: fields.next()?.parse().ok()?,
        };
        fields.next().is_none().then_some(data)
    }
}

enum Event {
    Status(State),
    Sample(Instant, Traffic),
    Udp(UdpTelemetry),
}

fn parse_port(config: impl BufRead) -> Option<u16> {
    for line in config.lines() {
        let line = line.ok()?;
        let key_value = line.trim_start_matches('\u{feff}').split('#').next()?;
        let Some((key, value)) = key_value.split_once('=') else {
            continue;
        };
        if key.trim() == "port" {
            let value = value.trim();
            if !value.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            return value.parse().ok().filter(|port| VALID_PORTS.contains(port));
        }
    }
    None
}

fn rubylight_port() -> Option<u16> {
    // Rubylight's Windows service uses this single Butterpollo config.
    let path = std::path::PathBuf::from(std::env::var_os("PROGRAMDATA")?)
        .join("Butterpollo/config/sunshine.conf");
    let file = std::fs::File::open(path).ok()?;
    if file.metadata().ok()?.len() > 1024 * 1024 {
        return None;
    }
    parse_port(BufReader::new(file))
}

fn probe(port: u16) -> Option<u64> {
    server_info(SocketAddrV4::new(Ipv4Addr::LOCALHOST, port))
        .as_ref()
        .and_then(peer_hint)
}

fn select_host(
    explicit: Option<u16>,
    configured: impl FnOnce() -> Option<u16>,
    mut check: impl FnMut(u16) -> Option<u64>,
) -> Option<(u16, u64)> {
    if let Some(port) = explicit {
        return check(port).map(|peer| (port, peer));
    }
    if let Some(port) = configured().filter(|&p| p != DEFAULT_PORT)
        && let Some(peer) = check(port)
    {
        return Some((port, peer));
    }
    check(DEFAULT_PORT).map(|peer| (DEFAULT_PORT, peer))
}

// FNV-1a makes the same host keep its USB route across restarts. The Switch
// still authenticates the host via the normal pinned pairing certificate.
fn peer_hint(info: &artemis_host::ServerInfo) -> Option<u64> {
    let mut key = info.unique_id.trim();
    if key.is_empty() {
        key = info.hostname.trim();
    }
    if key.is_empty() {
        return None;
    }
    let id = key.bytes().fold(0xcbf29ce484222325u64, |h, b| {
        (h ^ b as u64).wrapping_mul(0x100000001b3)
    });
    Some(id.max(1))
}

#[derive(Default)]
pub struct Bulk {
    helper: Option<Helper>,
    target: Option<(u16, u64)>,
    checked: Option<Instant>,
    missed_checks: u8,
}
impl Bulk {
    pub fn running(&self) -> bool {
        self.helper.is_some()
    }
    pub fn traffic(&self) -> Option<Traffic> {
        let (at, traffic) = self.helper.as_ref()?.sample?;
        (at.elapsed() < Duration::from_millis(2500)).then_some(traffic)
    }
    #[allow(dead_code)]
    pub fn udp_telemetry(&self) -> Option<UdpTelemetry> {
        self.helper.as_ref()?.udp
    }
    pub fn recheck(&mut self) {
        self.checked = None;
    }
    pub fn port(&self) -> Option<u16> {
        self.target.map(|(port, _)| port)
    }
    pub fn poll(&mut self, explicit: Option<u16>) -> State {
        if explicit.is_some_and(|port| !VALID_PORTS.contains(&port)) {
            return State::InvalidPort;
        }
        if self.helper.is_none()
            || self
                .checked
                .is_none_or(|t| t.elapsed() >= Duration::from_secs(10))
        {
            self.checked = Some(Instant::now());
            // Do not switch hosts underneath a live session. When the helper
            // exits or the host stays unavailable, read the config afresh.
            let active = self.helper.as_ref().and(self.port());
            let Some((port, peer)) = select_host(explicit.or(active), rubylight_port, probe) else {
                // A busy pairing handler can delay /serverinfo. Avoid tearing
                // down a working USB session for one missed HTTP response.
                if let Some(helper) = self.helper.as_mut() {
                    self.missed_checks += 1;
                    if self.missed_checks < 3 {
                        return helper.poll();
                    }
                }
                self.helper = None;
                self.target = None;
                return State::NoHost;
            };
            self.missed_checks = 0;
            if self.target != Some((port, peer)) {
                self.helper = None;
                self.target = Some((port, peer));
            }
            if self.helper.is_none() {
                self.helper = match Helper::start(port, peer) {
                    Ok(h) => Some(h),
                    Err(e) => {
                        eprintln!("Cannot start Aria Link USB helper: {e}");
                        return State::HelperError;
                    }
                };
            }
        }
        let state = self.helper.as_mut().unwrap().poll();
        if !matches!(state, State::Waiting | State::Ready) {
            self.helper = None;
        }
        state
    }
}

struct Helper {
    child: Child,
    events: mpsc::Receiver<Event>,
    sample: Option<(Instant, Traffic)>,
    udp: Option<UdpTelemetry>,
    readers: Vec<thread::JoinHandle<()>>,
    ready: bool,
    started: Instant,
}

impl Helper {
    fn start(port: u16, peer: u64) -> io::Result<Self> {
        let mut bytes = [0; 8];
        getrandom::fill(&mut bytes).map_err(|_| io::Error::other("Session ID unavailable"))?;
        let nonce = u64::from_le_bytes(bytes).max(1);
        let program = std::env::current_exe()?
            .with_file_name(format!("aria-link-usb{}", std::env::consts::EXE_SUFFIX));
        let mut cmd = Command::new(program);
        cmd.arg("link")
            .arg(port.to_string())
            .arg(peer.to_string())
            .arg(nonce.to_string());
        Self::spawn(cmd)
    }

    fn spawn(mut cmd: Command) -> io::Result<Self> {
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let (tx, events) = mpsc::sync_channel(16);
        let readers = vec![
            read_events(child.stdout.take().unwrap(), tx.clone(), true),
            read_events(child.stderr.take().unwrap(), tx, false),
        ];
        Ok(Self {
            child,
            events,
            readers,
            sample: None,
            udp: None,
            ready: false,
            started: Instant::now(),
        })
    }

    fn poll(&mut self) -> State {
        let running = matches!(self.child.try_wait(), Ok(None));
        if !running {
            // Collect final diagnostics even when both pipes close together.
            for reader in self.readers.drain(..) {
                let _ = reader.join();
            }
        }
        for event in self.events.try_iter() {
            match event {
                Event::Status(State::Ready) => self.ready = true,
                Event::Status(state) => return state,
                Event::Sample(at, data) if self.ready => {
                    self.sample = (data.elapsed_ms > 0).then_some((at, data));
                }
                Event::Sample(..) => {}
                Event::Udp(data) if self.ready => {
                    self.udp = Some(data);
                }
                Event::Udp(..) => {}
            }
        }
        if !running || (!self.ready && self.started.elapsed() > Duration::from_secs(6)) {
            State::SocketError
        } else if self.ready {
            State::Ready
        } else {
            State::Waiting
        }
    }
}

impl Drop for Helper {
    fn drop(&mut self) {
        // End the helper's lifetime lease. A disconnected transfer can take
        // up to two seconds to time out. Bound shutdown even for a hung driver.
        drop(self.child.stdin.take());
        let deadline = Instant::now() + Duration::from_millis(2300);
        while matches!(self.child.try_wait(), Ok(None)) {
            if Instant::now() >= deadline {
                let _ = self.child.kill();
                let _ = self.child.wait();
                break;
            }
            thread::sleep(Duration::from_millis(25));
        }
    }
}

fn read_events(
    pipe: impl Read + Send + 'static,
    tx: mpsc::SyncSender<Event>,
    stdout: bool,
) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        for line in BufReader::new(pipe).lines().map_while(Result::ok) {
            let state = if stdout && line == "ARIA_LINK_READY" {
                State::Ready
            } else if stdout {
                if let Some(data) = Traffic::parse(&line) {
                    let _ = tx.try_send(Event::Sample(Instant::now(), data));
                } else if let Some(data) = UdpTelemetry::parse(&line) {
                    let _ = tx.try_send(Event::Udp(data));
                }
                continue;
            } else if line.contains("No probe detected") {
                State::NoCable
            } else if line.contains("Current driver:") {
                State::Driver
            } else if line.contains("Multiple devices")
                || line.contains("Product mismatch")
                || line.contains("Unexpected descriptor")
            {
                State::WrongDevice
            } else {
                eprintln!("{line}");
                continue;
            };
            let _ = tx.try_send(Event::Status(state));
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    #[test]
    fn rubylight_reads_only_the_exact_http_port() {
        assert_eq!(
            parse_port(&b"\xEF\xBB\xBFport = 48589\r\n"[..]),
            Some(48589)
        );
        assert_eq!(
            parse_port(&b"#port=12000\nhttps_port=50000\n  port = 48589 # override\n"[..]),
            Some(48589)
        );
        for invalid in [
            "",
            "# port=47989",
            "web_port=48589",
            "port=+48589",
            "port=65515",
            "port=-2",
            "port=1028",
            "port=48589abc",
        ] {
            assert_eq!(parse_port(invalid.as_bytes()), None, "{invalid}");
        }
    }

    #[test]
    fn only_try_explicit_or_configured_then_default() {
        let mut calls = vec![];
        let mut unavailable = |port| {
            calls.push(port);
            None
        };
        assert_eq!(
            select_host(
                Some(48888),
                || panic!("explicit port must bypass config"),
                &mut unavailable
            ),
            None
        );
        assert_eq!(select_host(None, || Some(48589), &mut unavailable), None);
        assert_eq!(
            select_host(None, || Some(DEFAULT_PORT), &mut unavailable),
            None
        );
        assert_eq!(calls, [48888, 48589, DEFAULT_PORT, DEFAULT_PORT]);
        assert_eq!(
            select_host(None, || Some(48589), |p| (p == DEFAULT_PORT).then_some(12)),
            Some((DEFAULT_PORT, 12))
        );
    }

    #[test]
    fn configured_port_requires_valid_local_serverinfo() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let worker = thread::spawn(move || {
            let (mut c, _) = listener.accept().unwrap();
            let mut buf = [0; 1024];
            let n = c.read(&mut buf).unwrap();
            assert!(buf[..n].starts_with(b"GET /serverinfo?"));
            let body = r#"<root status_code="200"><hostname>Rubylight</hostname><uniqueid>PC1</uniqueid><appversion>7.1.0</appversion><currentgame>0</currentgame><state>MJOLNIR_SERVER_FREE</state><PairStatus>0</PairStatus><ServerCodecModeSupport>1</ServerCodecModeSupport></root>"#;
            write!(
                c,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        });
        let result = select_host(
            None,
            || Some(port),
            |p| {
                assert_eq!(p, port);
                probe(p)
            },
        );
        assert_eq!(result.unwrap().0, port);
        worker.join().unwrap();
    }

    #[test]
    fn stable_route_prefers_id_and_rejects_unknown_hosts() {
        let xml = |name: &str, id: &str| {
            format!(
                r#"<root status_code="200"><hostname>{name}</hostname><uniqueid>{id}</uniqueid><appversion>7.1.0</appversion><currentgame>0</currentgame><state>MJOLNIR_SERVER_FREE</state><PairStatus>0</PairStatus><ServerCodecModeSupport>1</ServerCodecModeSupport></root>"#
            )
        };
        let route = |name, id| peer_hint(&artemis_host::parse_server_info(&xml(name, id)).unwrap());
        assert_eq!(route("PC", "device1"), route("relabelled", "device1"));
        assert_ne!(route("PC", "device1"), route("PC", "device2"));
        assert_ne!(route("PC", ""), route("Other", ""));
        assert_eq!(route("", ""), None);
        assert!(route("PC", "").is_some_and(|n| n != 0));
    }

    #[test]
    fn helper_process_fixture() {
        let Ok(scenario) = std::env::var("ARIA_TEST_HELPER") else {
            return;
        };
        match scenario.as_str() {
            "ready" | "live" => {
                println!("Detected test device");
                println!("ARIA_LINK_READY");
                if scenario == "live" {
                    println!("ARIA_LINK_TRAFFIC 12345 30800000 340100");
                }
                std::io::stdout().flush().unwrap();
                let _ = std::io::stdin().read(&mut [0]);
            }
            "unplugged" => eprintln!("STOP | No probe detected. Open Aria Link on your Switch"),
            "driver" => eprintln!("STOP | Current driver: None. See README for WinUSB setup."),
            "error" => eprintln!("STOP | Cannot open probe."),
            _ => panic!("unknown scenario"),
        }
    }

    #[test]
    fn traffic_requires_valid_fresh_samples_from_the_live_helper() {
        for line in [
            "42 0 4",
            "ARIA_LINK_TRAFFIC 1 2",
            "ARIA_LINK_TRAFFIC -1 2 3",
            "ARIA_LINK_TRAFFIC 1 2 3 4",
        ] {
            assert_eq!(Traffic::parse(line), None);
        }
        let mut bulk = Bulk {
            helper: Some(fixture("live")),
            ..Bulk::default()
        };
        let deadline = Instant::now() + Duration::from_secs(5);
        while bulk.traffic().is_none() {
            bulk.helper.as_mut().unwrap().poll();
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            bulk.traffic(),
            Some(Traffic {
                elapsed_ms: 12345,
                to_switch_bps: 30_800_000,
                to_pc_bps: 340_100
            })
        );
        bulk.helper.as_mut().unwrap().sample.as_mut().unwrap().0 -= Duration::from_secs(3);
        assert!(bulk.traffic().is_none());
    }

    fn fixture(scenario: &str) -> Helper {
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args([
                "--exact",
                "bulk::tests::helper_process_fixture",
                "--nocapture",
            ])
            .env("ARIA_TEST_HELPER", scenario);
        Helper::spawn(command).unwrap()
    }

    fn wait_for(helper: &mut Helper, expected: State) {
        let start = Instant::now();
        loop {
            let state = helper.poll();
            if state != State::Waiting {
                assert_eq!(state, expected);
                return;
            }
            assert!(start.elapsed() < Duration::from_secs(5));
            thread::sleep(Duration::from_millis(10));
        }
    }
    #[test]
    fn helper_requires_confirmation_and_stops_when_pipe_closes() {
        for (scenario, state) in [
            ("unplugged", State::NoCable),
            ("driver", State::Driver),
            ("error", State::SocketError),
        ] {
            wait_for(&mut fixture(scenario), state);
        }
        let mut helper = fixture("ready");
        wait_for(&mut helper, State::Ready);
        drop(helper.child.stdin.take());
        assert!(helper.child.wait().unwrap().success());
        assert_eq!(helper.poll(), State::SocketError);
        wait_for(&mut fixture("ready"), State::Ready);
    }
    #[test]
    fn transient_host_failure_does_not_break_the_active_session() {
        let mut helper = fixture("ready");
        wait_for(&mut helper, State::Ready);
        let mut bulk = Bulk {
            helper: Some(helper),
            ..Bulk::default()
        };
        // Serve invalid HTTP for each check rather than touching a real host.
        let server = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = server.local_addr().unwrap().port();
        let worker = thread::spawn(move || {
            for _ in 0..3 {
                let (mut c, _) = server.accept().unwrap();
                let mut buf = [0; 1024];
                let _ = c.read(&mut buf).unwrap();
                c.write_all(b"HTTP/1.1 503 Busy\r\nConnection: close\r\n\r\n")
                    .unwrap();
            }
        });
        for expected in [State::Ready, State::Ready, State::NoHost] {
            bulk.recheck();
            assert_eq!(bulk.poll(Some(port)), expected);
        }
        assert!(!bulk.running());
        worker.join().unwrap();
    }

    #[test]
    fn refuses_unrelated_http_service_before_opening_usb() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let worker = thread::spawn(move || {
            let (mut c, _) = listener.accept().unwrap();
            let mut buf = [0; 1024];
            let _ = c.read(&mut buf).unwrap();
            c.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\nConnection: close\r\n\r\nfoo")
                .unwrap();
        });
        let mut bulk = Bulk::default();
        assert_eq!(bulk.poll(Some(port)), State::NoHost);
        assert!(!bulk.running());
        worker.join().unwrap();
    }

    #[test]
    fn parses_udp_telemetry_without_disturbing_traffic_parser() {
        let line = "ARIA_LINK_UDP 2097152 262144 1200 1 0 0 0 1190 2 15 10035";
        assert_eq!(Traffic::parse(line), None);
        assert_eq!(
            UdpTelemetry::parse(line),
            Some(UdpTelemetry {
                video_rcvbuf: 2_097_152,
                video_sndbuf: 262_144,
                sent_datagrams: 1200,
                send_would_block: 1,
                send_errors: 0,
                recv_errors: 0,
                dropped_oversized: 0,
                video_rtp_packets: 1190,
                video_rtp_gaps: 2,
                max_batch: 15,
                last_errno: 10035,
            })
        );
        assert_eq!(UdpTelemetry::parse("ARIA_LINK_UDP 1 2"), None);
    }
}
