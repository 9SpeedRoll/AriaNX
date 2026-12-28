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
use artemis_client::{
    console::{Action, Console},
    pair::Cancellation,
};
use artemis_host_ui::keys::{A, B, DOWN, LEFT, X};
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

const ANONYMOUS: &str = "0123456789ABCDEF";

fn wire_request(socket: &mut impl Read, path: &str) -> (String, String) {
    wire_request_named(socket, path, None)
}

fn wire_request_named(
    socket: &mut impl Read,
    path: &str,
    expected_name: Option<&str>,
) -> (String, String) {
    let mut lines = BufReader::new(socket).lines();
    let line = lines.next().unwrap().unwrap();
    let query = line
        .strip_prefix(&format!("GET /{path}?uniqueid="))
        .and_then(|s| s.strip_suffix(" HTTP/1.1"))
        .expect("unexpected request");
    while !lines.next().unwrap().unwrap().is_empty() {}
    let id = query.get(..16).expect("missing client ID");
    assert!(id.bytes().all(|b| b.is_ascii_hexdigit()));
    let query = &query[16..];
    let fields = if matches!(path, "appasset" | "launch") {
        query.into()
    } else if path == "pair" {
        let (name, fields) = query
            .strip_prefix("&devicename=")
            .unwrap()
            .split_once("&updateState=1&")
            .unwrap();
        if let Some(expected) = expected_name {
            assert_eq!(name, expected);
        } else {
            let suffix = name.strip_prefix("AriaNX-").unwrap();
            assert_eq!(suffix.len(), 7);
            assert!(suffix
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit()));
        }
        fields.into()
    } else {
        assert!(query.is_empty());
        String::new()
    };
    (id.to_owned(), fields)
}

fn request(socket: &mut impl Read, path: &str, expected: &str) -> String {
    let (id, fields) = wire_request(socket, path);
    assert!(id == expected, "wrong GameStream client ID");
    fields
}

