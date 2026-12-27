use nusb::{
    MaybeFuture,
    transfer::{Bulk, In, Out},
};
use std::{
    error::Error,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const TIMEOUT: Duration = Duration::from_secs(2);
const SAMPLES: usize = 100;

fn ping(session: u128, sequence: u32) -> [u8; 32] {
    let mut bytes = [0; 32];
    bytes[..12].copy_from_slice(b"ARIAUSB1PING");
    bytes[12..28].copy_from_slice(&session.to_le_bytes());
    bytes[28..].copy_from_slice(&sequence.to_le_bytes());
    bytes
}

fn matches_reply(mut request: [u8; 32], reply: &[u8]) -> bool {
    request[9] = b'O';
    request == reply
}

use std::{
    env,
    fs::{self, File},
    io::Write,
    net::{Ipv4Addr, UdpSocket},
    process::ExitCode,
};
type Outcome<T> = Result<T, Box<dyn Error>>;
const HOST: Ipv4Addr = Ipv4Addr::new(192, 168, 247, 2);

mod pump;
mod queue;
mod stress;
struct BulkTiming {
    submitted: Instant,
    out: Duration,
    rtt: Duration,
}

type Pipes = (nusb::Endpoint<Bulk, Out>, nusb::Endpoint<Bulk, In>);
fn open_pipes(strict: bool) -> Outcome<Pipes> {
    let mut devices = nusb::list_devices()
        .wait()?
        .filter(|d| d.vendor_id() == 0x1209 && d.product_id() == 2);
    let info = devices.next().ok_or(
        "No probe detected. Open Test USB display link on the Switch and check the cable.",
    )?;
    if devices.next().is_some() {
        return Err("Multiple devices share the test ID. Disconnect the others.".into());
    }
    println!(
        "Detected {} | negotiated speed {:?}",
        info.product_string().unwrap_or("USB device"),
        info.speed()
    );
    if (strict && info.product_string().is_none())
        || info
            .product_string()
            .is_some_and(|name| name != "AriaNX Bulk Probe")
    {
        return Err("Product mismatch. Refusing to access a different device.".into());
    }
    #[cfg(windows)]
    if !info
        .driver()
        .is_some_and(|d| d.eq_ignore_ascii_case("winusb"))
    {
        return Err(format!(
            "Current driver: {:?}. See README for WinUSB setup. No driver changed.",
            info.driver()
        )
        .into());
    }
    let device = info
        .open()
        .wait()
        .map_err(|e| format!("Cannot open probe. Check USB permissions or driver. {e}"))?;
    let config = device.active_configuration()?;
    let mut settings = config.interface_alt_settings();
    let i = settings.next().ok_or("No active USB interface")?;
    if settings.next().is_some()
        || (
            i.interface_number(),
            i.alternate_setting(),
            i.class(),
            i.protocol(),
        ) != (0, 0, 255, 1)
        // Switch builds before Alpha 25 test 3 use subclass 65.
        || !matches!(i.subclass(), 65 | 66)
        || i.endpoints().count() != 2
    {
        return Err("Unexpected descriptor. Update this tool and AriaNX to the same version. Nothing was sent.".into());
    }
    let interface = device.claim_interface(0).wait()?;
    Ok((
        interface.endpoint::<Bulk, Out>(0x01)?,
        interface.endpoint::<Bulk, In>(0x81)?,
    ))
}
fn open_bulk() -> Outcome<impl FnMut(u128, u32, usize) -> Outcome<BulkTiming>> {
    let (mut out, mut input) = open_pipes(false)?;
    println!("Interface 0 open. Checking both directions...");
    Ok(move |session, seq, size: usize| {
        let mut request = ping(session, seq);
        // Size zero negotiates a load of `seq` bytes. CAPS means 16 KiB and
        // also works on builds without larger receives.
        let (ask, answer) = match seq {
            32768 => (b"L32K", b"L32K"),
            65536 => (b"L64K", b"L64K"),
            131072 => (b"L128", b"L128"),
            _ => (b"CAPS", b"L16K"),
        };
        if size == 0 {
            request[8..12].copy_from_slice(ask);
        }
        let mut data = request.to_vec();
        data.resize(size.max(32), 0xa5);
        let tx = data.into();
        let rx = input.allocate(1024);
        let start = Instant::now();
        let sent = out.transfer_blocking(tx, TIMEOUT);
        sent.status.map_err(|e| format!("OUT failed: {e}"))?;
        if sent.actual_len != size.max(32) {
            return Err("Short OUT".into());
        }
        let out_time = start.elapsed();
        let remaining = TIMEOUT.checked_sub(out_time).ok_or("OUT timeout")?;
        let reply = input.transfer_blocking(rx, remaining);
        let elapsed = start.elapsed();
        reply.status.map_err(|e| format!("IN failed: {e}"))?;
        if size == 0 {
            request[8..12].copy_from_slice(answer);
            if request != reply.buffer[..] {
                return Err("Unsupported probe".into());
            }
        } else if !matches_reply(request, &reply.buffer) {
            return Err("Invalid or stale PONG".into());
        }
        Ok(BulkTiming {
            submitted: start,
            out: out_time,
            rtt: elapsed,
        })
    })
}

fn ncm_round(socket: &UdpSocket, session: u128, seq: u32) -> Outcome<Duration> {
    let tag = format!("{:016x}", (session as u64).wrapping_add(seq as u64));
    let request = format!("ARIANX/1 OFFER {tag} 47989");
    let expected = format!("ARIANX/1 ACK {tag}");
    let mut buffer = [0; 128];
    let start = Instant::now();
    socket.send(request.as_bytes())?;
    let n = socket.recv(&mut buffer)?;
    let elapsed = start.elapsed();
    if &buffer[..n] != expected.as_bytes() {
        return Err("Invalid or stale ACK".into());
    }
    Ok(elapsed)
}

fn open_ncm() -> Outcome<impl FnMut(u128, u32) -> Outcome<Duration>> {
    let adapters: Vec<_> = if_addrs::get_if_addrs()?
        .into_iter()
        .filter(|i| i.is_oper_up() && i.ip() == HOST)
        .collect();
    if adapters.len() != 1
        || !matches!(&adapters[0].addr,if_addrs::IfAddr::V4(v) if v.prefixlen==30)
    {
        return Err("Expected exactly one active 192.168.247.2/30 adapter. Record Switch state, NCM stage and last request.".into());
    }
    let socket = UdpSocket::bind((HOST, 0))?;
    socket.connect("192.168.247.1:49371")?;
    socket.set_read_timeout(Some(TIMEOUT))?;
    socket.set_write_timeout(Some(TIMEOUT))?;
    Ok(move |session, seq| ncm_round(&socket, session, seq))
}

fn summarize(times: &[Duration]) -> Outcome<String> {
    if times.len() != SAMPLES + 1 {
        return Err("Incomplete run".into());
    }
    let ms = |v: &Duration| v.as_secs_f64() * 1000.;
    let mut warm: Vec<_> = times[1..].iter().map(ms).collect();
    warm.sort_by(f64::total_cmp);
    Ok(format!(
        "PASS | first {:.3} ms | 100 warm replies | mean {:.3} ms | p99 {:.3} ms | max {:.3} ms",
        ms(&times[0]),
        warm.iter().sum::<f64>() / SAMPLES as f64,
        warm[98],
        warm[99]
    ))
}

fn collect(
    session: u128,
    times: &mut Vec<Duration>,
    mut transfer: impl FnMut(u128, u32) -> Outcome<Duration>,
) -> Outcome<String> {
    for seq in 0..=SAMPLES {
        let elapsed = transfer(session, seq as u32).map_err(|e| format!("sample {seq}: {e}"))?;
        if elapsed > TIMEOUT {
            return Err(format!("sample {seq} exceeded two seconds").into());
        }
        times.push(elapsed);
    }
    summarize(times)
}

fn run() -> Outcome<()> {
    let mode = env::args().nth(1).unwrap_or_default();
    if mode == "--smoke" {
        let _ = aria_usb_link::Host::new(aria_usb_link::Link {
            nonce: 1,
            peer: 1,
            base: 47989,
        })?;
        println!("Aria Link helper OK");
        return Ok(());
    }
    if mode == "link" {
        return pump::run();
    }
    if mode == "queue" {
        return queue::run();
    }
    if mode == "stress" {
        return stress::run();
    }
    let version = match mode.as_str() {
        "ncm" => "2.0.0-alpha.18.test.13",
        "bulk" => "2.0.0-alpha.18.test.14",
        _ => {
            return Err(
                "Usage: aria-compare ncm | bulk | stress <32|16384|32768|65536|131072> <seconds> <Mbps...> | queue <seconds> <depth...>".into(),
            );
        }
    };
    let os = env::consts::OS;
    let session = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    fs::create_dir_all("results")?;
    let path = format!("results/{mode}-{os}-{session}");
    let mut log = File::create_new(format!("{path}.txt"))?;
    let mut csv = File::create_new(format!("{path}.csv"))?;
    let title = format!("{mode} | expected {version} | {os} | {session} UTC epoch ns");
    println!("{title}");
    writeln!(log, "{title}")?;
    writeln!(
        csv,
        "transport,os,expected_version,run_id,sample,phase,rtt_ms"
    )?;
    let mut times = Vec::with_capacity(SAMPLES + 1);
    let result = if mode == "bulk" {
        open_bulk()
            .and_then(|mut link| collect(session, &mut times, |s, q| link(s, q, 32).map(|t| t.rtt)))
    } else {
        open_ncm().and_then(|link| collect(session, &mut times, link))
    };
    // Write samples after the loop to keep file I/O out of the measurements.
    for (seq, t) in times.iter().enumerate() {
        let phase = if seq == 0 { "first" } else { "warm" };
        writeln!(
            csv,
            "{mode},{os},{version},{session},{seq},{phase},{:.6}",
            t.as_secs_f64() * 1000.
        )?;
    }
    println!("Saved {path}.txt and .csv");
    match result {
        Ok(summary) => {
            writeln!(log, "{summary}")?;
            println!("{summary}");
            Ok(())
        }
        Err(e) => {
            writeln!(log, "STOP after {} verified replies | {e}", times.len())?;
            Err(e)
        }
    }
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("STOP | {e}");
            ExitCode::FAILURE
        }
    }
}

