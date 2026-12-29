//! Blocking HTTP/1.1 for the Switch's patched std::net. One direct connection
//! per request, with no environment proxy, redirect or connection reuse.
use std::{
    io::{self, BufRead, BufReader, Read, Write},
    net::{IpAddr, SocketAddr, TcpStream, ToSocketAddrs},
    time::{Duration, Instant},
};

use crate::{
    Cancellation, DownloadMeasurement, Error, Request, ResponseBody, ResponseSink, Transport,
    CANCEL_POLL,
};

mod workers;
static NETWORK: workers::Network = workers::Network::new();

/// Permanently stop the Switch transport, wait for active requests to release
/// their sockets and join every resolver. Safe to call more than once.
///
/// Call on the main thread after signalling cancellation and before returning
/// to libnx for socketExit(). Never call from a request's cancellation callback.
/// A pending OS lookup may delay shutdown beyond its original request deadline.
pub fn shutdown_switch_transport() {
    NETWORK.shutdown();
}

const MAX_INFORMATIONAL: usize = 8;
const MAX_HEAD_BYTES: usize = 32 * 1024;

// The sysmodule handles 100.64.0.0/10 through ordinary sockets. Match the
// built-in VPN serverinfo deadline without extending LAN or custom budgets.
fn probe_timeout_ms(path: &str, ip: Option<IpAddr>, host: &str, ms: u32) -> u32 {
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

#[test]
fn only_extend_direct_tailnet_server_info() {
    for (host, expected) in [
        ("100.63.255.255", 1000),
        ("100.64.0.0", 20_000),
        ("100.88.1.2", 20_000),
        ("100.127.255.255", 20_000),
        ("100.128.0.0", 1000),
        ("192.168.0.1", 1000),
    ] {
        assert_eq!(probe_timeout_ms("/serverinfo", None, host, 1000), expected);
    }
    let ip = Some("100.64.1.2".parse().unwrap());
    assert_eq!(probe_timeout_ms("/serverinfo", ip, "pc", 1000), 20_000);
    assert_eq!(probe_timeout_ms("/serverinfo", ip, "pc", 20_000), 20_000);
    assert_eq!(probe_timeout_ms("/pair", ip, "pc", 1000), 1000);
    assert_eq!(
        probe_timeout_ms(
            "/serverinfo",
            Some("127.0.0.1".parse().unwrap()),
            "100.64.1.2",
            1000
        ),
        1000
    );
}

impl Transport {
    pub(super) fn measure_download_inner(
        &self,
        request: Request<'_>,
        cancelled: Cancellation<'_>,
        sink: ResponseSink<'_>,
    ) -> Result<DownloadMeasurement, Error> {
        // Declared first so all sockets and channel receivers drop before
        // shutdown is allowed to return, including on errors and cancellation.
        let guard = NETWORK.begin()?;
        let start = Instant::now();
        let uri = request.uri(self.tls.is_some())?;
        let authority = uri.authority().ok_or(Error::InvalidRequest)?;
        let (host, port) = crate::address(authority, self.tls.is_some())?;
        let timeout_ms = probe_timeout_ms(uri.path(), self.dial_ip, host, request.timeout_ms);
        let deadline = start + Duration::from_millis(timeout_ms.into());
        let connect_ms = match request.connect_timeout_ms {
            Some(ms) if ms != request.timeout_ms => ms,
            _ => timeout_ms,
        };
        let connect_ms = if uri.path() == "/pair" && host == "127.0.0.1" {
            connect_ms.min(3000)
        } else {
            connect_ms
        };
        let connect_by = deadline.min(start + Duration::from_millis(connect_ms.into()));
        let target = uri.path_and_query().ok_or(Error::InvalidRequest)?.as_str();
        if !target.starts_with('/') {
            return Err(Error::InvalidRequest);
        }
        let tcp = match self.dial_ip {
            Some(ip) => connect(&guard, &ip.to_string(), port, connect_by, cancelled),
            None => connect(&guard, host, port, connect_by, cancelled),
        };
        if TRACE {
            if let Err(ref error) = tcp {
                trace(
                    "connect_request",
                    format_args!("{host}:{port}"),
                    start,
                    error,
                );
            }
        }
        // A silent loopback relay can hold the certificate request for two
        // minutes. Keep cancellation independent of SO_RCVTIMEO on Horizon.
        let tcp = std::sync::Arc::new(tcp?);
        if let Some(interrupt) = &self.interrupt {
            *interrupt.0.lock().unwrap() = std::sync::Arc::downgrade(&tcp);
            poll_timeout(deadline, cancelled)?;
        }
        let pairing = cancelled.is_some() && uri.path() == "/pair";
        if pairing {
            tcp.set_nonblocking(true).map_err(io_error)?;
        }
        let stream = Socket {
            tcp,
            pairing,
            deadline,
            cancelled,
        };

        #[cfg(any(not(target_os = "horizon"), feature = "switch-tls"))]
        if let Some(config) = &self.tls {
            use crate::rustls::{pki_types::ServerName, ClientConnection, StreamOwned};

            let name = ServerName::try_from(host).map_err(|_| Error::InvalidRequest)?;
            let mut tls =
                ClientConnection::new(config.clone(), name.to_owned()).map_err(|_| Error::Tls)?;
            let mut stream = stream;
            stream.deadline = connect_by;
            tls.complete_io(&mut stream).map_err(|e| {
                if TRACE {
                    trace_io("tls", format_args!("{host}:{port}"), start, &e);
                }
                if crate::tls::credential_rejected(&e) {
                    return Error::CertificateRejected;
                }
                match io_error(e) {
                    Error::Timeout => Error::Timeout,
                    Error::Cancelled => Error::Cancelled,
                    _ => Error::Tls,
                }
            })?;
            if tls.is_handshaking() {
                return Err(Error::Tls);
            }
            stream.deadline = deadline;
            return exchange(
                StreamOwned::new(tls, stream),
                authority.as_str(),
                target,
                request,
                self.identity_only(),
                sink,
            );
        }
        exchange(stream, authority.as_str(), target, request, false, sink)
    }
}

// Opt in at build time only. Never log URLs, credentials or response bodies.
const TRACE: bool = cfg!(target_os = "horizon") && option_env!("ARTEMIS_CONNECT_TRACE").is_some();

fn trace(
    stage: &str,
    destination: impl std::fmt::Display,
    start: Instant,
    result: &dyn std::fmt::Debug,
) {
    use std::sync::{Mutex, OnceLock};
    static LOG: OnceLock<Mutex<Option<std::fs::File>>> = OnceLock::new();
    let elapsed = start.elapsed().as_millis();
    let log = LOG
        .get_or_init(|| Mutex::new(std::fs::File::create("sdmc:/switch/AriaNX-connect.log").ok()));
    if let Ok(mut file) = log.lock() {
        if let Some(out) = file.as_mut() {
            let _ = writeln!(
                out,
                "stage={stage} destination={destination} elapsed_ms={elapsed} result={result:?}"
            );
        }
    }
}

fn trace_io(stage: &str, destination: impl std::fmt::Display, start: Instant, error: &io::Error) {
    trace(
        stage,
        destination,
        start,
        &format_args!("{:?} errno={:?}", error.kind(), error.raw_os_error()),
    );
}

fn connect(
    guard: &workers::RequestGuard<'_>,
    host: &str,
    port: u16,
    deadline: Instant,
    cancelled: Cancellation<'_>,
) -> Result<TcpStream, Error> {
    if cancelled.is_none() {
        if let Ok(ip) = host.parse::<IpAddr>() {
            return dial([SocketAddr::new(ip, port)], deadline);
        }
    }
    let host = host.to_owned();
    run_worker(guard, deadline, cancelled, move || {
        let start = Instant::now();
        let addresses = (host.as_str(), port).to_socket_addrs().map_err(|e| {
            if TRACE {
                trace_io("resolve", &host, start, &e);
            }
            Error::Connection
        })?;
        dial(addresses, deadline)
    })
}

fn run_worker(
    guard: &workers::RequestGuard<'_>,
    deadline: Instant,
    cancelled: Cancellation<'_>,
    task: impl FnOnce() -> Result<TcpStream, Error> + Send + 'static,
) -> Result<TcpStream, Error> {
    run_task(guard, deadline, cancelled, task)
}

pub(crate) fn resolve(
    host: String,
    deadline: Instant,
    cancelled: Cancellation<'_>,
) -> Result<Vec<IpAddr>, Error> {
    let guard = NETWORK.begin()?;
    run_task(&guard, deadline, cancelled, move || {
        Ok((host.as_str(), 0)
            .to_socket_addrs()
            .map_err(|_| Error::Connection)?
            .map(|a| a.ip())
            .collect())
    })
}

fn run_task<T: Send + 'static>(
    guard: &workers::RequestGuard<'_>,
    deadline: Instant,
    cancelled: Cancellation<'_>,
    task: impl FnOnce() -> Result<T, Error> + Send + 'static,
) -> Result<T, Error> {
    poll_timeout(deadline, cancelled)?;
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    guard.spawn(|| {
        std::thread::Builder::new().spawn(move || {
            // A late socket is dropped here without receiving any credentials.
            let _ = tx.send(task());
        })
    })?;
    loop {
        let wait = poll_timeout(deadline, cancelled)?;
        match rx.recv_timeout(wait) {
            Ok(result) => return result,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return Err(Error::Connection),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
        }
    }
}

