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
    peer: Option<u64>,
    checked: Option<Instant>,
    missed_checks: u8,
}
impl Bulk {
    pub fn running(&self) -> bool {
        self.helper.is_some()
    }
    pub fn recheck(&mut self) {
        self.checked = None;
    }
    pub fn poll(&mut self, port: u16) -> State {
        if !(1029..=65514).contains(&port) {
            return State::InvalidPort;
        }
        if self.helper.is_none()
            || self
                .checked
                .is_none_or(|t| t.elapsed() >= Duration::from_secs(10))
        {
            let addr = SocketAddrV4::new(Ipv4Addr::LOCALHOST, port);
            self.checked = Some(Instant::now());
            let Some(peer) = server_info(addr).as_ref().and_then(peer_hint) else {
                // A busy pairing handler can delay /serverinfo. Avoid tearing
                // down a working USB session for one missed HTTP response.
                if let Some(helper) = self.helper.as_mut() {
                    self.missed_checks += 1;
                    if self.missed_checks < 3 {
                        return helper.poll();
                    }
                }
                self.helper = None;
                return State::NoHost;
            };
            self.missed_checks = 0;
            if self.peer != Some(peer) {
                self.helper = None;
            }
            if self.helper.is_none() {
                self.helper = match Helper::start(port, peer) {
                    Ok(h) => Some(h),
                    Err(e) => {
                        eprintln!("Cannot start Aria Link USB helper: {e}");
                        return State::HelperError;
                    }
                };
                self.peer = Some(peer);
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
    events: mpsc::Receiver<State>,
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
        let (tx, events) = mpsc::channel();
        let readers = vec![
            read_events(child.stdout.take().unwrap(), tx.clone(), true),
            read_events(child.stderr.take().unwrap(), tx, false),
        ];
        Ok(Self {
            child,
            events,
            readers,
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
            if event == State::Ready {
                self.ready = true;
            } else {
                return event;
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
    tx: mpsc::Sender<State>,
    stdout: bool,
) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        for line in BufReader::new(pipe).lines().map_while(Result::ok) {
            let state = if stdout && line == "ARIA_LINK_READY" {
                State::Ready
            } else if stdout {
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
            let _ = tx.send(state);
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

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
            "ready" => {
                println!("Detected test device");
                println!("ARIA_LINK_READY");
                std::io::stdout().flush().unwrap();
                let _ = std::io::stdin().read(&mut [0]);
            }
            "unplugged" => eprintln!("STOP | No probe detected. Open Test USB display link"),
            "driver" => eprintln!("STOP | Current driver: None. See README for WinUSB setup."),
            "error" => eprintln!("STOP | Cannot open probe."),
            _ => panic!("unknown scenario"),
        }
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
            assert_eq!(bulk.poll(port), expected);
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
        assert_eq!(bulk.poll(port), State::NoHost);
        assert!(!bulk.running());
        worker.join().unwrap();
    }
}
