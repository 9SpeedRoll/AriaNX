#![cfg(not(target_os = "horizon"))]

use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use artemis_transport::{Error, Request, Transport};
use rcgen::{generate_simple_self_signed, CertificateParams, CertifiedKey, KeyPair};
use tokio_rustls::rustls::{
    pki_types::PrivatePkcs8KeyDer,
    server::WebPkiClientVerifier,
    sign::{CertifiedKey as TlsKey, SingleCertAndKey},
    version::{TLS12, TLS13},
    RootCertStore, ServerConfig, ServerConnection, StreamOwned, SupportedProtocolVersion,
};

fn request(url: &str) -> Request<'_> {
    Request {
        url,
        body: None,
        timeout_ms: 3000,
        connect_timeout_ms: None,
        max_response_bytes: 4,
    }
}

fn listen(serve: impl FnOnce(TcpStream) + Send + 'static) -> (String, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let server = thread::spawn(move || {
        // A client-side validation regression must not hang the test on join.
        listener.set_nonblocking(true).unwrap();
        let deadline = Instant::now() + Duration::from_secs(4);
        let stream = loop {
            match listener.accept() {
                Ok((stream, _)) => break stream,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    assert!(Instant::now() < deadline, "client never connected");
                    thread::sleep(Duration::from_millis(2));
                }
                Err(error) => panic!("accept failed: {error}"),
            }
        };
        stream.set_nonblocking(false).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(4)))
            .unwrap();
        stream
            .set_write_timeout(Some(Duration::from_secs(4)))
            .unwrap();
        serve(stream);
    });
    (address, server)
}

fn read_request(stream: &mut impl Read, expected_body: &[u8]) -> String {
    let mut reader = BufReader::new(stream);
    let mut headers = String::new();
    while !headers.ends_with("\r\n\r\n") {
        assert_ne!(reader.read_line(&mut headers).unwrap(), 0);
    }
    let mut body = vec![0; expected_body.len()];
    reader.read_exact(&mut body).unwrap();
    assert_eq!(body, expected_body);
    headers
}

fn http(reply: &'static [u8]) -> Result<Vec<u8>, Error> {
    let (address, server) = listen(move |mut stream| {
        let headers = read_request(&mut stream, b"");
        assert!(headers.starts_with("GET /serverinfo?x=1%202&y=3 HTTP/1.1\r\n"));
        let host = stream.local_addr().unwrap();
        assert!(headers
            .to_lowercase()
            .contains(&format!("host: {host}\r\n")));
        stream.write_all(reply).unwrap();
    });
    let result =
        Transport::plain().send(request(&format!("http://{address}/serverinfo?x=1%202&y=3")));
    server.join().unwrap();
    result
}

