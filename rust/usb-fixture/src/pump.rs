//! Only launched by Aria Link. The parent's stdin pipe is a lifetime lease.
use super::*;
use aria_usb_link::{Host, Link, MAX};
use std::{io::Read, sync::mpsc, thread};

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
        // The Switch can send a new OPEN or input in every response.
        // While idle, use a timed wait rather than polling an entire core.
        if host.idle() && closed.recv_timeout(Duration::from_millis(8)).is_ok() {
            break;
        }
    }
    Ok(())
}
