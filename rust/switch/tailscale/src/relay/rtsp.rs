//! Each RTSP transaction opens one virtual TCP connection. The Moonlight
//! thread keeps ownership of framing, authentication and response limits.
use super::{NetError, Netstack, SockId, SocketAddr};
use std::{
    sync::{
        mpsc::{self, Receiver, SyncSender, TrySendError},
        Mutex,
    },
    time::{Duration, Instant},
};

static PORTS: Mutex<Vec<(u16, SyncSender<Request>)>> = Mutex::new(Vec::new());
struct Request {
    bytes: Vec<u8>,
    reply: SyncSender<Vec<u8>>,
    closed: Receiver<()>,
}
pub(super) struct Port {
    port: u16,
    incoming: Receiver<Request>,
    active: Option<Transaction>,
}
struct Transaction {
    id: SockId,
    request: Request,
    sent: usize,
    pending: Option<Vec<u8>>,
    since: Instant,
}

impl Port {
    pub(super) fn register(port: u16) -> Self {
        let (tx, incoming) = mpsc::sync_channel(1);
        PORTS.lock().unwrap().push((port, tx));
        Self {
            port,
            incoming,
            active: None,
        }
    }

    pub(super) fn stop(&mut self, net: &mut Netstack) {
        if let Some(t) = self.active.take() {
            net.abort(t.id);
        }
    }

    pub(super) fn pump(&mut self, net: &mut Netstack, remote: SocketAddr, buf: &mut [u8]) {
        if self.active.is_none() {
            let Ok(request) = self.incoming.try_recv() else {
                return;
            };
            if request
                .closed
                .try_recv()
                .is_err_and(|e| e == mpsc::TryRecvError::Disconnected)
            {
                return;
            }
            let Ok(id) = net.tcp_connect(remote) else {
                return;
            };
            self.active = Some(Transaction {
                id,
                request,
                sent: 0,
                pending: None,
                since: Instant::now(),
            });
        }
        let t = self.active.as_mut().unwrap();
        match t.drive(net, buf) {
            Ok(false) => return,
            Ok(true) => net.close(t.id),
            Err(()) => net.abort(t.id),
        }
        self.active = None;
    }
}

impl Drop for Port {
    fn drop(&mut self) {
        PORTS.lock().unwrap().retain(|(p, _)| *p != self.port);
    }
}

impl Transaction {
    fn drive(&mut self, net: &mut Netstack, buf: &mut [u8]) -> Result<bool, ()> {
        if matches!(
            self.request.closed.try_recv(),
            Err(mpsc::TryRecvError::Disconnected)
        ) {
            return Ok(self.sent == self.request.bytes.len());
        }
        if self.sent == 0 && self.since.elapsed() > Duration::from_secs(10) {
            return Err(());
        }
        if self.sent < self.request.bytes.len() {
            let ready = net.readiness(self.id);
            if !ready.writable {
                return if ready.hup { Err(()) } else { Ok(false) };
            }
            match net.send(self.id, &self.request.bytes[self.sent..]) {
                Ok(n) => self.sent += n,
                Err(NetError::WouldBlock) => return Ok(false),
                Err(_) => return Err(()),
            }
        }
        // Bounded work and backpressure. Never wait on the tunnel worker.
        for _ in 0..4 {
            let chunk = match self.pending.take() {
                Some(bytes) => bytes,
                None => match net.recv(self.id, buf) {
                    Ok(n) => buf[..n].to_vec(),
                    Err(NetError::WouldBlock) => break,
                    Err(_) => return Err(()),
                },
            };
            let eof = chunk.is_empty();
            match self.request.reply.try_send(chunk) {
                Ok(()) if eof => return Ok(true),
                Ok(()) => (),
                Err(TrySendError::Full(chunk)) => {
                    self.pending = Some(chunk);
                    break;
                }
                Err(TrySendError::Disconnected(_)) => return Ok(true),
            }
        }
        Ok(false)
    }
}

pub(super) struct Client {
    incoming: Receiver<Vec<u8>>,
    _life: SyncSender<()>,
    tail: Vec<u8>,
    offset: usize,
}

// A null result means no request was accepted. After acceptance, failures
// must never retry through the local socket and duplicate an RTSP command.
#[no_mangle]
pub(super) unsafe extern "C" fn tsnx_rtsp_start(
    port: u16,
    data: *const u8,
    len: usize,
) -> *mut Client {
    if data.is_null() || len == 0 || len > 1024 * 1024 {
        return std::ptr::null_mut();
    }
    let ports = PORTS.lock().unwrap();
    let Some((_, sender)) = ports.iter().find(|(p, _)| *p == port) else {
        return std::ptr::null_mut();
    };
    let (reply, incoming) = mpsc::sync_channel(4);
    let (life, closed) = mpsc::sync_channel(1);
    // SAFETY: single caller supplies a live serialized request for this call.
    let bytes = unsafe { std::slice::from_raw_parts(data, len) }.to_vec();
    if sender
        .try_send(Request {
            bytes,
            reply,
            closed,
        })
        .is_err()
    {
        return std::ptr::null_mut();
    }
    Box::into_raw(Box::new(Client {
        incoming,
        _life: life,
        tail: vec![],
        offset: 0,
    }))
}

#[no_mangle]
pub(super) unsafe extern "C" fn tsnx_rtsp_read(
    client: *mut Client,
    data: *mut u8,
    len: usize,
    ms: u32,
) -> i32 {
    if client.is_null() || data.is_null() || len == 0 || len > 1024 * 1024 {
        return -1;
    }
    // SAFETY: one RTSP thread owns the handle and writable output through return.
    let c = unsafe { &mut *client };
    if c.offset == c.tail.len() {
        match c.incoming.recv_timeout(Duration::from_millis(ms.into())) {
            Ok(chunk) => {
                c.tail = chunk;
                c.offset = 0;
            }
            Err(mpsc::RecvTimeoutError::Timeout) => return -2,
            Err(_) => return -1,
        }
    }
    let n = (c.tail.len() - c.offset).min(len);
    unsafe { std::ptr::copy_nonoverlapping(c.tail.as_ptr().add(c.offset), data, n) };
    c.offset += n;
    n as i32
}

#[no_mangle]
pub(super) unsafe extern "C" fn tsnx_rtsp_close(client: *mut Client) {
    // SAFETY: called once by the owner after its final read.
    if !client.is_null() {
        unsafe { drop(Box::from_raw(client)) };
    }
}