#[test]
fn binary_get_enforces_response_limit_with_and_without_content_length() {
    assert_eq!(
        http(b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\na\0\xffb").unwrap(),
        b"a\0\xffb"
    );
    assert_eq!(
        http(b"HTTP/1.1 200 OK\r\nContent-Length: 500000000\r\n\r\n"),
        Err(Error::ResponseTooLarge)
    );
    let chunked =
        b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabc\r\n2\r\nde\r\n0\r\n\r\n";
    assert_eq!(http(chunked), Err(Error::ResponseTooLarge));
    assert_eq!(
        http(b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\nab"),
        Err(Error::Http)
    );
}

#[test]
fn handles_chunk_extensions_trailers_and_close_delimited_responses() {
    let chunks = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2;x=y\r\nab\r\n2\r\ncd\r\n0\r\nX-End: yes\r\n\r\n";
    assert_eq!(http(chunks).unwrap(), b"abcd");
    assert_eq!(http(b"HTTP/1.0 200 OK\r\n\r\nabcd").unwrap(), b"abcd");
    assert_eq!(
        http(b"HTTP/1.0 200 OK\r\n\r\nabcde"),
        Err(Error::ResponseTooLarge)
    );
    let truncated = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nab";
    assert_eq!(http(truncated), Err(Error::Http));
}

#[test]
fn synchronous_transport_can_run_inside_a_tokio_runtime() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    runtime.block_on(async {
        assert_eq!(
            http(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok").unwrap(),
            b"ok"
        );
    });
}

#[test]
fn skips_interim_responses_but_rejects_protocol_switches() {
    let hints = b"HTTP/1.1 103 Early Hints\r\nLink: </asset>\r\n\r\nHTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok";
    assert_eq!(http(hints).unwrap(), b"ok");
    let interim = b"HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 102 Processing\r\n\r\nHTTP/1.1 403 Forbidden\r\n\r\n";
    assert_eq!(http(interim), Err(Error::Status(403)));
    let upgrade = b"HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: example\r\n\r\nHTTP/1.1 204 No Content\r\n\r\n";
    assert_eq!(http(upgrade), Err(Error::Status(101)));
}

#[test]
fn only_accepts_success_and_never_follows_redirects() {
    assert_eq!(http(b"HTTP/1.1 204 No Content\r\n\r\n").unwrap(), b"");
    assert_eq!(
        http(b"HTTP/1.1 307 Temporary Redirect\r\nLocation: http://127.0.0.1:1/secret\r\n\r\n"),
        Err(Error::Status(307))
    );
    assert_eq!(
        http(b"HTTP/1.1 403 token\r\nContent-Length: 6\r\n\r\nsecret"),
        Err(Error::Status(403))
    );
}

#[test]
fn plaintext_transport_rejects_clipboard_writes_before_dialing() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let url = format!(
        "http://{}/actions/clipboard?type=text",
        listener.local_addr().unwrap()
    );
    for text in ["", "synthetic clipboard"] {
        let mut req = request(&url);
        req.body = Some(text);
        req.timeout_ms = 250;
        assert_eq!(Transport::plain().send(req), Err(Error::InvalidRequest));
    }
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

#[test]
fn cancelling_a_stalled_post_drops_the_connection() {
    let client = identity();
    let server = identity();
    let transport = paired(&client, &server);
    let config = config(&TLS13, &client, &server.cert, &server.signing_key);
    let cancelled = Arc::new(AtomicBool::new(false));
    let flag = cancelled.clone();
    let (address, server) = listen(move |stream| {
        let mut stream = tls_stream(stream, config);
        let headers = read_request(&mut stream, b"once");
        assert!(headers.starts_with("POST /actions/clipboard?type=text HTTP/1.1"));
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\na")
            .unwrap();
        stream.flush().unwrap();
        thread::sleep(Duration::from_millis(110));
        let start = Instant::now();
        flag.store(true, Ordering::Release);
        assert_closed(&mut stream.sock);
        assert!(start.elapsed() < Duration::from_millis(120));
    });
    let url = format!("https://{address}/actions/clipboard?type=text");
    let mut req = request(&url);
    req.body = Some("once");
    let result = transport.send_cancellable(req, &|| cancelled.load(Ordering::Acquire));
    server.join().unwrap();
    assert_eq!(result, Err(Error::Cancelled));
}

fn assert_closed(stream: &mut TcpStream) {
    match stream.read(&mut [0; 1]) {
        Ok(0) => {}
        Err(e) if e.kind() == std::io::ErrorKind::ConnectionReset => {}
        other => panic!("expected socket close, got {other:?}"),
    }
}

#[test]
fn pre_cancel_and_slow_success_do_not_start_extra_requests() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/pair", listener.local_addr().unwrap());
    let transport = Transport::plain();
    assert_eq!(
        transport.send_cancellable(request(&url), &|| true),
        Err(Error::Cancelled)
    );
    listener.set_nonblocking(true).unwrap();
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );

    let (address, server) = listen(|mut stream| {
        let headers = read_request(&mut stream, b"");
        assert!(headers.starts_with("GET /pair HTTP/1.1"));
        thread::sleep(Duration::from_millis(125));
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok")
            .unwrap();
        assert_closed(&mut stream);
    });
    let url = format!("http://{address}/pair");
    assert_eq!(
        transport
            .send_cancellable(request(&url), &|| false)
            .unwrap(),
        b"ok"
    );
    server.join().unwrap();
}

#[test]
fn total_deadline_applies_during_body_read() {
    let (address, server) = listen(|mut stream| {
        read_request(&mut stream, b"");
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\na")
            .unwrap();
        thread::sleep(Duration::from_millis(450));
    });
    let url = format!("http://{address}/");
    let mut req = request(&url);
    req.timeout_ms = 200;
    assert_eq!(Transport::plain().send(req), Err(Error::Timeout));
    server.join().unwrap();
}

