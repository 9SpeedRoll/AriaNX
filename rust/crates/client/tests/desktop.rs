#![cfg(not(target_os = "horizon"))]
use std::{
    io::{BufRead, BufReader, Write},
    net::TcpListener,
    process::Command,
};

#[test]
fn command_line_probes_loopback_gamestream() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let worker = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut lines = BufReader::new(&stream).lines();
        assert_eq!(
            lines.next().unwrap().unwrap(),
            "GET /serverinfo?uniqueid=0123456789ABCDEF HTTP/1.1"
        );
        for line in lines {
            if line.unwrap().is_empty() {
                break;
            }
        }
        let xml = include_str!("../../host/tests/server.xml");
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            xml.len(),
            xml
        )
        .unwrap();
    });
    let output = Command::new(env!("CARGO_BIN_EXE_artemis-client"))
        .args(["probe", &address.to_string()])
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", output);
    worker.join().unwrap();
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains("Studio PC") && text.contains("HTTPS 47984"));
}
