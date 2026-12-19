#![cfg(not(target_os = "horizon"))]
use artemis_client::{hosts, pair::Cancellation};
use std::io::Read;
use std::net::TcpListener;
use std::thread;
use std::time::{Duration, Instant};

#[test]
fn cancelling_lookup_interrupts_a_stalled_server_before_shutdown() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap().to_string().parse().unwrap();
    let cancel = Cancellation::default();
    let worker = cancel.clone();
    let lookup = thread::spawn(move || hosts::lookup_cancellable(address, &worker));
    let (mut socket, _) = listener.accept().unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut request = [0; 1];
    socket.read_exact(&mut request).unwrap();
    let start = Instant::now();
    assert!(cancel.cancel());
    assert!(lookup.join().unwrap().is_err());
    assert!(start.elapsed() < Duration::from_secs(2));
}