type Identity = CertifiedKey<KeyPair>;

fn identity() -> Identity {
    generate_simple_self_signed(vec!["gamestream.invalid".into()]).unwrap()
}

fn paired(client: &Identity, server: &Identity) -> Transport {
    Transport::paired(
        client.cert.pem().as_bytes(),
        client.signing_key.serialize_pem().as_bytes(),
        server.cert.der(),
    )
    .unwrap()
}

fn config(
    version: &'static SupportedProtocolVersion,
    client: &Identity,
    server: &rcgen::Certificate,
    key: &KeyPair,
) -> ServerConfig {
    server_config(version, client, server, key, false)
}

fn server_config(
    version: &'static SupportedProtocolVersion,
    client: &Identity,
    server: &rcgen::Certificate,
    key: &KeyPair,
    allow_anonymous: bool,
) -> ServerConfig {
    let mut clients = RootCertStore::empty();
    clients.add(client.cert.der().clone()).unwrap();
    #[allow(deprecated)] // Same conventional TLS provider as the transport.
    let provider = Arc::new(tokio_rustls::rustls::crypto::ring::default_provider());
    let mut verifier =
        WebPkiClientVerifier::builder_with_provider(Arc::new(clients), provider.clone());
    if allow_anonymous {
        verifier = verifier.allow_unauthenticated();
    }
    let builder = ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[version])
        .unwrap()
        .with_client_cert_verifier(verifier.build().unwrap());
    // Separate certificate and signing key to exercise a mismatched signer.
    let key = builder
        .crypto_provider()
        .key_provider
        .load_private_key(PrivatePkcs8KeyDer::from(key.serialize_der()).into())
        .unwrap();
    let certified = TlsKey::new(vec![server.der().clone()], key);
    builder.with_cert_resolver(Arc::new(SingleCertAndKey::from(certified)))
}

fn tls_stream(stream: TcpStream, config: ServerConfig) -> StreamOwned<ServerConnection, TcpStream> {
    StreamOwned::new(ServerConnection::new(Arc::new(config)).unwrap(), stream)
}

#[test]
fn identity_probe_omits_client_auth_between_paired_connections() {
    let client = identity();
    let server = identity();
    let paired = paired(&client, &server);
    let probe = paired.identity_transport().unwrap();
    for version in [&TLS12, &TLS13] {
        // Request a client certificate on every handshake, even on the web port.
        let config = server_config(version, &client, &server.cert, &server.signing_key, true);
        for (transport, path, authenticated) in [
            (&paired, "/serverinfo", true),
            (&probe, "/api/v1/health", false),
            (&paired, "/applist", true),
        ] {
            let config = config.clone();
            let expected = client.cert.der().clone();
            let (address, worker) = listen(move |stream| {
                let mut tls = tls_stream(stream, config);
                let headers = read_request(&mut tls, b"");
                assert!(headers.starts_with(&format!("GET {path} HTTP/1.1\r\n")));
                assert_eq!(tls.conn.server_name(), Some("pc.invalid"));
                if authenticated {
                    assert_eq!(tls.conn.peer_certificates().unwrap(), &[expected]);
                } else {
                    assert!(tls.conn.peer_certificates().is_none());
                }
                tls.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok")
                    .unwrap();
                tls.flush().unwrap();
            });
            let authority = address.replace("127.0.0.1", "pc.invalid");
            let url = format!("https://{authority}{path}");
            let result = transport.send_resolved(request(&url), "127.0.0.1".parse().unwrap(), None);
            worker.join().unwrap();
            assert_eq!(result.unwrap(), b"ok");
        }
    }
}

#[test]
fn identity_probe_rejects_plaintext_posts_redirects_and_partial_identity() {
    let client = identity();
    let server = identity();
    let probe = paired(&client, &server).identity_transport().unwrap();
    assert!(matches!(
        Transport::plain().identity_transport(),
        Err(Error::Credentials)
    ));
    assert!(matches!(
        probe.identity_transport(),
        Err(Error::Credentials)
    ));
    assert_eq!(
        probe.send(request("http://127.0.0.1/")),
        Err(Error::InvalidRequest)
    );
    for body in ["", "clipboard"] {
        let mut req = request("https://127.0.0.1/");
        req.body = Some(body);
        assert_eq!(probe.send(req), Err(Error::InvalidRequest));
    }
    for status in [206, 302] {
        let config = server_config(&TLS13, &client, &server.cert, &server.signing_key, true);
        let (address, worker) = listen(move |stream| {
            let mut tls = tls_stream(stream, config);
            read_request(&mut tls, b"");
            write!(
                tls,
                "HTTP/1.1 {status} Test\r\nLocation: /next\r\nContent-Length: 2\r\n\r\nok"
            )
            .unwrap();
            tls.flush().unwrap();
        });
        let result = probe.send(request(&format!("https://{address}/")));
        worker.join().unwrap();
        assert_eq!(result, Err(Error::Status(status)));
    }
}

