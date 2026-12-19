//! In-process GameStream peer. Only the public client certificate crosses
//! from the client to this fixture, via the actual pairing request.
use std::{
    fmt::Write as _,
    io::{BufRead, BufReader, ErrorKind, Read, Write},
    net::{TcpListener, TcpStream},
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

use aes::{
    cipher::{BlockCipherDecrypt, BlockCipherEncrypt, KeyInit},
    Aes128,
};
use artemis_client::pair::Cancellation;
use artemis_pairing::Identity;
use rsa::{pkcs1::DecodeRsaPrivateKey, pkcs8::DecodePublicKey, PrivateKey, PublicKey};
use rustls::{
    pki_types::{pem::PemObject, CertificateDer, PrivateKeyDer},
    server::WebPkiClientVerifier,
    RootCertStore, ServerConfig, ServerConnection, StreamOwned,
};
use sha2::{Digest, Sha256};
use x509_cert::{
    der::{DecodePem, Encode},
    Certificate,
};

pub const PIN: &str = "0472";
const TIMEOUT: Duration = Duration::from_secs(8);
const SERVER_CHALLENGE: [u8; 16] = [0x21; 16];
const SERVER_SECRET: [u8; 16] = [0x83; 16];
const ACK: &str = "<paired>1</paired>";

pub fn listen() -> TcpListener {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    listener
}

fn accept(listener: &TcpListener) -> TcpStream {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        match listener.accept() {
            Ok((socket, _)) => {
                socket.set_nonblocking(false).unwrap();
                socket.set_read_timeout(Some(TIMEOUT)).unwrap();
                socket.set_write_timeout(Some(TIMEOUT)).unwrap();
                return socket;
            }
            Err(e) if e.kind() == ErrorKind::WouldBlock => {
                assert!(Instant::now() < deadline, "client never connected");
                thread::sleep(Duration::from_millis(2));
            }
            Err(e) => panic!("accept failed: {e}"),
        }
    }
}

fn request(socket: &mut impl Read, path: &str) -> String {
    let mut lines = BufReader::new(socket).lines();
    let line = lines.next().unwrap().unwrap();
    let query = line
        .strip_prefix(&format!("GET /{path}?uniqueid=0123456789ABCDEF"))
        .and_then(|s| s.strip_suffix(" HTTP/1.1"))
        .expect("unexpected request");
    while !lines.next().unwrap().unwrap().is_empty() {}
    if path == "pair" {
        query
            .strip_prefix("&devicename=roth&updateState=1&")
            .unwrap()
            .into()
    } else {
        assert!(query.is_empty());
        String::new()
    }
}

fn reply(socket: &mut impl Write, body: &str) {
    let xml = format!(r#"<root status_code="200">{body}</root>"#);
    write!(
        socket,
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{xml}",
        xml.len()
    )
    .unwrap();
    socket.flush().unwrap();
}

fn field(socket: &mut TcpStream, name: &str, value: &[u8]) {
    let mut xml = format!("{ACK}<{name}>");
    for byte in value {
        write!(xml, "{byte:02X}").unwrap();
    }
    write!(xml, "</{name}>").unwrap();
    reply(socket, &xml);
}

fn decode(hex: &str) -> Vec<u8> {
    assert!(hex.len().is_multiple_of(2) && hex.bytes().all(|b| b.is_ascii_hexdigit()));
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
        .collect()
}

fn pair_request(http: &TcpListener, prefix: &str) -> (TcpStream, String) {
    let mut socket = accept(http);
    let query = request(&mut socket, "pair");
    (
        socket,
        query
            .strip_prefix(prefix)
            .expect("wrong pairing stage")
            .into(),
    )
}

fn exchange(http: &TcpListener, host: &Identity) -> CertificateDer<'static> {
    let (mut socket, query) = pair_request(http, "phrase=getservercert&salt=");
    let (salt, pem) = query.split_once("&clientcert=").unwrap();
    let salt = decode(salt);
    assert_eq!(salt.len(), 16);
    let client = Certificate::from_pem(decode(pem)).unwrap();
    let key = Sha256::new()
        .chain_update(salt)
        .chain_update(PIN)
        .finalize();
    let cipher = Aes128::new_from_slice(&key[..16]).unwrap();
    field(&mut socket, "plaincert", host.cert_pem());

    let (mut socket, query) = pair_request(http, "clientchallenge=");
    let mut nonce: [u8; 16] = decode(&query)
        .try_into()
        .unwrap_or_else(|_| panic!("invalid challenge length"));
    cipher.decrypt_block((&mut nonce).into());
    let cert = Certificate::from_pem(host.cert_pem()).unwrap();
    let mut response = Sha256::new()
        .chain_update(nonce)
        .chain_update(cert.signature().raw_bytes())
        .chain_update(SERVER_SECRET)
        .finalize()
        .to_vec();
    response.extend_from_slice(&SERVER_CHALLENGE);
    for block in response.as_chunks_mut::<16>().0 {
        cipher.encrypt_block(block.into());
    }
    field(&mut socket, "challengeresponse", &response);

    let (mut socket, query) = pair_request(http, "serverchallengeresp=");
    let mut digest = decode(&query);
    assert_eq!(digest.len(), 32);
    for block in digest.as_chunks_mut::<16>().0 {
        cipher.decrypt_block(block.into());
    }
    let signer = PrivateKey::from_pkcs1_pem(std::str::from_utf8(host.key_pem()).unwrap()).unwrap();
    let sig = signer.pkcs1v15_sign::<Sha256>(&SERVER_SECRET).unwrap();
    field(
        &mut socket,
        "pairingsecret",
        &[SERVER_SECRET.as_slice(), &sig].concat(),
    );

    let (mut socket, query) = pair_request(http, "clientpairingsecret=");
    let proof = decode(&query);
    assert_eq!(proof.len(), 272);
    let (secret, signature) = proof.split_at(16);
    let spki = client
        .tbs_certificate()
        .subject_public_key_info()
        .to_der()
        .unwrap();
    PublicKey::from_public_key_der(&spki)
        .unwrap()
        .pkcs1v15_verify::<Sha256>(secret, signature)
        .unwrap();
    let expected = Sha256::new()
        .chain_update(SERVER_CHALLENGE)
        .chain_update(client.signature().raw_bytes())
        .chain_update(secret)
        .finalize();
    assert!(
        digest == expected.as_slice(),
        "incorrect client challenge digest"
    );
    reply(&mut socket, ACK);
    client.to_der().unwrap().into()
}

