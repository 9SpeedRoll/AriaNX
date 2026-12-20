//! Blocking GameStream transport. Horizon builds use direct TCP by default.
//! Enable `switch-tls` for paired HTTPS with the SDK's patched ring, getrandom
//! and libc crates and a secure system getrandom implementation. No curl or
//! other portlibs are required for HTTP discovery.
#![forbid(unsafe_code)]

use std::fmt;
mod resolve;
pub use resolve::resolve_for_route;

// Desktop integration tests exercise Hyper. The same suite runs as unit
// tests against the Switch socket adapter using the desktop standard library.
#[cfg(all(not(target_os = "horizon"), not(test)))]
mod desktop;
#[cfg(any(target_os = "horizon", test))]
mod switch;
#[cfg(any(target_os = "horizon", test))]
pub use switch::shutdown_switch_transport;
#[cfg(all(test, not(target_os = "horizon")))]
extern crate self as artemis_transport;
#[cfg(all(test, not(target_os = "horizon")))]
#[path = "../tests/loopback.rs"]
mod switch_tests;

#[cfg(all(target_os = "horizon", feature = "switch-tls"))]
use ::rustls;
#[cfg(not(target_os = "horizon"))]
use tokio_rustls::rustls;
#[cfg(any(not(target_os = "horizon"), feature = "switch-tls"))]
mod tls;
#[cfg(any(not(target_os = "horizon"), feature = "switch-tls"))]
use rustls::ClientConfig;
#[cfg(all(target_os = "horizon", not(feature = "switch-tls")))]
use std::convert::Infallible as ClientConfig;

// Apollo clipboard is the only GameStream POST endpoint.
const MAX_POST_BYTES: usize = 64 * 1024;
const CANCEL_POLL: std::time::Duration = std::time::Duration::from_millis(30);
type Cancellation<'a> = Option<&'a (dyn Fn() -> bool + Sync)>;

pub struct Request<'a> {
    pub url: &'a str,
    /// None sends GET. Some sends UTF-8 text over paired HTTPS only,
    /// including an empty string to clear the remote clipboard.
    pub body: Option<&'a str>,
    /// Nonzero deadline covering resolution through the last body byte.
    pub timeout_ms: u32,
    /// Optional nonzero sublimit for DNS, TCP and the TLS handshake.
    pub connect_timeout_ms: Option<u32>,
    pub max_response_bytes: usize,
}

impl fmt::Debug for Request<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Request [redacted]")
    }
}

/// Never retain arbitrary library errors, peer text, URLs or key material.
#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Credentials,
    InvalidRequest,
    RequestTooLarge,
    Timeout,
    Cancelled,
    Connection,
    Tls,
    TlsUnavailable,
    Http,
    Status(u16),
    ResponseTooLarge,
}

impl std::error::Error for Error {}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Credentials => "invalid pairing credentials",
            Self::InvalidRequest => "invalid GameStream request",
            Self::RequestTooLarge => "POST exceeds 64 KiB",
            Self::Timeout => "request timed out",
            Self::Cancelled => "request cancelled",
            Self::Connection => "connection failed",
            Self::Tls => "TLS handshake failed",
            Self::TlsUnavailable => "Switch TLS support is disabled",
            Self::Http => "HTTP exchange failed",
            Self::Status(code) => return write!(f, "HTTP status {code}"),
            Self::ResponseTooLarge => "response exceeded configured limit",
        })
    }
}

#[derive(Clone)]
pub struct Transport {
    dial_ip: Option<std::net::IpAddr>,
    tls: Option<std::sync::Arc<ClientConfig>>,
}

impl fmt::Debug for Transport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Transport")
            .field("paired", &self.tls.is_some())
            .finish()
    }
}

impl Transport {
    /// HTTP only, for unauthenticated discovery and pairing.
    pub fn plain() -> Self {
        Self {
            tls: None,
            dial_ip: None,
        }
    }

    /// HTTPS only. Supply the exact leaf DER authenticated during pairing.
    #[cfg(any(not(target_os = "horizon"), feature = "switch-tls"))]
    pub fn paired(client_pem: &[u8], key_pem: &[u8], server_der: &[u8]) -> Result<Self, Error> {
        Ok(Self {
            dial_ip: None,
            tls: Some(tls::config(client_pem, key_pem, server_der)?),
        })
    }

    #[cfg(all(target_os = "horizon", not(feature = "switch-tls")))]
    pub fn paired(_: &[u8], _: &[u8], _: &[u8]) -> Result<Self, Error> {
        Err(Error::TlsUnavailable)
    }

    /// Send one direct HTTP/1.1 request. Use a blocking worker in async applications.
    pub fn send(&self, request: Request<'_>) -> Result<Vec<u8>, Error> {
        self.send_checked(request, None)
    }

    /// Abort an in-flight exchange when the callback returns true. The callback
    /// must be fast and thread-safe. A sent request may already have taken effect.
    pub fn send_cancellable(
        &self,
        request: Request<'_>,
        cancelled: &(dyn Fn() -> bool + Sync),
    ) -> Result<Vec<u8>, Error> {
        self.send_checked(request, Some(cancelled))
    }

    /// Use a prevalidated DNS answer for this socket only. Preserve the URL,
    /// Host header, SNI and exact certificate pin. Never resolve a second time.
    pub fn send_resolved(
        &self,
        request: Request<'_>,
        ip: std::net::IpAddr,
        cancelled: Option<&(dyn Fn() -> bool + Sync)>,
    ) -> Result<Vec<u8>, Error> {
        let mut route = self.clone();
        route.dial_ip = Some(ip);
        route.send_checked(request, cancelled)
    }

    fn send_checked(
        &self,
        request: Request<'_>,
        cancelled: Cancellation<'_>,
    ) -> Result<Vec<u8>, Error> {
        if cancelled.is_some_and(|check| check()) {
            return Err(Error::Cancelled);
        }
        if request.timeout_ms == 0 || request.connect_timeout_ms == Some(0) {
            return Err(Error::InvalidRequest);
        }
        // Discovery, pairing and cleanup use GET. The only GameStream POST
        // carries clipboard contents and must never reach a plaintext socket.
        if self.tls.is_none() && request.body.is_some() {
            return Err(Error::InvalidRequest);
        }
        if request.body.is_some_and(|body| body.len() > MAX_POST_BYTES) {
            return Err(Error::RequestTooLarge);
        }

        self.send_inner(request, cancelled)
    }
}

impl Request<'_> {
    fn uri(&self, paired: bool) -> Result<http::Uri, Error> {
        let uri: http::Uri = self.url.parse().map_err(|_| Error::InvalidRequest)?;
        let scheme = if paired { "https" } else { "http" };
        if uri.scheme_str() != Some(scheme) || self.url.contains('#') {
            return Err(Error::InvalidRequest);
        }
        Ok(uri)
    }
}

fn address(authority: &http::uri::Authority, paired: bool) -> Result<(&str, u16), Error> {
    if authority.as_str().contains('@') {
        return Err(Error::InvalidRequest);
    }
    let port = if authority.as_str() == authority.host() {
        if paired {
            443
        } else {
            80
        }
    } else {
        authority.port_u16().ok_or(Error::InvalidRequest)?
    };
    let host = authority.host().trim_matches(['[', ']']);
    if host.is_empty() {
        return Err(Error::InvalidRequest);
    }
    Ok((host, port))
}
