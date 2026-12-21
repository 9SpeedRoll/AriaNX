use crate::control::{Result, Transport};
use artemis_host::Request;
use artemis_transport as http;

/// Keep discovery and paired credentials separate, including during the
/// plaintext port lookup preceding an authenticated connection.
#[derive(Clone)]
pub struct Desktop {
    tls: Option<http::Transport>,
    client_id: Option<u64>,
}

impl Desktop {
    pub fn plain() -> Self {
        Self {
            tls: None,
            client_id: None,
        }
    }

    pub fn paired(cert: &[u8], key: &[u8], server: &[u8]) -> Result<Self> {
        Ok(Self {
            tls: Some(http::Transport::paired(cert, key, server)?),
            client_id: Some(crate::credentials::client_id(cert)),
        })
    }

    /// For direct host identification only. Keep the GameStream pin, without
    /// giving the web endpoint access to the paired client identity.
    pub fn identity_transport(&self) -> Result<Self> {
        let paired = self.tls.as_ref().ok_or("No paired certificate")?;
        Ok(Self {
            tls: Some(paired.identity_transport()?),
            client_id: None,
        })
    }
}

impl Transport for Desktop {
    fn client_id(&self) -> Option<u64> {
        self.client_id
    }

    #[cfg(target_os = "horizon")]
    fn identity_guest(&self) -> Option<Self> {
        self.identity_transport().ok()
    }

    fn send(&self, url: &str, request: &Request) -> Result<Vec<u8>> {
        self.exchange(url, request, None, None)
    }

    fn send_cancellable(
        &self,
        url: &str,
        request: &Request,
        cancel: &crate::pair::Cancellation,
    ) -> Result<Vec<u8>> {
        self.exchange(url, request, Some(cancel), None)
    }

    fn send_resolved(
        &self,
        url: &str,
        request: &Request,
        ip: std::net::IpAddr,
        cancel: Option<&crate::pair::Cancellation>,
    ) -> Result<Vec<u8>> {
        self.exchange(url, request, cancel, Some(ip))
    }
}

impl Desktop {
    fn exchange(
        &self,
        url: &str,
        request: &Request,
        cancel: Option<&crate::pair::Cancellation>,
        ip: Option<std::net::IpAddr>,
    ) -> Result<Vec<u8>> {
        let plain = http::Transport::plain();
        let backend = if request.https {
            self.tls.as_ref().ok_or("No paired certificate")?
        } else if self
            .tls
            .as_ref()
            .is_some_and(http::Transport::identity_only)
        {
            return Err(http::Error::InvalidRequest.into());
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
        let interruptible;
        let backend = if let Some(token) = cancel {
            interruptible = backend.interruptible(token.interrupt.clone());
            &interruptible
        } else {
            backend
        };
        let cancelled = || cancel.is_some_and(crate::pair::Cancellation::cancelled);
        Ok(match (ip, cancel) {
            (Some(ip), _) => backend.send_resolved(request, ip, cancel.map(|_| &cancelled as _))?,
            (None, Some(_)) => backend.send_cancellable(request, &cancelled)?,
            (None, None) => backend.send(request)?,
        })
    }
}
