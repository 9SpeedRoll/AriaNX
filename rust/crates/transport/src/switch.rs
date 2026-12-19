//! Blocking HTTP/1.1 for the Switch's patched std::net. One direct connection
//! per request, with no environment proxy, redirect or connection reuse.
use std::{
    io::{self, BufRead, BufReader, Read, Write},
    net::{IpAddr, SocketAddr, TcpStream, ToSocketAddrs},
    time::{Duration, Instant},
};

use crate::{Error, Request, Transport};

impl Transport {
    pub(super) fn send_inner(&self, request: Request<'_>) -> Result<Vec<u8>, Error> {
        let start = Instant::now();
        let deadline = start + Duration::from_millis(request.timeout_ms.into());
        let connect_ms = request.connect_timeout_ms.unwrap_or(request.timeout_ms);
        let connect_by = deadline.min(start + Duration::from_millis(connect_ms.into()));
        let uri = request.uri(self.tls.is_some())?;
        let authority = uri.authority().ok_or(Error::InvalidRequest)?;
        let (host, port) = crate::address(authority, self.tls.is_some())?;
        let target = uri.path_and_query().ok_or(Error::InvalidRequest)?.as_str();
        if !target.starts_with('/') {
            return Err(Error::InvalidRequest);
        }
        let stream = Socket {
            tcp: connect(host, port, connect_by)?,
            deadline,
        };

        #[cfg(any(not(target_os = "horizon"), feature = "switch-tls"))]
        if let Some(config) = &self.tls {
            use crate::rustls::{pki_types::ServerName, ClientConnection, StreamOwned};

            let name = ServerName::try_from(host).map_err(|_| Error::InvalidRequest)?;
            let mut tls =
                ClientConnection::new(config.clone(), name.to_owned()).map_err(|_| Error::Tls)?;
            let mut stream = stream;
            stream.deadline = connect_by;
            tls.complete_io(&mut stream)
                .map_err(|e| match io_error(e) {
                    Error::Timeout => Error::Timeout,
                    _ => Error::Tls,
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
            );
        }
        exchange(stream, authority.as_str(), target, request)
    }
}

fn connect(host: &str, port: u16, deadline: Instant) -> Result<TcpStream, Error> {
    let addresses = if let Ok(ip) = host.parse::<IpAddr>() {
        vec![SocketAddr::new(ip, port)]
    } else {
        // std has no timed getaddrinfo. Numeric discovery probes never spawn.
        let host = host.to_owned();
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        std::thread::Builder::new()
            .spawn(move || {
                let _ = tx.send(
                    (host.as_str(), port)
                        .to_socket_addrs()
                        .map(Iterator::collect),
                );
            })
            .map_err(|_| Error::Connection)?;
        rx.recv_timeout(remaining(deadline)?)
            .map_err(|_| Error::Timeout)?
            .map_err(|_| Error::Connection)?
    };
    for address in addresses {
        match TcpStream::connect_timeout(&address, remaining(deadline)?) {
            Ok(stream) => return Ok(stream),
            Err(e) if e.kind() == io::ErrorKind::TimedOut => return Err(Error::Timeout),
            Err(_) => continue,
        }
    }
    Err(Error::Connection)
}

fn remaining(deadline: Instant) -> Result<Duration, Error> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|d| !d.is_zero())
        .ok_or(Error::Timeout)
}

fn io_error(e: io::Error) -> Error {
    match e.kind() {
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => Error::Timeout,
        _ => Error::Http,
    }
}

// Recalculate before every syscall so partial reads and TLS records cannot
// reset the timeout by making incremental progress.
struct Socket {
    tcp: TcpStream,
    deadline: Instant,
}

impl Socket {
    fn timeout(&self) -> io::Result<Option<Duration>> {
        remaining(self.deadline)
            .map(Some)
            .map_err(|_| io::ErrorKind::TimedOut.into())
    }
}

impl Read for Socket {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.tcp.set_read_timeout(self.timeout()?)?;
        self.tcp.read(buf)
    }
}

impl Write for Socket {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.tcp.set_write_timeout(self.timeout()?)?;
        self.tcp.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.tcp.flush()
    }
}

fn exchange(
    mut stream: impl Read + Write,
    authority: &str,
    target: &str,
    request: Request<'_>,
) -> Result<Vec<u8>, Error> {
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
    response(BufReader::new(stream), request.max_response_bytes)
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

fn response(mut input: impl BufRead, max: usize) -> Result<Vec<u8>, Error> {
    let mut head = Vec::new();
    while read_line(&mut input, &mut head, 32 * 1024)? != 2 {}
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
    if !(200..300).contains(&status) {
        return Err(Error::Status(status));
    }
    if status == 204 {
        return Ok(Vec::new());
    }

    let mut length = None;
    let mut chunked = false;
    for header in response.headers {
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
    let mut body = Vec::new();
    match (length, chunked) {
        (Some(_), true) => return Err(Error::Http),
        (Some(size), false) => append_exact(&mut input, &mut body, size, max)?,
        (None, true) => {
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
                    while read_line(&mut input, &mut line, 32 * 1024)? != 2 {}
                    break;
                }
                append_exact(&mut input, &mut body, size, max)?;
                let mut end = [0; 2];
                input.read_exact(&mut end).map_err(io_error)?;
                if &end != b"\r\n" {
                    return Err(Error::Http);
                }
            }
        }
        (None, false) => {
            input
                .take((max as u64).saturating_add(1))
                .read_to_end(&mut body)
                .map_err(io_error)?;
            if body.len() > max {
                return Err(Error::ResponseTooLarge);
            }
        }
    }
    Ok(body)
}

fn append_exact(
    input: &mut impl Read,
    body: &mut Vec<u8>,
    n: u64,
    max: usize,
) -> Result<(), Error> {
    if n > (max - body.len()) as u64 {
        return Err(Error::ResponseTooLarge);
    }
    if input.take(n).read_to_end(body).map_err(io_error)? as u64 != n {
        return Err(Error::Http);
    }
    Ok(())
}
