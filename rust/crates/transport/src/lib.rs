//! Blocking desktop GameStream HTTP transport.
#![forbid(unsafe_code)]

mod tls;

use std::{fmt, time::Duration};

use http_body_util::{BodyExt, Full};
use hyper::{
    body::{Body, Bytes},
    client::conn::http1,
    header::{CONTENT_LENGTH, CONTENT_TYPE, HOST},
    Uri,
};
use hyper_util::rt::TokioIo;
use tokio::{
    io::{AsyncRead, AsyncWrite},
    net::TcpStream,
    runtime,
    time::timeout,
};
use tokio_rustls::{rustls::pki_types::ServerName, TlsConnector};

// Apollo clipboard is the only GameStream POST endpoint.
const MAX_POST_BYTES: usize = 64 * 1024;

pub struct Request<'a> {
    pub url: &'a str,
    /// None sends GET. Some sends UTF-8 text, including an empty clipboard.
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
    Connection,
    Tls,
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
            Self::Connection => "connection failed",
            Self::Tls => "TLS handshake failed",
            Self::Http => "HTTP exchange failed",
            Self::Status(code) => return write!(f, "HTTP status {code}"),
            Self::ResponseTooLarge => "response exceeded configured limit",
        })
    }
}

#[derive(Clone)]
pub struct Transport {
    tls: Option<TlsConnector>,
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
        Self { tls: None }
    }

    /// HTTPS only. Supply the exact leaf DER authenticated during pairing.
    pub fn paired(client_pem: &[u8], key_pem: &[u8], server_der: &[u8]) -> Result<Self, Error> {
        Ok(Self {
            tls: Some(tls::connector(client_pem, key_pem, server_der)?),
        })
    }

    /// Send one direct HTTP/1.1 request. Use a blocking worker in async applications.
    pub fn send(&self, request: Request<'_>) -> Result<Vec<u8>, Error> {
        if request.timeout_ms == 0 || request.connect_timeout_ms == Some(0) {
            return Err(Error::InvalidRequest);
        }
        if request.body.is_some_and(|body| body.len() > MAX_POST_BYTES) {
            return Err(Error::RequestTooLarge);
        }

        if runtime::Handle::try_current().is_ok() {
            // Avoid nesting block_on when called from an existing runtime.
            return std::thread::scope(|scope| {
                std::thread::Builder::new()
                    .spawn_scoped(scope, || self.run(request))
                    .map_err(|_| Error::Connection)?
                    .join()
                    .map_err(|_| Error::Connection)?
            });
        }
        self.run(request)
    }

    fn run(&self, request: Request<'_>) -> Result<Vec<u8>, Error> {
        let runtime = runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|_| Error::Connection)?;
        let result = runtime.block_on(async {
            timeout(
                Duration::from_millis(request.timeout_ms.into()),
                self.execute(request),
            )
            .await
            .map_err(|_| Error::Timeout)?
        });
        // A timed-out OS resolver may still be running on a blocking worker.
        runtime.shutdown_background();
        result
    }

    async fn execute(&self, request: Request<'_>) -> Result<Vec<u8>, Error> {
        let uri: Uri = request.url.parse().map_err(|_| Error::InvalidRequest)?;
        let authority = uri.authority().ok_or(Error::InvalidRequest)?;
        let default_port = match (uri.scheme_str(), &self.tls) {
            (Some("http"), None) => 80,
            (Some("https"), Some(_)) => 443,
            _ => return Err(Error::InvalidRequest),
        };
        if authority.as_str().contains('@') || request.url.contains('#') {
            return Err(Error::InvalidRequest);
        }
        let port = if authority.as_str() == authority.host() {
            default_port
        } else {
            authority.port_u16().ok_or(Error::InvalidRequest)?
        };
        let host = authority.host().trim_matches(['[', ']']);
        let name = ServerName::try_from(host).map_err(|_| Error::InvalidRequest)?;
        let connect = async {
            let socket = TcpStream::connect((host, port))
                .await
                .map_err(|_| Error::Connection)?;
            match &self.tls {
                Some(tls) => {
                    let stream = tls
                        .connect(name.to_owned(), socket)
                        .await
                        .map_err(|_| Error::Tls)?;
                    start_http(stream).await
                }
                None => start_http(socket).await,
            }
        };
        let limit = request.connect_timeout_ms.unwrap_or(request.timeout_ms);
        let mut sender = timeout(Duration::from_millis(limit.into()), connect)
            .await
            .map_err(|_| Error::Timeout)??;

        let mut builder = hyper::Request::builder()
            .uri(uri.path_and_query().ok_or(Error::InvalidRequest)?.as_str())
            .header(HOST, authority.as_str());
        if let Some(text) = request.body {
            builder = builder
                .method("POST")
                .header(CONTENT_LENGTH, text.len())
                .header(CONTENT_TYPE, "text/plain; charset=utf-8");
        }
        let body = Bytes::copy_from_slice(request.body.unwrap_or_default().as_bytes());
        let message = builder
            .body(Full::new(body))
            .map_err(|_| Error::InvalidRequest)?;
        let response = sender
            .send_request(message)
            .await
            .map_err(|_| Error::Http)?;
        if !response.status().is_success() {
            return Err(Error::Status(response.status().as_u16()));
        }

        let mut body = response.into_body();
        let max = request.max_response_bytes;
        if body.size_hint().lower() > max as u64 {
            return Err(Error::ResponseTooLarge);
        }
        let mut bytes = Vec::new();
        while let Some(frame) = body.frame().await {
            if let Ok(chunk) = frame.map_err(|_| Error::Http)?.into_data() {
                if chunk.len() > max - bytes.len() {
                    return Err(Error::ResponseTooLarge);
                }
                bytes.extend_from_slice(&chunk);
            }
        }
        Ok(bytes)
    }
}

async fn start_http(
    stream: impl AsyncRead + AsyncWrite + Unpin + Send + 'static,
) -> Result<http1::SendRequest<Full<Bytes>>, Error> {
    let (sender, connection) = http1::handshake(TokioIo::new(stream))
        .await
        .map_err(|_| Error::Http)?;
    tokio::spawn(connection);
    Ok(sender)
}
