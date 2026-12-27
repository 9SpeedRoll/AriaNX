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

fn run() -> Result<(), Box<dyn Error>> {
    println!("AriaNX USB bulk probe | private test 1209:0002");
    let mut devices = nusb::list_devices()
        .wait()?
        .filter(|d| d.vendor_id() == 0x1209 && d.product_id() == 2);
    let info = devices.next().ok_or(
        "No probe detected. Open Test USB display link on the Switch and check the cable.",
    )?;
    if devices.next().is_some() {
        return Err("Multiple devices share the test ID. Disconnect the others.".into());
    }
    println!("Detected {}", info.product_string().unwrap_or("USB device"));
    if info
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
    let mut out = interface.endpoint::<Bulk, Out>(0x01)?;
    let mut input = interface.endpoint::<Bulk, In>(0x81)?;
    println!("Interface 0 open. Checking both directions...");
    let session = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let mut times = Vec::with_capacity(SAMPLES);
    for seq in 0..=SAMPLES {
        let request = ping(session, seq as u32);
        let tx = request.to_vec().into();
        let rx = input.allocate(1024);
        let start = Instant::now();
        let sent = out.transfer_blocking(tx, TIMEOUT);
        sent.status.map_err(|e| format!("OUT #{seq} failed: {e}"))?;
        if sent.actual_len != 32 {
            return Err(format!("Short OUT #{seq}").into());
        }
        let reply = input.transfer_blocking(rx, TIMEOUT);
        let elapsed = start.elapsed().as_secs_f64() * 1000.;
        reply.status.map_err(|e| format!("IN #{seq} failed: {e}"))?;
        if !matches_reply(request, &reply.buffer) {
            return Err(format!("Invalid or stale reply #{seq}").into());
        }
        if seq == 0 {
            println!("First reply {elapsed:.3} ms");
        } else {
            times.push(elapsed);
        }
    }
    times.sort_by(f64::total_cmp);
    println!(
        "PASS | {SAMPLES} verified round trips | average {:.3} ms | p99 {:.3} ms | max {:.3} ms",
        times.iter().sum::<f64>() / SAMPLES as f64,
        times[98],
        times[99]
    );
    Ok(())
}

fn main() -> std::process::ExitCode {
    match run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("Probe stopped. {e}");
            std::process::ExitCode::FAILURE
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
