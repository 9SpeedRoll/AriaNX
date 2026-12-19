use crate::control::{Result, Transport};
use artemis_host::Request;
use artemis_transport as http;

/// Keep discovery and paired credentials separate, including during the
/// plaintext port lookup preceding an authenticated connection.
#[derive(Clone)]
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
        self.exchange(url, request, None)
    }

    fn send_cancellable(
        &self,
        url: &str,
        request: &Request,
        cancel: &crate::pair::Cancellation,
    ) -> Result<Vec<u8>> {
        self.exchange(url, request, Some(cancel))
    }
}

impl Desktop {
    fn exchange(
        &self,
        url: &str,
        request: &Request,
        cancel: Option<&crate::pair::Cancellation>,
    ) -> Result<Vec<u8>> {
        let plain = http::Transport::plain();
        let backend = if request.https {
            self.tls.as_ref().ok_or("No paired certificate")?
        } else {
            &plain
        };
        let request = http::Request {
            url,
            body: request.body.as_deref(),
            timeout_ms: request.timeout_ms,
            connect_timeout_ms: request.connect_timeout_ms,
            max_response_bytes: request.max_response_bytes,
        };
        Ok(match cancel {
            Some(token) => backend.send_cancellable(request, &|| token.cancelled())?,
            None => backend.send(request)?,
        })
    }
}
