use crate::control::{Result, Transport};
use artemis_host::Request;
use artemis_transport as http;

/// Keep discovery and paired credentials separate, including during the
/// plaintext port lookup preceding an authenticated connection.
pub struct Desktop {
    tls: Option<http::Transport>,
}

impl Desktop {
    pub fn plain() -> Self {
        Self { tls: None }
    }

    pub fn paired(cert: &[u8], key: &[u8], server: &[u8]) -> Result<Self> {
        Ok(Self {
            tls: Some(http::Transport::paired(cert, key, server)?),
        })
    }
}

impl Transport for Desktop {
    fn send(&self, url: &str, request: &Request) -> Result<Vec<u8>> {
        let plain = http::Transport::plain();
        let backend = if request.https {
            self.tls.as_ref().ok_or("No paired certificate")?
        } else {
            &plain
        };
        Ok(backend.send(http::Request {
            url,
            body: request.body.as_deref(),
            timeout_ms: request.timeout_ms,
            connect_timeout_ms: request.connect_timeout_ms,
            max_response_bytes: request.max_response_bytes,
        })?)
    }
}