#[test]
fn checked_address_keeps_host_sni_and_request_path_without_another_lookup() {
    use artemis_transport::resolve_for_route;
    let localhost = "127.0.0.1".parse::<std::net::IpAddr>().unwrap();
    assert_eq!(
        resolve_for_route("::ffff:127.0.0.1", &|| false).unwrap(),
        [localhost]
    );
    assert_eq!(
        resolve_for_route("test.invalid", &|| true),
        Err(Error::Cancelled)
    );
    let client = identity();
    let server = identity();
    let transport = paired(&client, &server);
    let config = config(&TLS13, &client, &server.cert, &server.signing_key);
    let (address, worker) = listen(move |stream| {
        let port = stream.local_addr().unwrap().port();
        let mut tls = tls_stream(stream, config);
        let headers = read_request(&mut tls, b"").to_lowercase();
        assert_eq!(tls.conn.server_name(), Some("pc.invalid"));
        assert!(headers.contains(&format!("host: pc.invalid:{port}\r\n")));
        assert!(headers.starts_with("get /applist?x=1 http/1.1\r\n"));
        tls.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok")
            .unwrap();
        tls.flush().unwrap();
    });
    let authority = address.replace("127.0.0.1", "pc.invalid");
    let url = format!("https://{authority}/applist?x=1");
    assert_eq!(
        transport
            .send_resolved(request(&url), localhost, None)
            .unwrap(),
        b"ok"
    );
    worker.join().unwrap();
}

#[test]
fn mutual_tls_posts_exact_clipboard_bytes_and_bounds_response() {
    let client = identity();
    let server = identity();
    let transport = paired(&client, &server);
    for version in [&TLS12, &TLS13] {
        for text in ["", "a\0λ"] {
            let config = config(version, &client, &server.cert, &server.signing_key);
            let expected = client.cert.der().clone();
            let (address, worker) = listen(move |stream| {
                let mut tls = tls_stream(stream, config);
                let headers = read_request(&mut tls, text.as_bytes()).to_lowercase();
                assert_eq!(tls.conn.peer_certificates().unwrap(), &[expected]);
                assert!(headers.starts_with("post /actions/clipboard?type=text http/1.1\r\n"));
                assert!(headers.contains("content-type: text/plain; charset=utf-8\r\n"));
                assert!(headers.contains(&format!("content-length: {}\r\n", text.len())));
                tls.write_all(b"HTTP/1.1 201 Created\r\nContent-Length: 2\r\n\r\nok")
                    .unwrap();
                tls.flush().unwrap();
            });
            let url = format!("https://{address}/actions/clipboard?type=text");
            let mut req = request(&url);
            req.body = Some(text);
            req.max_response_bytes = if text.is_empty() { 1 } else { 2 };
            let result = transport.send(req);
            worker.join().unwrap();
            assert_eq!(
                result,
                if text.is_empty() {
                    Err(Error::ResponseTooLarge)
                } else {
                    Ok(b"ok".to_vec())
                }
            );
        }
    }
}

#[test]
fn requires_exact_leaf_and_proof_of_possession_before_http() {
    let client = identity();
    let server = identity();
    let transport = paired(&client, &server);
    let probe = transport.identity_transport().unwrap();
    let renewed = CertificateParams::new(vec!["renewed.invalid".into()])
        .unwrap()
        .self_signed(&server.signing_key)
        .unwrap();
    let wrong_key = KeyPair::generate().unwrap();
    for version in [&TLS12, &TLS13] {
        for (cert, key) in [(&renewed, &server.signing_key), (&server.cert, &wrong_key)] {
            for (backend, path) in [(&transport, "/launch?rikey=secret"), (&probe, "/")] {
                // Anonymous clients must be allowed so failure cannot be due
                // to a missing client certificate.
                let config = server_config(version, &client, cert, key, true);
                let (address, worker) = listen(move |stream| {
                    let mut tls = tls_stream(stream, config);
                    assert!(tls.read(&mut [0; 1]).is_err());
                });
                let result = backend.send(request(&format!("https://{address}{path}")));
                worker.join().unwrap();
                let expected = if cert.der() == server.cert.der() {
                    Error::Tls // A failed signature is not evidence of a new pin.
                } else {
                    Error::CertificateRejected
                };
                assert_eq!(result, Err(expected));
            }
        }
    }
}

