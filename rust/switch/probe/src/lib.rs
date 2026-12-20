#[cfg(not(any(
    test,
    all(target_os = "horizon", target_arch = "aarch64", target_env = "newlib")
)))]
compile_error!("Use rust/switch/archive.sh --probe to test Switch std");

#[cfg(target_os = "horizon")]
#[path = "../../entropy.rs"]
mod entropy;

use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream, UdpSocket};
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

const LOCAL: (Ipv4Addr, u16) = (Ipv4Addr::LOCALHOST, 0);
const LIMIT: Duration = Duration::from_secs(1);
#[cfg(not(test))]
const ROOT: &str = "sdmc:/";
#[cfg(test)]
const ROOT: &str = env!("CARGO_MANIFEST_DIR");

fn worker() -> io::Result<()> {
    let value = thread::Builder::new().spawn(|| 42)?.join();
    match value {
        Ok(42) => Ok(()),
        _ => Err(io::Error::other("worker failed")),
    }
}

fn storage(root: &Path) -> io::Result<()> {
    if !root.metadata()?.is_dir() {
        return Err(io::Error::other("expected a directory"));
    }
    // Exercise readdir without printing any file names or modifying storage.
    let _ = root.read_dir()?.next().transpose()?;
    Ok(())
}

fn tcp() -> io::Result<()> {
    let listener = TcpListener::bind(LOCAL)?;
    listener.set_nonblocking(true)?;
    let mut sender = TcpStream::connect_timeout(&listener.local_addr()?, LIMIT)?;
    let start = Instant::now();
    let (mut receiver, peer) = loop {
        match listener.accept() {
            Err(e) if e.kind() == io::ErrorKind::WouldBlock && start.elapsed() < LIMIT => {
                thread::sleep(Duration::from_millis(5))
            }
            result => break result?,
        }
    };
    if peer != sender.local_addr()? {
        return Err(io::Error::other("unexpected TCP peer"));
    }
    receiver.set_nonblocking(false)?;
    receiver.set_read_timeout(Some(LIMIT))?;
    sender.set_write_timeout(Some(LIMIT))?;
    sender.write_all(b"NX")?;
    let mut data = [0; 2];
    receiver.read_exact(&mut data)?;
    if data != *b"NX" {
        return Err(io::Error::other("TCP payload mismatch"));
    }
    Ok(())
}

fn udp() -> io::Result<()> {
    let receiver = UdpSocket::bind(LOCAL)?;
    let sender = UdpSocket::bind(LOCAL)?;
    receiver.set_read_timeout(Some(LIMIT))?;
    sender.set_write_timeout(Some(LIMIT))?;
    sender.send_to(b"NX", receiver.local_addr()?)?;
    let mut data = [0; 3];
    let (size, peer) = receiver.recv_from(&mut data)?;
    if peer != sender.local_addr()? || &data[..size] != b"NX" {
        return Err(io::Error::other("UDP sender or payload mismatch"));
    }
    Ok(())
}

// Exercise the same TTL option as mDNS, without joining a group or sending
// any multicast packets. Both options take one byte in the libnx ABI.
fn multicast_options() -> io::Result<()> {
    let socket = UdpSocket::bind(LOCAL)?;
    socket.set_multicast_ttl_v4(255)?;
    if socket.multicast_ttl_v4()? != 255 {
        return Err(io::Error::other("IPv4 multicast TTL did not round trip"));
    }
    // A no-op setter could otherwise pass with the default enabled.
    for enabled in [false, true] {
        socket.set_multicast_loop_v4(enabled)?;
        if socket.multicast_loop_v4()? != enabled {
            return Err(io::Error::other("IPv4 multicast loop did not round trip"));
        }
    }
    Ok(())
}

// Exercise overlapping BSD calls without reaching a LAN host. The sender
// must still be able to send while the receive workers wait on separate ports.
fn concurrent_udp() -> io::Result<()> {
    use std::sync::mpsc;

    const READERS: u8 = 4;
    let sender = UdpSocket::bind(LOCAL)?;
    sender.set_write_timeout(Some(LIMIT))?;
    let source = sender.local_addr()?;
    let mut ports = Vec::new();
    let mut sockets = Vec::new();
    for id in 0..READERS {
        let socket = UdpSocket::bind(LOCAL)?;
        socket.set_read_timeout(Some(LIMIT))?;
        ports.push((id, socket.local_addr()?));
        sockets.push((id, socket));
    }

    thread::scope(|scope| {
        let (ready, waiting) = mpsc::channel();
        let mut workers = Vec::new();
        for (id, socket) in sockets {
            let ready = ready.clone();
            workers.push(thread::Builder::new().spawn_scoped(scope, move || {
                let mut data = [0; 3];
                ready
                    .send(())
                    .map_err(|_| io::Error::other("probe stopped"))?;
                let (size, peer) = socket.recv_from(&mut data)?;
                if peer != source || data[..size] != [b'N', id] {
                    return Err(io::Error::other("concurrent UDP delivery mismatch"));
                }
                Ok(())
            })?);
        }
        drop(ready);
        for _ in 0..READERS {
            waiting
                .recv_timeout(LIMIT)
                .map_err(|_| io::Error::other("UDP worker unavailable"))?;
        }
        for (id, port) in ports {
            sender.send_to(&[b'N', id], port)?;
        }
        for worker in workers {
            worker
                .join()
                .map_err(|_| io::Error::other("UDP worker failed"))??;
        }
        Ok(())
    })
}

type Check = (&'static str, fn() -> io::Result<()>);
const CHECKS: &[Check] = &[
    ("System randomness", || {
        getrandom::fill(&mut [0; 32]).map_err(|_| io::Error::other("random service failed"))
    }),
    ("Worker start and join", worker),
    ("SD directory (read only)", || storage(Path::new(ROOT))),
    ("TCP loopback", tcp),
    ("UDP loopback", udp),
    ("IPv4 multicast options", multicast_options),
    ("Concurrent UDP loopback", concurrent_udp),
];

#[cfg(target_os = "horizon")]
fn close_requested() -> bool {
    extern "C" {
        fn artemis_poll_input() -> u64;
    }
    // SAFETY: main.c owns the initialized console and pad for this entire
    // callback. Poll on the applet thread to flush output and process exit.
    let buttons = unsafe { artemis_poll_input() };
    buttons == u64::MAX || buttons & ((1 << 1) | (1 << 10)) != 0
}

#[cfg(target_os = "horizon")]
#[no_mangle]
pub extern "C" fn artemis_main(_argc: i32, _argv: *const *const std::ffi::c_char) -> i32 {
    let mut out = io::stdout().lock();
    let _ = writeln!(out, "AriaNX-Rust Probe\nB or + to close.\n");
    let mut failed = false;
    for &(label, check) in CHECKS {
        let _ = writeln!(out, "Checking {label}...");
        let _ = out.flush();
        if close_requested() {
            return 1;
        }
        match check() {
            Ok(()) => {
                let _ = writeln!(out, "  PASS");
            }
            Err(err) => {
                failed = true;
                let _ = writeln!(out, "  FAIL {err}");
            }
        }
    }
    let _ = writeln!(out, "\nChecks finished. Press B or + to exit.");
    let _ = out.flush();
    drop(out);
    while !close_requested() {
        thread::sleep(Duration::from_millis(16));
    }
    i32::from(failed)
}

#[test]
fn smoke_test_with_a_host_directory() {
    for &(label, check) in CHECKS {
        check().unwrap_or_else(|err| panic!("{label}: {err}"));
    }
}