fn dial(
    addresses: impl IntoIterator<Item = SocketAddr>,
    deadline: Instant,
) -> Result<TcpStream, Error> {
    for address in addresses {
        let timeout = remaining(deadline)?;
        let start = TRACE.then(Instant::now);
        let result = TcpStream::connect_timeout(&address, timeout);
        if let Some(start) = start {
            match &result {
                Ok(_) => trace("tcp", address, start, &"connected"),
                Err(e) => trace_io("tcp", address, start, e),
            }
        }
        match result {
            Ok(stream) => return Ok(stream),
            Err(e) if e.kind() == io::ErrorKind::TimedOut => return Err(Error::Timeout),
            Err(_) => continue,
        }
    }
    Err(Error::Connection)
}

fn poll_timeout(deadline: Instant, cancelled: Cancellation<'_>) -> Result<Duration, Error> {
    match cancelled {
        Some(check) if check() => Err(Error::Cancelled),
        Some(_) => Ok(remaining(deadline)?.min(CANCEL_POLL)),
        None => remaining(deadline),
    }
}

fn remaining(deadline: Instant) -> Result<Duration, Error> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|d| !d.is_zero())
        .ok_or(Error::Timeout)
}

fn io_error(e: io::Error) -> Error {
    if let Some(cause) = e.get_ref().and_then(|err| err.downcast_ref::<Error>()) {
        if *cause == Error::Cancelled {
            return Error::Cancelled;
        }
    }
    match e.kind() {
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => Error::Timeout,
        _ => Error::Http,
    }
}