#[test]
fn cancelling_a_paired_request_closes_the_tls_socket() {
    let client = identity();
    let server = identity();
    let transport = paired(&client, &server);
    let config = config(&TLS13, &client, &server.cert, &server.signing_key);
    let cancelled = Arc::new(AtomicBool::new(false));
    let flag = cancelled.clone();
    let (address, server) = listen(move |stream| {
        let mut tls = tls_stream(stream, config);
        assert!(read_request(&mut tls, b"").starts_with("GET /pair HTTP/1.1"));
        thread::sleep(Duration::from_millis(110));
        let start = Instant::now();
        flag.store(true, Ordering::Release);
        assert_closed(&mut tls.sock);
        assert!(start.elapsed() < Duration::from_millis(120));
    });
    let url = format!("https://{address}/pair");
    let result = transport.send_cancellable(request(&url), &|| cancelled.load(Ordering::Acquire));
    server.join().unwrap();
    assert_eq!(result, Err(Error::Cancelled));
}

#[test]
fn cancellation_interrupts_a_stalled_tls_handshake() {
    let transport = paired(&identity(), &identity());
    let cancelled = Arc::new(AtomicBool::new(false));
    let flag = cancelled.clone();
    let (address, server) = listen(move |mut stream| {
        let mut header = [0; 5];
        stream.read_exact(&mut header).unwrap();
        assert_eq!(header[0], 22); // TLS handshake
        let size = u16::from_be_bytes([header[3], header[4]]) as usize;
        stream.read_exact(&mut vec![0; size]).unwrap();
        thread::sleep(Duration::from_millis(80));
        flag.store(true, Ordering::Release);
        assert_closed(&mut stream);
    });
    let url = format!("https://{address}/pair");
    let result = transport.send_cancellable(request(&url), &|| cancelled.load(Ordering::Acquire));
    server.join().unwrap();
    assert_eq!(result, Err(Error::Cancelled));
}

#[test]
fn connection_deadline_includes_tls_handshake() {
    let transport = paired(&identity(), &identity());
    let (address, worker) = listen(|_socket| thread::sleep(Duration::from_millis(450)));
    let url = format!("https://{address}/");
    let mut req = request(&url);
    req.connect_timeout_ms = Some(150);
    assert_eq!(transport.send(req), Err(Error::Timeout));
    worker.join().unwrap();
}

#[test]
fn fails_closed_on_bad_credentials_schemes_and_limits_and_redacts_secrets() {
    let client = identity();
    let server = identity();
    let cert = client.cert.pem();
    let key = client.signing_key.serialize_pem();
    let pin = server.cert.der();
    for result in [
        Transport::paired(b"", key.as_bytes(), pin),
        Transport::paired(cert.as_bytes(), b"secret", pin),
        Transport::paired(
            cert.as_bytes(),
            server.signing_key.serialize_pem().as_bytes(),
            pin,
        ),
        Transport::paired(cert.as_bytes(), key.as_bytes(), b"secret"),
    ] {
        let error = result.unwrap_err();
        assert_eq!(error, Error::Credentials);
        assert!(!format!("{error} {error:?}").contains("secret"));
    }
    let transport = paired(&client, &server);
    assert_eq!(format!("{transport:?}"), "Transport { paired: true }");
    let mut req = request("http://127.0.0.1/?rikey=secret");
    req.body = Some("private clipboard");
    assert_eq!(format!("{req:?}"), "Request [redacted]");
    assert_eq!(transport.send(req), Err(Error::InvalidRequest));
    for url in [
        "https://127.0.0.1/",
        "http://user:secret@127.0.0.1/",
        "http://localhost:70000/",
    ] {
        assert_eq!(
            Transport::plain().send(request(url)),
            Err(Error::InvalidRequest)
        );
    }
    let mut req = request("https://localhost/");
    let large = "a".repeat(65537);
    req.body = Some(&large);
    assert_eq!(transport.send(req), Err(Error::RequestTooLarge));
    let mut req = request("https://localhost/");
    req.timeout_ms = 0;
    assert_eq!(transport.send(req), Err(Error::InvalidRequest));
}

