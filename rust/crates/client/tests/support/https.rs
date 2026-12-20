use std::{
    io::{ErrorKind, Write},
    net::{TcpListener, TcpStream},
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

use artemis_pairing::Identity;
use rustls::{
    pki_types::{pem::PemObject, CertificateDer, PrivateKeyDer},
    server::WebPkiClientVerifier,
    RootCertStore, ServerConfig, ServerConnection, StreamOwned,
};
pub fn client_id(pem: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(pem);
    let mut id: [u8; 8] = digest[..8].try_into().unwrap();
    id[0] = (id[0] & 0x3f) | 0x40;
    format!("{:016X}", u64::from_be_bytes(id))
}

const TIMEOUT: Duration = Duration::from_secs(8);
pub fn listen() -> TcpListener {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    listener
}

pub fn accept(listener: &TcpListener) -> TcpStream {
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

pub fn reply(socket: &mut impl Write, body: &str) {
    try_reply(socket, body).unwrap();
}

pub fn try_reply(socket: &mut impl Write, body: &str) -> std::io::Result<()> {
    let xml = format!(r#"<root status_code="200">{body}</root>"#);
    write!(
        socket,
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{xml}",
        xml.len()
    )?;
    socket.flush()
}

pub fn tls_config(host: &Identity, client: &CertificateDer<'static>) -> Arc<ServerConfig> {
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

pub fn tls(
    listener: &TcpListener,
    config: &Arc<ServerConfig>,
) -> StreamOwned<ServerConnection, TcpStream> {
    StreamOwned::new(
        ServerConnection::new(config.clone()).unwrap(),
        accept(listener),
    )
}