fn tls_config(host: &Identity, client: &CertificateDer<'static>) -> Arc<ServerConfig> {
    let mut roots = RootCertStore::empty();
    roots.add(client.clone()).unwrap();
    #[allow(deprecated)] // Match the transport's explicit provider.
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let verifier = WebPkiClientVerifier::builder_with_provider(Arc::new(roots), provider.clone())
        .build()
        .unwrap();
    let cert = CertificateDer::from_pem_slice(host.cert_pem()).unwrap();
    let key = PrivateKeyDer::from_pem_slice(host.key_pem()).unwrap();
    Arc::new(
        ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_client_cert_verifier(verifier)
            .with_single_cert(vec![cert], key)
            .unwrap(),
    )
}

fn tls(
    listener: &TcpListener,
    config: &Arc<ServerConfig>,
) -> StreamOwned<ServerConnection, TcpStream> {
    StreamOwned::new(
        ServerConnection::new(config.clone()).unwrap(),
        accept(listener),
    )
}

fn info(socket: &mut (impl Read + Write), port: u16, paired: bool) {
    request(socket, "serverinfo");
    reply(
        socket,
        &format!(
            "<hostname>Fixture</hostname><appversion>7.1.431.-1</appversion>\
        <GsVersion>7.1.431.0</GsVersion><GfeVersion>3.23.0.74</GfeVersion>\
        <PairStatus>{}</PairStatus><currentgame>0</currentgame>\
        <state>SUNSHINE_SERVER_FREE</state><ServerCodecModeSupport>1</ServerCodecModeSupport>\
        <HttpsPort>{port}</HttpsPort>",
            u8::from(paired)
        ),
    );
}

pub enum Scenario {
    RotateAfterApps(Box<Identity>),
    CancelBeforeAck(Cancellation),
}

pub fn serve(http: TcpListener, https: TcpListener, server: Identity, scenario: Scenario) {
    let port = https.local_addr().unwrap().port();
    info(&mut accept(&http), port, false);
    let client = exchange(&http, &server);
    let config = tls_config(&server, &client);
    let mut confirmation = tls(&https, &config);
    assert!(request(&mut confirmation, "pair") == "phrase=pairchallenge");
    assert_eq!(
        confirmation.conn.peer_certificates().unwrap(),
        std::slice::from_ref(&client)
    );
    let replacement = match scenario {
        Scenario::CancelBeforeAck(token) => {
            // Make the cancellation win deterministically while the final request is in flight.
            assert!(token.cancel());
            reply(&mut confirmation, ACK);
            let mut cleanup = accept(&http);
            request(&mut cleanup, "unpair");
            reply(&mut cleanup, "<paired>0</paired>");
            return;
        }
        Scenario::RotateAfterApps(replacement) => replacement,
    };
    reply(&mut confirmation, ACK);

    // A new client discovers the port over HTTP but must confirm status over TLS.
    info(&mut accept(&http), port, false);
    info(&mut tls(&https, &config), port, true);
    let mut apps = tls(&https, &config);
    request(&mut apps, "applist");
    assert_eq!(
        apps.conn.peer_certificates().unwrap(),
        std::slice::from_ref(&client)
    );
    reply(
        &mut apps,
        "<App><ID>17</ID><AppTitle>Loopback Desktop</AppTitle></App>",
    );

    // The next app request must fail during the handshake, before sending any HTTP.
    let mut switched = tls(&https, &tls_config(&replacement, &client));
    assert!(switched.read(&mut [0; 1]).is_err());
    assert!(switched.conn.peer_certificates().is_none());
}