// Recalculate before every syscall so partial reads and TLS records cannot
// reset the timeout by making incremental progress.
struct Socket<'a> {
    tcp: std::sync::Arc<TcpStream>,
    pairing: bool,
    deadline: Instant,
    cancelled: Cancellation<'a>,
}

impl Socket<'_> {
    // Retry only a socket operation that transferred zero bytes on timeout.
    // HTTP and rustls retain their original state for the entire exchange.
    fn poll_io(
        &self,
        mut operation: impl FnMut(&TcpStream, Duration) -> io::Result<usize>,
    ) -> io::Result<usize> {
        loop {
            let wait = poll_timeout(self.deadline, self.cancelled).map_err(|e| match e {
                Error::Timeout => io::ErrorKind::TimedOut.into(),
                _ => io::Error::other(e),
            })?;
            match operation(&self.tcp, wait) {
                Err(e)
                    if self.cancelled.is_some()
                        && matches!(
                            e.kind(),
                            io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
                        ) =>
                {
                    if self.pairing {
                        std::thread::sleep(wait.min(Duration::from_millis(10)));
                    }
                    continue;
                }
                result => return result,
            }
        }
    }
}

impl Read for Socket<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.poll_io(|mut tcp, wait| {
            if !self.pairing {
                tcp.set_read_timeout(Some(wait))?;
            }
            tcp.read(buf)
        })
    }
}