#[test]
fn exact_packet_and_stale_reply() {
    let session = u128::from_le_bytes(*b"0123456789abcdef");
    let seq = u32::from_le_bytes(*b"ghij");
    let packet = ping(session, seq);
    assert_eq!(&packet, b"ARIAUSB1PING0123456789abcdefghij");
    let reply = b"ARIAUSB1PONG0123456789abcdefghij";
    assert!(matches_reply(packet, reply));
    assert!(!matches_reply(packet, &reply[..31]));
    assert!(!matches_reply(packet, &packet));
    assert!(!matches_reply(ping(session, seq + 1), reply));
    assert!(!matches_reply(ping(session + 1, seq), reply));
}

#[test]
fn timed_samples_exclude_first_and_keep_outliers() {
    let mut samples = vec![];
    let text = collect(1, &mut samples, |_, seq| {
        Ok(Duration::from_millis(if seq == 0 {
            1500
        } else {
            seq as u64
        }))
    })
    .unwrap();
    assert!(text.contains("mean 50.500 ms | p99 99.000 ms | max 100.000 ms"));
    samples.clear();
    assert!(
        collect(2, &mut samples, |_, seq| if seq == 4 {
            Err("unplugged".into())
        } else {
            Ok(Duration::ZERO)
        })
        .is_err()
    );
    assert_eq!(samples.len(), 4);
    assert!(summarize(&samples).is_err());
}

#[test]
fn ncm_loopback_rejects_stale_reply() {
    let peer = UdpSocket::bind("127.0.0.1:0").unwrap();
    let host = UdpSocket::bind("127.0.0.1:0").unwrap();
    host.connect(peer.local_addr().unwrap()).unwrap();
    host.set_read_timeout(Some(TIMEOUT)).unwrap();
    peer.set_read_timeout(Some(TIMEOUT)).unwrap();
    let worker = std::thread::spawn(move || {
        let mut b = [0; 128];
        for seq in 0..2 {
            let (n, addr) = peer.recv_from(&mut b).unwrap();
            assert_eq!(
                &b[..n],
                format!("ARIANX/1 OFFER {seq:016x} 47989").as_bytes()
            );
            peer.send_to(b"ARIANX/1 ACK 0000000000000000", addr)
                .unwrap();
        }
    });
    ncm_round(&host, 0, 0).unwrap();
    assert!(
        ncm_round(&host, 0, 1)
            .unwrap_err()
            .to_string()
            .contains("stale")
    );
    worker.join().unwrap();
}