// Model a peer indexing pair sessions by the GameStream uniqueid. A
// rejected attempt must clean up its own slot, never the legacy client's.
pub fn reject(http: TcpListener) -> Vec<String> {
    let mut ids = Vec::new();
    for _ in 0..3 {
        info(&mut accept(&http), 47984, false, ANONYMOUS);
        let mut pair = accept(&http);
        let (id, fields) = wire_request(&mut pair, "pair");
        assert!(fields.starts_with("phrase=getservercert&salt="));
        reply(&mut pair, "<paired>0</paired>");
        let mut cleanup = accept(&http);
        let (removed, _) = wire_request(&mut cleanup, "unpair");
        reply(&mut cleanup, "<paired>0</paired>");
        assert!(removed == id, "cleanup removed a different client");
        ids.push(removed);
    }
    assert!(
        !ids.iter().any(|id| id == ANONYMOUS),
        "legacy client unpaired"
    );
    ids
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

fn pair_request(http: &TcpListener, prefix: &str, id: &str) -> (TcpStream, String) {
    let mut socket = accept(http);
    let query = request(&mut socket, "pair", id);
    (
        socket,
        query
            .strip_prefix(prefix)
            .expect("wrong pairing stage")
            .into(),
    )
}

fn exchange(http: &TcpListener, host: &Identity, pin: &str) -> (CertificateDer<'static>, String) {
    let mut socket = accept(http);
    let (id, fields) = wire_request(&mut socket, "pair");
    let query = fields.strip_prefix("phrase=getservercert&salt=").unwrap();
    let (salt, pem) = query.split_once("&clientcert=").unwrap();
    assert!(id == https::client_id(&decode(pem)));
    let salt = decode(salt);
    assert_eq!(salt.len(), 16);
    let client = Certificate::from_pem(decode(pem)).unwrap();
    let key = Sha256::new()
        .chain_update(salt)
        .chain_update(pin)
        .finalize();
    let cipher = Aes128::new_from_slice(&key[..16]).unwrap();
    field(&mut socket, "plaincert", host.cert_pem());

    let (mut socket, query) = pair_request(http, "clientchallenge=", &id);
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

    let (mut socket, query) = pair_request(http, "serverchallengeresp=", &id);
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

    let (mut socket, query) = pair_request(http, "clientpairingsecret=", &id);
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
    (client.to_der().unwrap().into(), id)
}

fn info(socket: &mut (impl Read + Write), port: u16, paired: bool, id: &str) {
    request(socket, "serverinfo", id);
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
    info(&mut accept(&http), port, false, ANONYMOUS);
    let (client, id) = exchange(&http, &server, PIN);
    let config = tls_config(&server, &client);
    let mut confirmation = tls(&https, &config);
    assert!(request(&mut confirmation, "pair", &id) == "phrase=pairchallenge");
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
            request(&mut cleanup, "unpair", &id);
            reply(&mut cleanup, "<paired>0</paired>");
            return;
        }
        Scenario::RotateAfterApps(replacement) => replacement,
    };
    reply(&mut confirmation, ACK);

    // A new client discovers the port over HTTP but must confirm status over TLS.
    info(&mut accept(&http), port, false, ANONYMOUS);
    info(&mut tls(&https, &config), port, true, &id);
    let mut apps = tls(&https, &config);
    request(&mut apps, "applist", &id);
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
    (http, https): (TcpListener, TcpListener),
    server: &Identity,
    client_pem: &[u8],
    rotated: bool,
    restored: bool,
    sunshine_401: bool,
    retry: std::sync::mpsc::Receiver<String>,
) {
    let port = https.local_addr().unwrap().port();
    use rustls::pki_types::pem::PemObject;
    let client = CertificateDer::from_pem_slice(client_pem).unwrap();
    let config = tls_config(server, &client);
    info(&mut accept(&http), port, false, ANONYMOUS);
    let check = |paired: bool| {
        if rotated {
            let mut switched = tls(&https, &config);
            assert!(switched.read(&mut [0; 1]).is_err());
            assert!(switched.conn.peer_certificates().is_none());
        } else {
            let expected = https::client_id(client_pem);
            let mut socket = tls(&https, &config);
            if sunshine_401 && !paired {
                request(&mut socket, "serverinfo", &expected);
                let xml = r#"<root status_code="401" status_message="The client is not authorized. Certificate verification failed."/>"#;
                write!(
                    socket,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{xml}",
                    xml.len()
                )
                .unwrap();
                socket.flush().unwrap();
            } else {
                info(&mut socket, port, paired, &expected);
            }
        }
    };
    check(false);
    // The user must approve the retry before host preflight starts.
    let Ok(_) = retry.recv_timeout(std::time::Duration::from_secs(15)) else {
        return;
    };
    info(&mut accept(&http), port, false, ANONYMOUS);
    info(&mut accept(&http), port, false, ANONYMOUS);
    check(restored);
    if restored {
        return;
    }
    let pin = retry
        .recv_timeout(std::time::Duration::from_secs(15))
        .unwrap();
    let (retried, id) = exchange(&http, server, &pin);
    assert_eq!(retried, client);
    let mut confirmation = tls(&https, &config);
    assert!(request(&mut confirmation, "pair", &id) == "phrase=pairchallenge");
    reply(&mut confirmation, ACK);
    info(&mut accept(&http), port, false, ANONYMOUS);
    info(&mut tls(&https, &config), port, true, &id);
}

pub fn serve_add_or_pair(
    http: TcpListener,
    https: TcpListener,
    server: &Identity,
    previous: Option<CertificateDer<'static>>,
    retry: std::sync::mpsc::Receiver<String>,
) {
    let port = https.local_addr().unwrap().port();
    info(&mut accept(&http), port, false, ANONYMOUS);
    if let Some(client) = previous {
        info(&mut accept(&http), port, false, ANONYMOUS);
        let mut switched = tls(&https, &tls_config(server, &client));
        assert!(switched.read(&mut [0; 1]).is_err());
        assert!(switched.conn.peer_certificates().is_none());
    }
    let pin = retry
        .recv_timeout(std::time::Duration::from_secs(15))
        .unwrap();
    let (client, id) = exchange(&http, server, &pin);
    let config = tls_config(server, &client);
    let mut confirmation = tls(&https, &config);
    assert!(request(&mut confirmation, "pair", &id) == "phrase=pairchallenge");
    reply(&mut confirmation, ACK);
}