impl Write for Socket<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.poll_io(|mut tcp, wait| {
            if !self.pairing {
                tcp.set_write_timeout(Some(wait))?;
            }
            tcp.write(buf)
        })
    }

    fn flush(&mut self) -> io::Result<()> {
        self.tcp.as_ref().flush()
    }
}

fn exchange(
    mut stream: impl Read + Write,
    authority: &str,
    target: &str,
    request: Request<'_>,
    identity_only: bool,
    sink: ResponseSink<'_>,
) -> Result<DownloadMeasurement, Error> {
    let method = if request.body.is_some() {
        "POST"
    } else {
        "GET"
    };
    let mut headers =
        format!("{method} {target} HTTP/1.1\r\nHost: {authority}\r\nConnection: close\r\n");
    if let Some(body) = request.body {
        headers.push_str(&format!(
            "Content-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\n",
            body.len()
        ));
    }
    headers.push_str("\r\n");
    stream.write_all(headers.as_bytes()).map_err(io_error)?;
    if let Some(body) = request.body {
        stream.write_all(body.as_bytes()).map_err(io_error)?;
    }
    stream.flush().map_err(io_error)?;
    // Reuse the reader's own storage to drain TLS records without a body-sized buffer.
    let mut input = match sink {
        ResponseSink::Measure(_) => BufReader::with_capacity(16 * 1024, stream),
        ResponseSink::Collect(_) => BufReader::new(stream),
    };
    // Only a completely missing final reply can trigger a read-only check.
    // Never turn TLS alerts, invalid HTTP, partial messages or cancellations
    // into evidence of a dropped acknowledgement.
    if matches!(sink, ResponseSink::Collect(_))
        && !identity_only
        && request.body.is_none()
        && request.url.starts_with("https://")
        && target.starts_with("/pair?")
        && target.ends_with("&phrase=pairchallenge")
    {
        use io::ErrorKind::*;
        match input.fill_buf() {
            Ok([]) => return Err(Error::PairReplyLost),
            Err(e)
                if matches!(
                    e.kind(),
                    TimedOut | WouldBlock | ConnectionReset | UnexpectedEof
                ) =>
            {
                return Err(Error::PairReplyLost);
            }
            Err(e) => return Err(io_error(e)),
            Ok(_) => {}
        }
    }
    response(input, request.max_response_bytes, identity_only, sink)
}

fn read_line(input: &mut impl BufRead, buffer: &mut Vec<u8>, cap: usize) -> Result<usize, Error> {
    let available = cap - buffer.len();
    let n = input
        .take(available as u64)
        .read_until(b'\n', buffer)
        .map_err(io_error)?;
    if n < 2 || !buffer.ends_with(b"\r\n") {
        return Err(Error::Http);
    }
    Ok(n)
}

fn response(
    mut input: impl BufRead,
    max: usize,
    identity_only: bool,
    sink: ResponseSink<'_>,
) -> Result<DownloadMeasurement, Error> {
    let mut head = Vec::new();
    let mut budget = MAX_HEAD_BYTES;
    for _ in 0..=MAX_INFORMATIONAL {
        head.clear();
        while read_line(&mut input, &mut head, budget)? != 2 {}
        budget -= head.len();
        let mut headers = [httparse::EMPTY_HEADER; 100];
        let mut response = httparse::Response::new(&mut headers);
        if !response
            .parse(&head)
            .map_err(|_| Error::Http)?
            .is_complete()
        {
            return Err(Error::Http);
        }
        let status = response.code.ok_or(Error::Http)?;
        // A protocol switch is a final, unsuccessful response.
        if (100..=199).contains(&status) && status != 101 {
            continue;
        }
        let types = response
            .headers
            .iter()
            .filter(|header| header.name.eq_ignore_ascii_case("Content-Type"))
            .map(|header| header.value);
        let body = sink.prepare(status, identity_only, types, max)?;
        if status == 204 {
            return Ok(DownloadMeasurement {
                bytes: 0,
                elapsed: Duration::ZERO,
            });
        }
        return read_body(input, response.headers, body);
    }
    Err(Error::Http)
}

