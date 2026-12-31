use crate::{
    Cancellation, DownloadMeasurement, Error, Request, ResponseSink, Transport, CANCEL_POLL,
};
use http_body_util::{BodyExt, Full};
use hyper::{
    body::{Body, Bytes},
    client::conn::http1,
    header::{CONTENT_LENGTH, CONTENT_TYPE, HOST},
};
use hyper_util::rt::TokioIo;
use std::time::{Duration, Instant};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    net::TcpStream,
    runtime,
    time::timeout,
};
use tokio_rustls::TlsConnector;

impl Transport {
    pub(super) fn measure_download_inner(
        &self,
        request: Request<'_>,
        cancelled: Cancellation<'_>,
        sink: ResponseSink<'_>,
    ) -> Result<DownloadMeasurement, Error> {
        if runtime::Handle::try_current().is_ok() {
            // Avoid nesting block_on when called from an existing runtime.
            return std::thread::scope(|scope| {
                std::thread::Builder::new()
                    .spawn_scoped(scope, || self.run(request, cancelled, sink))
                    .map_err(|_| Error::Connection)?
                    .join()
                    .map_err(|_| Error::Connection)?
            });
        }
        self.run(request, cancelled, sink)
    }

    fn run(
        &self,
        request: Request<'_>,
        cancelled: Cancellation<'_>,
        sink: ResponseSink<'_>,
    ) -> Result<DownloadMeasurement, Error> {
        let runtime = runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|_| Error::Connection)?;
        let result = runtime.block_on(async {
            let exchange = timeout(
                Duration::from_millis(request.timeout_ms.into()),
                self.execute(request, sink),
            );
            // Poll one future. Dropping the runtime closes Hyper's connection
            // task as well as the outstanding request.
            tokio::pin!(exchange);
            if let Some(check) = cancelled {
                loop {
                    if check() {
                        return Err(Error::Cancelled);
                    }
                    if let Ok(result) = timeout(CANCEL_POLL, exchange.as_mut()).await {
                        return result.map_err(|_| Error::Timeout)?;
                    }
                }
            }
            exchange.await.map_err(|_| Error::Timeout)?
        });
        // A timed-out OS resolver may still be running on a blocking worker.
        runtime.shutdown_background();
        result
    }

    async fn execute(
        &self,
        request: Request<'_>,
        sink: ResponseSink<'_>,
    ) -> Result<DownloadMeasurement, Error> {
        let uri = request.uri(self.tls.is_some())?;
        let authority = uri.authority().ok_or(Error::InvalidRequest)?;
        let (host, port) = crate::address(authority, self.tls.is_some())?;
        let name = crate::rustls::pki_types::ServerName::try_from(host)
            .map_err(|_| Error::InvalidRequest)?;
        let connect = async {
            let socket = match self.dial_ip {
                Some(ip) => TcpStream::connect((ip, port)).await,
                None => TcpStream::connect((host, port)).await,
            }
            .map_err(|_| Error::Connection)?;
            match &self.tls {
                Some(tls) => {
                    let stream = TlsConnector::from(tls.clone())
                        .connect(name.to_owned(), socket)
                        .await
                        .map_err(|error| {
                            if crate::tls::credential_rejected(&error) {
                                Error::CertificateRejected
                            } else {
                                Error::Tls
                            }
                        })?;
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
        let mut output = sink.prepare(
            response.status().as_u16(),
            self.identity_only(),
            response
                .headers()
                .get_all(CONTENT_TYPE)
                .iter()
                .map(|value| value.as_bytes()),
            request.max_response_bytes,
        )?;
        let mut body = response.into_body();
        output.check_size(body.size_hint().lower())?;
        let started = Instant::now();
        while let Some(frame) = body.frame().await {
            if let Ok(chunk) = frame.map_err(|_| Error::Http)?.into_data() {
                output.push(&chunk)?;
            }
        }
        Ok(output.finish(started))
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
