//! Blocking GameStream transport. Horizon builds use direct TCP by default.
//! Enable `switch-tls` for paired HTTPS with the SDK's patched ring, getrandom
//! and libc crates and a secure system getrandom implementation. No curl or
//! other portlibs are required for HTTP discovery.
#![forbid(unsafe_code)]

use std::{fmt, net::IpAddr, sync::Arc, time::Instant};
mod resolve;
pub use resolve::resolve_for_route;

// Unit tests and opt-in desktop loopbacks use the Switch socket adapter
// with the desktop standard library. Ordinary desktop consumers use Hyper.
#[cfg(not(any(target_os = "horizon", test, feature = "test-switch-transport")))]
mod desktop;
#[cfg(any(target_os = "horizon", test, feature = "test-switch-transport"))]
mod switch;
#[cfg(any(target_os = "horizon", test, feature = "test-switch-transport"))]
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

/// Body bytes and time spent draining them, excluding connection setup and headers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DownloadMeasurement {
    pub bytes: usize,
    pub elapsed: std::time::Duration,
}

/// The sysmodule handles 100.64.0.0/10 through ordinary sockets. Match the
/// built-in VPN serverinfo deadline without extending LAN or custom budgets.
pub fn switch_probe_timeout_ms(path: &str, ip: Option<IpAddr>, host: &str, ms: u32) -> u32 {
    if ms == 1000 && path == "/serverinfo" {
        if let Some(IpAddr::V4(addr)) = ip.or_else(|| host.parse().ok()).map(|ip| ip.to_canonical())
        {
            if matches!(addr.octets(), [100, 64..=127, _, _]) {
                return 20_000;
            }
        }
    }
    ms
}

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
    /// A different server leaf or explicit client-certificate rejection.
    /// Ordinary handshake interruptions must never trigger PIN recovery.
    CertificateRejected,
    Tls,
    TlsUnavailable,
    /// The final pinned pairing request was flushed, but the response
    /// stream ended or timed out before the first HTTP byte.
    PairReplyLost,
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
            Self::CertificateRejected => "TLS certificate rejected",
            Self::Tls => "TLS handshake failed",
            Self::TlsUnavailable => "Switch TLS support is disabled",
            Self::PairReplyLost => "No final pairing response",
            Self::Http => "HTTP exchange failed",
            Self::Status(code) => return write!(f, "HTTP status {code}"),
            Self::ResponseTooLarge => "response exceeded configured limit",
        })
    }
}

#[derive(Clone)]
pub struct Transport {
    interrupt: Option<SocketInterrupt>,
    dial_ip: Option<std::net::IpAddr>,
    tls: Option<Arc<ClientConfig>>,
    /// Only a mutually authenticated transport can derive an identity probe.
    paired_pin: Option<Arc<[u8]>>,
}

impl fmt::Debug for Transport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Transport")
            .field("paired", &self.paired_pin.is_some())
            .finish()
    }
}

/// One operation owns the socket. The UI can wake it without owning a file descriptor.
#[derive(Clone, Default)]
pub struct SocketInterrupt(std::sync::Arc<std::sync::Mutex<std::sync::Weak<std::net::TcpStream>>>);

impl SocketInterrupt {
    pub fn shutdown(&self) {
        let socket = self.0.lock().unwrap().upgrade();
        if let Some(socket) = socket {
            let _ = socket.shutdown(std::net::Shutdown::Both);
        }
    }
}

impl Transport {
    pub fn interruptible(&self, interrupt: SocketInterrupt) -> Self {
        let mut transport = self.clone();
        transport.interrupt = Some(interrupt);
        transport
    }

    /// HTTP only, for unauthenticated discovery and pairing.
    pub fn plain() -> Self {
        Self {
            tls: None,
            paired_pin: None,
            interrupt: None,
            dial_ip: None,
        }
    }

    /// HTTPS only. Supply the exact leaf DER authenticated during pairing.
    #[cfg(any(not(target_os = "horizon"), feature = "switch-tls"))]
    pub fn paired(client_pem: &[u8], key_pem: &[u8], server_der: &[u8]) -> Result<Self, Error> {
        let pin: Arc<[u8]> = server_der.into();
        Ok(Self {
            interrupt: None,
            dial_ip: None,
            tls: Some(tls::config(pin.clone(), Some((client_pem, key_pem)))?),
            paired_pin: Some(pin),
        })
    }

    #[cfg(all(target_os = "horizon", not(feature = "switch-tls")))]
    pub fn paired(_: &[u8], _: &[u8], _: &[u8]) -> Result<Self, Error> {
        Err(Error::TlsUnavailable)
    }

    /// Build a fresh HTTPS GET transport with the paired leaf pin alone.
    /// Never clone the paired TLS config, which holds the client signing key.
    #[cfg(any(not(target_os = "horizon"), feature = "switch-tls"))]
    pub fn identity_transport(&self) -> Result<Self, Error> {
        let pin = self.paired_pin.clone().ok_or(Error::Credentials)?;
        Ok(Self {
            interrupt: None,
            dial_ip: None,
            tls: Some(tls::config(pin, None)?),
            paired_pin: None,
        })
    }

    #[cfg(all(target_os = "horizon", not(feature = "switch-tls")))]
    pub fn identity_transport(&self) -> Result<Self, Error> {
        Err(Error::TlsUnavailable)
    }