fn read_body(
    mut input: impl BufRead,
    headers: &[httparse::Header<'_>],
    mut body: ResponseBody<'_>,
) -> Result<DownloadMeasurement, Error> {
    let mut length = None;
    let mut chunked = false;
    for header in headers {
        if header.name.eq_ignore_ascii_case("Content-Length") {
            if length.is_some() || !header.value.iter().all(u8::is_ascii_digit) {
                return Err(Error::Http);
            }
            length = Some(
                std::str::from_utf8(header.value)
                    .map_err(|_| Error::Http)?
                    .parse::<u64>()
                    .map_err(|_| Error::Http)?,
            );
        } else if header.name.eq_ignore_ascii_case("Transfer-Encoding") {
            if chunked || !header.value.eq_ignore_ascii_case(b"chunked") {
                return Err(Error::Http);
            }
            chunked = true;
        }
    }
    if length.is_some() && chunked {
        return Err(Error::Http);
    }
    let started = Instant::now();
    if chunked {
        let mut line = Vec::new();
        loop {
            line.clear();
            read_line(&mut input, &mut line, 1024)?;
            let httparse::Status::Complete((_, size)) =
                httparse::parse_chunk_size(&line).map_err(|_| Error::Http)?
            else {
                return Err(Error::Http);
            };
            if size == 0 {
                line.clear();
                while read_line(&mut input, &mut line, MAX_HEAD_BYTES)? != 2 {}
                break;
            }
            drain_body(&mut input, &mut body, Some(size))?;
            let mut end = [0; 2];
            input.read_exact(&mut end).map_err(io_error)?;
            if &end != b"\r\n" {
                return Err(Error::Http);
            }
        }
    } else {
        drain_body(&mut input, &mut body, length)?;
    }
    Ok(body.finish(started))
}

// For a declared length, leave the chunk terminator or next header in the
// reader. Only a close-delimited response may end at an arbitrary EOF.
fn drain_body(
    input: &mut impl BufRead,
    body: &mut ResponseBody<'_>,
    size: Option<u64>,
) -> Result<(), Error> {
    if let Some(size) = size {
        body.check_size(size)?;
    }
    let mut input = input.take(size.unwrap_or(u64::MAX));
    loop {
        let available = input.fill_buf().map_err(io_error)?;
        if available.is_empty() {
            break;
        }
        let count = available.len();
        body.push(available)?;
        input.consume(count);
    }
    if size.is_some() && input.limit() != 0 {
        return Err(Error::Http);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn collect(input: &[u8]) -> Result<Vec<u8>, Error> {
        let mut body = Vec::new();
        response(input, 0, false, ResponseSink::Collect(&mut body))?;
        Ok(body)
    }

    #[test]
    fn interim_heads_share_count_and_byte_budgets() {
        let hints = "HTTP/1.1 103 Early Hints\r\n\r\n";
        let end = "HTTP/1.1 204 No Content\r\n\r\n";
        let valid = hints.repeat(MAX_INFORMATIONAL) + end;
        assert_eq!(collect(valid.as_bytes()), Ok(Vec::new()));
        let excess = hints.to_owned() + &valid;
        assert_eq!(collect(excess.as_bytes()), Err(Error::Http));
        let large = format!(
            "HTTP/1.1 103 Early Hints\r\nX: {}\r\n\r\n",
            "x".repeat(MAX_HEAD_BYTES / 2)
        );
        let excess = large.repeat(2) + end;
        assert_eq!(collect(excess.as_bytes()), Err(Error::Http));
        assert_eq!(collect(hints.as_bytes()), Err(Error::Http));
    }
}
