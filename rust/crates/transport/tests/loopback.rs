#![cfg(not(target_os = "horizon"))]

use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    sync::Arc,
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
    let mut clients = RootCertStore::empty();
    clients.add(client.cert.der().clone()).unwrap();
    #[allow(deprecated)] // Same conventional TLS provider as the transport.
    let provider = Arc::new(tokio_rustls::rustls::crypto::ring::default_provider());
    let verifier = WebPkiClientVerifier::builder_with_provider(Arc::new(clients), provider.clone())
        .build()
        .unwrap();
    let builder = ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[version])
        .unwrap()
        .with_client_cert_verifier(verifier);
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
    let renewed = CertificateParams::new(vec!["renewed.invalid".into()])
        .unwrap()
        .self_signed(&server.signing_key)
        .unwrap();
    let wrong_key = KeyPair::generate().unwrap();
    for version in [&TLS12, &TLS13] {
        for (cert, key) in [(&renewed, &server.signing_key), (&server.cert, &wrong_key)] {
            let config = config(version, &client, cert, key);
            let (address, worker) = listen(move |stream| {
                let mut tls = tls_stream(stream, config);
                assert!(tls.read(&mut [0; 1]).is_err());
            });
            let result = transport.send(request(&format!("https://{address}/launch?rikey=secret")));
            worker.join().unwrap();
            assert_eq!(result, Err(Error::Tls));
        }
    }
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
