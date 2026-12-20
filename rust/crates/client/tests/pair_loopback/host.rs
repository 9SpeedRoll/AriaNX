//! In-process GameStream peer. Only the public client certificate crosses
//! from the client to this fixture, via the actual pairing request.
use std::{
    fmt::Write as _,
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
};
#[path = "../support/https.rs"]
mod https;
use aes::{
    cipher::{BlockCipherDecrypt, BlockCipherEncrypt, KeyInit},
    Aes128,
};
use artemis_client::pair::Cancellation;
use artemis_pairing::Identity;
pub use https::listen;
use https::{accept, reply, tls, tls_config};
use rsa::{pkcs1::DecodeRsaPrivateKey, pkcs8::DecodePublicKey, PrivateKey, PublicKey};
use rustls::pki_types::CertificateDer;
use sha2::{Digest, Sha256};
use x509_cert::{
    der::{DecodePem, Encode},
    Certificate,
};

pub const PIN: &str = "0472";
const SERVER_CHALLENGE: [u8; 16] = [0x21; 16];
const SERVER_SECRET: [u8; 16] = [0x83; 16];
const ACK: &str = "<paired>1</paired>";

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

fn exchange(http: &TcpListener, host: &Identity, pin: &str) -> CertificateDer<'static> {
    let (mut socket, query) = pair_request(http, "phrase=getservercert&salt=");
    let (salt, pem) = query.split_once("&clientcert=").unwrap();
    let salt = decode(salt);
    assert_eq!(salt.len(), 16);
    let client = Certificate::from_pem(decode(pem)).unwrap();
    let key = Sha256::new()
        .chain_update(salt)
        .chain_update(pin)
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
    let client = exchange(&http, &server, PIN);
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
            // The client can close the cancelled TLS exchange before this
            // late ACK reaches the wire. Either way it must still unpair.
            if let Err(error) = https::try_reply(&mut confirmation, ACK) {
                use std::io::ErrorKind::{BrokenPipe, ConnectionAborted, ConnectionReset};
                assert!(
                    matches!(
                        error.kind(),
                        BrokenPipe | ConnectionAborted | ConnectionReset
                    ),
                    "unexpected error sending late confirmation: {error}"
                );
            }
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

/// Deliberately revoke the client's pairing or present a newly installed
/// server certificate. A fresh pairing must reuse the existing client identity.
pub fn serve_forgotten(
    http: TcpListener,
    https: TcpListener,
    server: &Identity,
    client: CertificateDer<'static>,
    rotated: bool,
    retry: std::sync::mpsc::Receiver<String>,
) {
    let port = https.local_addr().unwrap().port();
    let config = tls_config(server, &client);
    info(&mut accept(&http), port, false);
    info(&mut accept(&http), port, false);
    if rotated {
        let mut switched = tls(&https, &config);
        assert!(switched.read(&mut [0; 1]).is_err());
        assert!(switched.conn.peer_certificates().is_none());
    } else {
        info(&mut tls(&https, &config), port, false);
    }
    let Ok(pin) = retry.recv_timeout(std::time::Duration::from_secs(15)) else {
        return;
    };
    info(&mut accept(&http), port, false);
    info(&mut accept(&http), port, false);
    assert_eq!(exchange(&http, server, &pin), client);
    let mut confirmation = tls(&https, &config);
    assert!(request(&mut confirmation, "pair") == "phrase=pairchallenge");
    reply(&mut confirmation, ACK);
    info(&mut accept(&http), port, false);
    info(&mut tls(&https, &config), port, true);
}

pub fn serve_add_or_pair(
    http: TcpListener,
    https: TcpListener,
    server: &Identity,
    adding: bool,
    retry: std::sync::mpsc::Receiver<String>,
) {
    let port = https.local_addr().unwrap().port();
    if adding {
        info(&mut accept(&http), port, false);
    }
    let pin = retry
        .recv_timeout(std::time::Duration::from_secs(15))
        .unwrap();
    info(&mut accept(&http), port, false);
    info(&mut accept(&http), port, false);
    let client = exchange(&http, server, &pin);
    let config = tls_config(server, &client);
    let mut confirmation = tls(&https, &config);
    assert!(request(&mut confirmation, "pair") == "phrase=pairchallenge");
    reply(&mut confirmation, ACK);
}