    pub fn identity_only(&self) -> bool {
        self.tls.is_some() && self.paired_pin.is_none()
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

    /// Time a paired HTTPS GET without retaining its response body.
    pub fn measure_download(
        &self,
        request: Request<'_>,
        required_content_type: Option<&str>,
    ) -> Result<DownloadMeasurement, Error> {
        self.measure_download_checked(request, required_content_type, None)
    }

    pub fn measure_download_cancellable(
        &self,
        request: Request<'_>,
        required_content_type: Option<&str>,
        cancelled: &(dyn Fn() -> bool + Sync),
    ) -> Result<DownloadMeasurement, Error> {
        self.measure_download_checked(request, required_content_type, Some(cancelled))
    }

    /// Dial only the supplied address, retaining the original Host, SNI and pin.
    pub fn measure_download_resolved(
        &self,
        request: Request<'_>,
        required_content_type: Option<&str>,
        ip: std::net::IpAddr,
        cancelled: Option<&(dyn Fn() -> bool + Sync)>,
    ) -> Result<DownloadMeasurement, Error> {
        let mut route = self.clone();
        route.dial_ip = Some(ip);
        route.measure_download_checked(request, required_content_type, cancelled)
    }

    fn measure_download_checked(
        &self,
        request: Request<'_>,
        required_content_type: Option<&str>,
        cancelled: Cancellation<'_>,
    ) -> Result<DownloadMeasurement, Error> {
        if cancelled.is_some_and(|check| check()) {
            return Err(Error::Cancelled);
        }
        if request.timeout_ms == 0
            || request.connect_timeout_ms == Some(0)
            || self.paired_pin.is_none()
            || self.tls.is_none()
            || request.body.is_some()
            || request.max_response_bytes == 0
        {
            return Err(Error::InvalidRequest);
        }
        self.measure_download_inner(
            request,
            cancelled,
            ResponseSink::Measure(required_content_type),
        )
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
        // Clipboard POSTs require mutual TLS, including an empty clipboard.
        if self.paired_pin.is_none() && request.body.is_some() {
            return Err(Error::InvalidRequest);
        }
        if request.body.is_some_and(|body| body.len() > MAX_POST_BYTES) {
            return Err(Error::RequestTooLarge);
        }

        // A regular send uses the same exchange and keeps the response bytes.
        let mut body = Vec::new();
        self.measure_download_inner(request, cancelled, ResponseSink::Collect(&mut body))?;
        Ok(body)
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

fn content_type_matches(header_value: &str, required: &str) -> bool {
    fn media_type(value: &str) -> &str {
        value
            .split_once(';')
            .map_or(value, |(media, _)| media)
            .trim()
    }
    media_type(header_value).eq_ignore_ascii_case(media_type(required))
}

fn check_content_types<'a>(
    mut values: impl Iterator<Item = &'a [u8]>,
    required: Option<&str>,
) -> Result<(), Error> {
    let Some(first) = values.next() else {
        return if required.is_none() {
            Ok(())
        } else {
            Err(Error::Http)
        };
    };
    let first = std::str::from_utf8(first).map_err(|_| Error::Http)?;
    if required.is_some_and(|expected| !content_type_matches(first, expected)) {
        return Err(Error::Http);
    }
    // Even when the caller accepts any media type, reject conflicting headers.
    for value in values {
        let value = std::str::from_utf8(value).map_err(|_| Error::Http)?;
        if !content_type_matches(value, first) {
            return Err(Error::Http);
        }
    }
    Ok(())
}

enum ResponseSink<'a> {
    Collect(&'a mut Vec<u8>),
    Measure(Option<&'a str>),
}

impl<'a> ResponseSink<'a> {
    fn prepare<'h>(
        self,
        status: u16,
        identity_only: bool,
        content_types: impl Iterator<Item = &'h [u8]>,
        max: usize,
    ) -> Result<ResponseBody<'a>, Error> {
        if !(200..=299).contains(&status)
            || (status != 200 && (identity_only || matches!(self, Self::Measure(_))))
        {
            return Err(Error::Status(status));
        }
        let output = match self {
            Self::Collect(output) => Some(output),
            Self::Measure(required) => {
                check_content_types(content_types, required)?;
                None
            }
        };
        Ok(ResponseBody {
            output,
            max,
            bytes: 0,
        })
    }
}

/// Both adapters enforce the same byte budget, even without Content-Length.
struct ResponseBody<'a> {
    output: Option<&'a mut Vec<u8>>,
    max: usize,
    bytes: usize,
}

impl ResponseBody<'_> {
    fn check_size(&self, additional: u64) -> Result<(), Error> {
        if additional > (self.max - self.bytes) as u64 {
            return Err(Error::ResponseTooLarge);
        }
        Ok(())
    }

    fn push(&mut self, chunk: &[u8]) -> Result<(), Error> {
        self.check_size(chunk.len() as u64)?;
        if let Some(output) = &mut self.output {
            output.extend_from_slice(chunk);
        }
        self.bytes += chunk.len();
        Ok(())
    }

    fn finish(self, started: Instant) -> DownloadMeasurement {
        DownloadMeasurement {
            bytes: self.bytes,
            elapsed: started.elapsed(),
        }
    }
}