/// The two plaintext port lookups report unpaired as they do on real hosts.
/// Only the pinned responder can disambiguate an active pairing.
pub fn guard_repair(
    http: TcpListener,
    https: TcpListener,
    server: &Identity,
    client: &Identity,
    disconnect: bool,
    finished: impl Fn() -> bool,
) {
    use rustls::pki_types::pem::PemObject;
    use std::time::{Duration, Instant};
    let port = https.local_addr().unwrap().port();
    info(&mut accept(&http), port, false, ANONYMOUS);
    info(&mut accept(&http), port, false, ANONYMOUS);
    let deadline = Instant::now() + Duration::from_secs(8);
    let mut checked = false;
    while !finished() {
        assert!(Instant::now() < deadline, "repair check stalled");
        if let Ok((mut socket, _)) = http.accept() {
            socket.set_nonblocking(false).unwrap();
            let _ = wire_request(&mut socket, "pair");
            reply(&mut socket, "<paired>0</paired>");
            let mut cleanup = accept(&http);
            let _ = wire_request(&mut cleanup, "unpair");
            reply(&mut cleanup, "<paired>0</paired>");
            panic!("PIN exchange and unpair reached a saved client");
        }
        if let Ok((socket, _)) = https.accept() {
            assert!(!checked);
            checked = true;
            if disconnect {
                drop(socket);
            } else {
                socket.set_nonblocking(false).unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let leaf = CertificateDer::from_pem_slice(client.cert_pem()).unwrap();
                let config = tls_config(server, &leaf);
                let mut tls = rustls::StreamOwned::new(
                    rustls::ServerConnection::new(config).unwrap(),
                    socket,
                );
                info(&mut tls, port, true, &https::client_id(client.cert_pem()));
            }
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(checked);
    assert!(http.accept().is_err());
}

pub(super) fn wait_for(ui: &mut Console, mut ready: impl FnMut(&mut Console) -> bool) {
    use std::time::{Duration, Instant};
    let deadline = Instant::now() + Duration::from_secs(12);
    loop {
        ui.poll();
        if ready(ui) {
            return;
        }
        assert!(Instant::now() < deadline, "UI did not accept host response");
        std::thread::sleep(Duration::from_millis(5));
    }
}

// switch.rs receives down edges from browser-pad.h (held input is tested in
// browser-pad-test.c) and applies the physical button mapping before routing.
fn press(ui: &mut Console, physical: u64) {
    let mut page = ui.graphical_page();
    assert!(ui.graphical_input(ui.buttons(physical), &mut page).unwrap());
}

fn show_pin(ui: &mut Console, http: &TcpListener, port: u16, physical: u64) -> String {
    let address = http.local_addr().unwrap().to_string();
    press(ui, physical);
    assert!(matches!(ui.take_action(), Some(Action::Keyboard { .. })));
    ui.text(Some(&address)).unwrap();
    info(&mut accept(http), port, false, ANONYMOUS);
    // The next request must be /pair. No second HTTP probe is served.
    wait_for(ui, |u| u.pairing().is_some());
    let page = ui.graphical_page();
    let prompt = page.pairing.expect("missing graphical PIN dialog");
    assert!(page.footer.is_empty() && page.confirmation.is_none() && page.tab_focus.is_none());
    assert!(prompt.host == address);
    assert!(prompt.pin.len() == 4 && prompt.pin.bytes().all(|b| b.is_ascii_digit()));
    assert!(ui
        .pairing()
        .is_some_and(|(host, code)| host == address && code == prompt.pin));
    prompt.pin
}

#[test]
fn graphical_cancel_while_waiting_for_host_does_not_save_or_prompt_again() {
    use artemis_client::hosts::Library;
    use artemis_host_ui::keys::Y;
    use std::fs;

    let home = std::env::temp_dir().join(format!("aria-cancel-add-{}", std::process::id()));
    fs::create_dir(&home).unwrap();
    let http = listen();
    let https = listen();
    let mut ui = Console::with_locale(Library::open(&home).unwrap(), "en-US".into());
    ui.library_mut().settings.global.pairing_name = "Living Room & TV".into();
    let profile = &mut ui.library_mut().settings.stream;
    profile.swap_ui_ab = true;
    profile.swap_ui_xy = true;
    let pin = show_pin(&mut ui, &http, https.local_addr().unwrap().port(), Y);

    let mut waiting = accept(&http);
    let (id, fields) = wire_request_named(&mut waiting, "pair", Some("Living%20Room%20%26%20TV"));
    assert!(fields.starts_with("phrase=getservercert&salt="));
    press(&mut ui, B); // logical Confirm must do nothing, even with swaps
    assert!(ui
        .graphical_page()
        .pairing
        .is_some_and(|p| p.pin == pin && p.back == 'A'));
    press(&mut ui, A);
    assert!(ui.graphical_page().pairing.is_none());
    // Keep the original response open until the client initiates cleanup.
    let start = std::time::Instant::now();
    let mut cleanup = accept(&http);
    assert!(start.elapsed() < std::time::Duration::from_secs(2));
    drop(waiting);
    request(&mut cleanup, "unpair", &id);
    reply(&mut cleanup, "<paired>0</paired>");
    let mut events = Vec::new();
    wait_for(&mut ui, |u| {
        events.extend(u.pairing_events());
        events.len() >= 5
    });
    assert!(events[0].ends_with("PC check started"));
    assert!(events[1].contains("PC check completed"));
    assert!(events[2..] == [
        "Pairing attempt 1 source=Add",
        "Pairing attempt 1 Cancel signalled stage=requesting certificate reply_lost=false cleanup_requested=false",
        "Pairing attempt 1 stage=requesting certificate reply_lost=false cleanup_requested=true result=cancelled",
    ]);
    for _ in 0..24 {
        ui.poll();
        assert!(ui.graphical_page().pairing.is_none());
        assert!(ui.take_action().is_none());
    }
    assert!(ui.library_mut().hosts.list().is_empty());
    drop(ui);
    assert!(Library::open(&home).unwrap().hosts.list().is_empty());
    assert_eq!(
        http.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    assert_eq!(
        https.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    fs::remove_dir_all(home).unwrap();
}

#[test]
fn fresh_add_shows_only_one_pin_and_reopens_on_the_paired_identity() {
    add_and_reopen(false);
}

#[test]
fn add_after_failed_pin_save_reuses_both_client_files_and_reconnects_without_another_pin() {
    add_and_reopen(true);
}

fn add_and_reopen(client_only: bool) {
    use artemis_client::{credentials, hosts::Library};
    use rustls::pki_types::pem::PemObject;
    use std::fs;

    let case = if client_only {
        "client-only"
    } else {
        "fresh-add"
    };
    let home = std::env::temp_dir().join(format!("aria-{case}-{}", std::process::id()));
    fs::create_dir(&home).unwrap();
    let http = listen();
    let https = listen();
    let port = https.local_addr().unwrap().port();
    let server = Identity::generate().unwrap();
    // After a failed SD rename the client files exist, but there is no
    // committed server.der or host row. Reuse the identity, never infer trust.
    let original = client_only.then(|| {
        let host = artemis_library::Host {
            address: http.local_addr().unwrap().to_string(),
            ..Default::default()
        };
        let slot = home.join("key").join(host.credential_id());
        let identity = credentials::load_or_create(&slot).unwrap();
        assert!(slot.join("client.pem").is_file() && slot.join("key.pem").is_file());
        assert_eq!(fs::read_dir(&slot).unwrap().count(), 2);
        assert!(!credentials::has_pin(&slot).unwrap());
        assert!(!home.join("settings.json").exists());
        (slot, identity)
    });
    let open = || Console::with_locale(Library::open(&home).unwrap(), "en-US".into());
    let mut ui = open();
    assert!(ui.library_mut().hosts.list().is_empty());
    let pin = show_pin(&mut ui, &http, port, X);
    // Even extra down edges from a second controller cannot queue Add or
    // Connect, change the code, or open a second keyboard.
    for key in [A, X, A, X] {
        press(&mut ui, key);
        assert!(ui.take_action().is_none());
        assert!(ui
            .graphical_page()
            .pairing
            .is_some_and(|p| p.pin == pin && p.back == 'B'));
    }
    for _ in 0..12 {
        ui.poll();
        assert!(ui.pairing().is_some_and(|(_, code)| code == pin));
    }
    let (client, id) = exchange(&http, &server, &pin);
    if let Some((slot, identity)) = &original {
        assert!(id == https::client_id(identity.cert_pem()));
        assert!(client == CertificateDer::from_pem_slice(identity.cert_pem()).unwrap());
        assert!(!slot.join("server.der").exists());
    }
    let config = tls_config(&server, &client);
    let mut confirmation = tls(&https, &config);
    assert!(request(&mut confirmation, "pair", &id) == "phrase=pairchallenge");
    // The host has accepted the client, but the UI cannot publish trust
    // until the pinned final response arrives.
    assert!(ui.poll(), "verification must schedule a redraw");
    let page = ui.graphical_page();
    assert!(page.pairing.is_some_and(|p| p.pin.is_empty()));
    assert!(page.footer.is_empty());
    for key in [X, A] {
        press(&mut ui, key);
        assert!(ui.take_action().is_none());
        assert!(ui
            .graphical_page()
            .pairing
            .is_some_and(|p| p.pin.is_empty()));
    }
    for _ in 0..12 {
        ui.poll();
        assert!(ui.pairing().is_some_and(|(_, code)| code.is_empty()));
        assert!(!ui
            .render_text(false)
            .contains(&format!("Enter {pin} on the host.")));
        assert!(ui.library_mut().hosts.list().is_empty());
    }
    reply(&mut confirmation, ACK);
    drop(confirmation);
    wait_for(&mut ui, |u| !u.library_mut().hosts.list().is_empty());
    let saved = ui.graphical_page();
    assert!(saved.pairing.is_none() && saved.confirmation.is_none());
    let selected = ui.host_index();
    assert!(ui
        .library_mut()
        .hosts
        .list()
        .get(selected)
        .is_some_and(|host| host.hostname == "Fixture"));
    let events = ui.pairing_events().collect::<Vec<_>>();
    assert!(events[0].ends_with("PC check started"));
    assert!(events[1].contains("PC check completed"));
    assert!(
        events[2..] ==
        [
            "Pairing attempt 1 source=Add",
            "Pairing attempt 1 stage=verified reply_lost=false cleanup_requested=false result=saving",
            "Pairing attempt 1 saved",
        ]
    );
    for _ in 0..24 {
        ui.poll();
        assert!(ui.graphical_page().pairing.is_none());
        assert!(ui.take_action().is_none());
    }

    // As in AddHostTab::connectHost, saving does not open Applications.
    // The first explicit Connect, even before a restart, reuses the pin.
    let connect = |ui: &mut Console| {
        press(ui, A);
        assert!(ui.graphical_page().pairing.is_none());
        info(&mut accept(&http), port, false, ANONYMOUS);
        info(&mut tls(&https, &config), port, true, &id);
        let mut apps = tls(&https, &config);
        request(&mut apps, "applist", &id);
        reply(
            &mut apps,
            "<App><ID>17</ID><AppTitle>Loopback Desktop</AppTitle></App>",
        );
        drop(apps);
        wait_for(ui, |u| {
            u.page()
                .rows
                .iter()
                .any(|row| row.label == "Loopback Desktop")
        });
        assert!(ui.pairing().is_none());

        let grid = ui.graphical_page();
        assert!(grid.layout == artemis_display::Layout::Grid && grid.pairing.is_none());
        assert!(ui.pairing_events().next().is_none() && ui.take_action().is_none());
        // Rendered grids fetch artwork asynchronously with the same identity.
        let mut cover = tls(&https, &config);
        assert!(request(&mut cover, "appasset", &id) == "&appid=17&AssetType=2&AssetIdx=0");
        reply(&mut cover, "");
    };
    connect(&mut ui);
    drop(ui);
    assert_eq!(
        http.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    assert_eq!(
        https.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );

    // Reopen with the same stored client and pin. Plain HTTP still reports
    // unpaired. The authenticated app list must not trigger another PIN.
    let mut ui = open();
    let hosts = ui.library_mut().hosts.list();
    assert_eq!(hosts.len(), 1);
    let dir = home.join("key").join(hosts[0].credential_id());
    let identity = credentials::load(&dir).unwrap();
    assert!(CertificateDer::from_pem_slice(identity.cert_pem()).unwrap() == client);
    assert!(
        credentials::load_pin(&dir).unwrap()
            == CertificateDer::from_pem_slice(server.cert_pem())
                .unwrap()
                .as_ref()
    );
    if let Some((slot, original)) = original {
        assert_eq!(dir, slot);
        assert!(fs::read(dir.join("client.pem")).unwrap() == original.cert_pem());
        assert!(fs::read(dir.join("key.pem")).unwrap() == original.key_pem());
        assert!(
            fs::read(dir.join("server.der")).unwrap()
                == CertificateDer::from_pem_slice(server.cert_pem())
                    .unwrap()
                    .as_ref()
        );
        // Switch reports the network before the first frame. The selected
        // host gets a passive check using the saved certificate, then waits
        // for an explicit Connect even though plain HTTP claims unpaired.
        ui.network([127, 0, 0, 1], [255, 0, 0, 0]);
        assert!(ui.graphical_page().pairing.is_none());
        info(&mut accept(&http), port, false, ANONYMOUS);
        info(&mut tls(&https, &config), port, true, &id);
        wait_for(&mut ui, |u| {
            let page = u.graphical_page();
            assert!(page.pairing.is_none());
            page.rows[0].label == "Connect  ·  Ready"
        });
        assert!(ui.pairing_events().all(|e| e.contains("PC check")) && ui.take_action().is_none());
        connect(&mut ui);
        drop(ui);
        fs::remove_dir_all(home).unwrap();
        return;
    }
    // Re-enter the same authority with a zero-padded decimal port. A brief
    // duplicate button edge while probing cannot queue another Add or PIN.
    let alias = format!("127.0.0.1:0{}", http.local_addr().unwrap().port());
    press(&mut ui, LEFT);
    let menu = ui.graphical_page();
    let add = menu.tabs.iter().position(|tab| tab == "Add host").unwrap();
    for _ in 0..menu.tabs.len() {
        if ui.graphical_page().tab_focus == Some(add) {
            break;
        }
        press(&mut ui, DOWN);
    }
    assert_eq!(ui.graphical_page().tab_focus, Some(add));
    press(&mut ui, A);
    // The compact sidebar opens the keyboard immediately; a dedicated
    // Add host page exposes manual entry on X instead.
    let action = ui.take_action().or_else(|| {
        press(&mut ui, X);
        ui.take_action()
    });
    assert!(matches!(action, Some(Action::Keyboard { .. })));
    ui.text(Some(&alias)).unwrap();
    press(&mut ui, A);
    press(&mut ui, X);
    assert!(ui.take_action().is_none());
    info(&mut accept(&http), port, false, ANONYMOUS);
    wait_for(&mut ui, |u| {
        u.render_text(false).contains("Verifying host certificate")
    });
    assert!(ui.pairing().is_none());
    info(&mut tls(&https, &config), port, true, &id);
    wait_for(&mut ui, |u| {
        u.render_text(false).contains("Host address saved")
    });
    assert_eq!(ui.library_mut().hosts.list().len(), 1);
    let events = ui.pairing_events().collect::<Vec<_>>();
    assert!(events
        .iter()
        .any(|e| e.contains("checking saved certificate")));
    assert!(!events.iter().any(|e| e.contains("requesting certificate")));
    connect(&mut ui);
    drop(ui);
    fs::remove_dir_all(home).unwrap();
}

#[cfg(feature = "test-switch-transport")]
#[test]
fn lost_final_ack_requires_the_same_pinned_client_host_and_positive_status() {
    use artemis_client::{control::Endpoint, desktop::Desktop};
    use rustls::pki_types::pem::PemObject;
    use std::thread;

    enum Case {
        Paired,
        Unpaired,
        ChangedId,
        ConflictingStatus,
        ConflictingId,
        AmbiguousProbe,
        AmbiguousProbeWithAck,
        Rejected,
        Partial,
        Rotated,
    }

    let server = Identity::generate().unwrap();
    let client = Identity::generate().unwrap();
    let replacement = Identity::generate().unwrap();
    for case in [
        Case::Paired,
        Case::Unpaired,
        Case::ChangedId,
        Case::ConflictingStatus,
        Case::ConflictingId,
        Case::AmbiguousProbe,
        Case::AmbiguousProbeWithAck,
        Case::Rejected,
        Case::Partial,
        Case::Rotated,
    ] {
        let http = listen();
        let https = listen();
        let endpoint = Endpoint::direct(http.local_addr().unwrap().to_string().parse().unwrap());
        let port = https.local_addr().unwrap().port();
        let result = thread::scope(|scope| {
            scope.spawn(|| {
                let body = format!(
                    "<hostname>Studio</hostname><uniqueid>host1</uniqueid>\
                     <appversion>7.1.431.-1</appversion><currentgame>0</currentgame>\
                     <state>SUNSHINE_SERVER_FREE</state><ServerCodecModeSupport>1</ServerCodecModeSupport>\
                     <PairStatus>0</PairStatus><HttpsPort>{port}</HttpsPort>"
                );
                let mut probe = accept(&http);
                request(&mut probe, "serverinfo", ANONYMOUS);
                if matches!(case, Case::AmbiguousProbe | Case::AmbiguousProbeWithAck) {
                    reply(&mut probe, &format!("{body}<uniqueid>host2</uniqueid>"));
                } else {
                    reply(&mut probe, &body);
                }
                let (cert, id) = exchange(&http, &server, PIN);
                let config = tls_config(&server, &cert);
                let mut confirmation = tls(&https, &config);
                assert!(request(&mut confirmation, "pair", &id) == "phrase=pairchallenge");
                if matches!(case, Case::AmbiguousProbeWithAck) {
                    reply(&mut confirmation, ACK);
                    return;
                }
                if matches!(case, Case::Rejected | Case::Partial) {
                    if matches!(case, Case::Rejected) {
                        reply(&mut confirmation, "<paired>0</paired>");
                    } else {
                        confirmation.write_all(b"HTTP/1.1 200").unwrap();
                        confirmation.flush().unwrap();
                        drop(confirmation);
                    }
                    let mut cleanup = accept(&http);
                    request(&mut cleanup, "unpair", &id);
                    reply(&mut cleanup, "<paired>0</paired>");
                    return;
                }
                // No HTTP bytes returned after the authenticated challenge.
                drop(confirmation);
                if matches!(case, Case::AmbiguousProbe) {
                    return;
                }
                if matches!(case, Case::Rotated) {
                    let mut changed = tls(&https, &tls_config(&replacement, &cert));
                    assert!(changed.read(&mut [0; 1]).is_err());
                    assert!(changed.conn.peer_certificates().is_none());
                    return;
                }
                let mut check = tls(&https, &config);
                request(&mut check, "serverinfo", &id);
                assert_eq!(check.conn.peer_certificates().unwrap(), std::slice::from_ref(&cert));
                let paired = body.replace("0</PairStatus>", "1</PairStatus>");
                match case {
                    Case::Paired => reply(&mut check, &paired),
                    Case::ChangedId => reply(&mut check, &paired.replace("host1", "host2")),
                    Case::ConflictingStatus => reply(&mut check, &format!("{paired}<PairStatus>0</PairStatus>")),
                    Case::ConflictingId => reply(&mut check, &format!("{paired}<uniqueid>host2</uniqueid>")),
                    Case::Unpaired => reply(&mut check, &body),
                    _ => unreachable!(),
                }
            });
            endpoint.pair(
                &Desktop::plain(),
                &client,
                PIN,
                Cancellation::default(),
                |der| Desktop::paired(client.cert_pem(), client.key_pem(), der),
            )
        });
        match case {
            Case::Paired | Case::AmbiguousProbeWithAck => assert!(
                result.unwrap()
                    == CertificateDer::from_pem_slice(server.cert_pem())
                        .unwrap()
                        .as_ref()
            ),
            Case::Rejected => assert_eq!(result.unwrap_err().to_string(), "Pairing failed"),
            Case::Partial => assert_eq!(
                result.unwrap_err().downcast_ref(),
                Some(&artemis_transport::Error::Http)
            ),
            _ => assert!(result.unwrap_err().to_string().contains("confirmation")),
        }
        // No replay, alternate route, or destructive cleanup on uncertain status.
        assert!(http.accept().is_err() && https.accept().is_err());
    }
}

#[cfg(feature = "switch-usb-probe")]
#[path = "usb.rs"]
mod usb;