const OCTETS: &str = "application/octet-stream";
const PROBE_HEAD: &str = "HTTP/1.1 200 OK\r\nContent-Type: Application/Octet-Stream ; v=1\r\n";

fn download(reply: String, required: Option<&str>) -> Result<usize, Error> {
    let client = identity();
    let server = identity();
    let transport = paired(&client, &server);
    let config = config(&TLS13, &client, &server.cert, &server.signing_key);
    let (address, worker) = listen(move |stream| {
        let mut tls = tls_stream(stream, config);
        assert!(
            read_request(&mut tls, b"").starts_with("GET /bandwidth-probe?bytes=4 HTTP/1.1\r\n")
        );
        // A close-delimited HTTPS response needs an authenticated EOF.
        tls.conn.writer().write_all(reply.as_bytes()).unwrap();
        tls.conn.send_close_notify();
        tls.flush().unwrap();
    });
    let url = format!("https://{address}/bandwidth-probe?bytes=4");
    let result = transport.measure_download(request(&url), required);
    worker.join().unwrap();
    result.map(|measurement| measurement.bytes)
}

#[test]
fn resolved_download_times_only_the_body_and_counts_across_tls_records() {
    let client = identity();
    let server = identity();
    let transport = paired(&client, &server);
    let config = config(&TLS13, &client, &server.cert, &server.signing_key);
    let (address, worker) = listen(move |stream| {
        let port = stream.local_addr().unwrap().port();
        let mut tls = tls_stream(stream, config);
        let headers = read_request(&mut tls, b"").to_lowercase();
        assert!(headers.starts_with("get /bandwidth-probe?bytes=65536 http/1.1\r\n"));
        assert!(headers.contains(&format!("host: pc.invalid:{port}\r\n")));
        assert_eq!(tls.conn.server_name(), Some("pc.invalid"));
        assert_eq!(
            tls.conn.peer_certificates().unwrap(),
            &[client.cert.der().clone()]
        );
        thread::sleep(Duration::from_millis(100));
        write!(tls, "{PROBE_HEAD}Content-Length: 65536\r\n\r\n").unwrap();
        // Separate two full TLS records so a delayed header packet cannot
        // absorb the pause that should be part of the body measurement.
        let block = vec![0xff; 32 * 1024];
        tls.write_all(&block).unwrap();
        tls.flush().unwrap();
        thread::sleep(Duration::from_millis(60));
        tls.write_all(&block).unwrap();
        tls.flush().unwrap();
    });
    let authority = address.replace("127.0.0.1", "pc.invalid");
    let url = format!("https://{authority}/bandwidth-probe?bytes=65536");
    let mut req = request(&url);
    req.max_response_bytes = 65536;
    let start = Instant::now();
    let result = transport.measure_download_resolved(
        req,
        Some(OCTETS),
        "127.0.0.1".parse().unwrap(),
        Some(&|| false),
    );
    let total = start.elapsed();
    worker.join().unwrap();
    let measured = result.unwrap();
    assert_eq!(measured.bytes, 65536);
    assert!(measured.elapsed >= Duration::from_millis(20));
    assert!(total - measured.elapsed >= Duration::from_millis(90));
}

#[test]
fn download_counts_only_payload_for_chunked_and_close_delimited_bodies() {
    let chunks =
        "Transfer-Encoding: chunked\r\n\r\n2;x=y\r\nab\r\n1\r\nc\r\n0\r\nX-End: yes\r\n\r\n";
    assert_eq!(
        download(format!("{PROBE_HEAD}{chunks}"), Some(OCTETS)),
        Ok(3)
    );
    assert_eq!(
        download(format!("{PROBE_HEAD}\r\na\0cd"), Some(OCTETS)),
        Ok(4)
    );
    assert_eq!(
        download(
            "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok".into(),
            None
        ),
        Ok(2)
    );
}

#[test]
fn download_rejects_non_200_status_before_checking_content_type() {
    for code in [204, 206, 302, 401, 404, 409, 429] {
        let reply = format!("HTTP/1.1 {code} Test\r\nContent-Length: 0\r\n\r\n");
        assert_eq!(download(reply, Some(OCTETS)), Err(Error::Status(code)));
    }
}

#[test]
fn download_requires_an_unambiguous_media_type() {
    let conflict = format!("{PROBE_HEAD}Content-Type: text/xml\r\n\r\n");
    assert_eq!(download(conflict, None), Err(Error::Http));
    for headers in [
        "",
        "Content-Type: text/xml\r\n",
        "Content-Type: application/octet-stream-extra\r\n",
        "Content-Type: application/octet-stream\r\nContent-Type: text/plain\r\n",
    ] {
        let reply = format!("HTTP/1.1 200 OK\r\n{headers}Content-Length: 2\r\n\r\nok");
        assert_eq!(download(reply, Some(OCTETS)), Err(Error::Http), "{headers}");
    }
}

#[test]
fn download_enforces_limits_and_complete_http_framing() {
    for oversized in [
        "Content-Length: 5\r\n\r\n",
        "Transfer-Encoding: chunked\r\n\r\n3\r\nabc\r\n2\r\nde\r\n0\r\n\r\n",
        "\r\nabcde",
    ] {
        assert_eq!(
            download(format!("{PROBE_HEAD}{oversized}"), Some(OCTETS)),
            Err(Error::ResponseTooLarge),
            "{oversized}"
        );
    }
    assert_eq!(
        download(
            format!("{PROBE_HEAD}Content-Length: 4\r\n\r\nab"),
            Some(OCTETS)
        ),
        Err(Error::Http)
    );
    for malformed in ["bogus\r\n", "3\r\nab", "2\r\nabxx", "1\r\na\r\n0\r\n"] {
        let reply = format!("{PROBE_HEAD}Transfer-Encoding: chunked\r\n\r\n{malformed}");
        assert_eq!(
            download(reply, Some(OCTETS)),
            Err(Error::Http),
            "{malformed}"
        );
    }
}

#[test]
fn download_requires_a_paired_bounded_https_get() {
    let transport = paired(&identity(), &identity());
    let plain = Transport::plain();
    let probe = transport.identity_transport().unwrap();
    let url = "https://127.0.0.1/";
    for (client, req) in [
        (&plain, request("http://127.0.0.1/")),
        (&probe, request(url)),
        (&transport, request("http://127.0.0.1/")),
        (
            &transport,
            Request {
                body: Some(""),
                ..request(url)
            },
        ),
        (
            &transport,
            Request {
                timeout_ms: 0,
                ..request(url)
            },
        ),
        (
            &transport,
            Request {
                connect_timeout_ms: Some(0),
                ..request(url)
            },
        ),
        (
            &transport,
            Request {
                max_response_bytes: 0,
                ..request(url)
            },
        ),
    ] {
        assert_eq!(
            client.measure_download(req, None),
            Err(Error::InvalidRequest)
        );
    }
    assert_eq!(
        plain.measure_download_cancellable(request(url), None, &|| true),
        Err(Error::Cancelled)
    );
}

#[test]
fn cancelling_a_stalled_download_closes_the_socket() {
    let client = identity();
    let server = identity();
    let transport = paired(&client, &server);
    let config = config(&TLS13, &client, &server.cert, &server.signing_key);
    let cancelled = Arc::new(AtomicBool::new(false));
    let flag = cancelled.clone();
    let (address, worker) = listen(move |stream| {
        let mut tls = tls_stream(stream, config);
        read_request(&mut tls, b"");
        write!(tls, "{PROBE_HEAD}Content-Length: 4\r\n\r\na").unwrap();
        tls.flush().unwrap();
        thread::sleep(Duration::from_millis(110));
        let start = Instant::now();
        flag.store(true, Ordering::Release);
        assert_closed(&mut tls.sock);
        assert!(start.elapsed() < Duration::from_millis(120));
    });
    let url = format!("https://{address}/bandwidth-probe?bytes=4");
    let result = transport.measure_download_cancellable(request(&url), Some(OCTETS), &|| {
        cancelled.load(Ordering::Acquire)
    });
    worker.join().unwrap();
    assert_eq!(result, Err(Error::Cancelled));
}
