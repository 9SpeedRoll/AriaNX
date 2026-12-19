//! The pinned driver's small libnx ssl binding owns a process-global context.
use std::{
    ffi::{c_char, c_void, CString},
    io,
    net::TcpStream,
    os::fd::AsRawFd,
    ptr::NonNull,
    sync::atomic::{AtomicBool, Ordering},
};

extern "C" {
    fn tsnx_ssl_init(dates: i32) -> u32;
    fn tsnx_ssl_exit();
    fn tsnx_ssl_start(fd: i32, name: *const c_char, rc: *mut u32) -> *mut c_void;
    fn tsnx_ssl_handshake(c: *mut c_void) -> i32;
    fn tsnx_ssl_read(c: *mut c_void, data: *mut u8, len: usize) -> isize;
    fn tsnx_ssl_write(c: *mut c_void, data: *const u8, len: usize) -> isize;
    fn tsnx_ssl_free(c: *mut c_void);
}
static ACTIVE: AtomicBool = AtomicBool::new(false);
pub(super) struct Context;
impl Context {
    pub fn new() -> io::Result<Self> {
        if ACTIVE.swap(true, Ordering::AcqRel) {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        let ctx = Self;
        // SAFETY: exclusive context. Always check CA, DNS name and dates.
        if unsafe { tsnx_ssl_init(1) } != 0 {
            return Err(io::ErrorKind::ConnectionRefused.into());
        }
        Ok(ctx)
    }
}
impl Drop for Context {
    fn drop(&mut self) {
        // SAFETY: Network drops every connection before the context.
        unsafe { tsnx_ssl_exit() }
        ACTIVE.store(false, Ordering::Release);
    }
}
pub(super) struct Connection(NonNull<c_void>);
impl Connection {
    pub fn open(socket: &TcpStream, name: &str) -> io::Result<Self> {
        let name = CString::new(name)?;
        let mut rc = 0;
        // SAFETY: ssl duplicates the descriptor and copies the server name.
        NonNull::new(unsafe { tsnx_ssl_start(socket.as_raw_fd(), name.as_ptr(), &mut rc) })
            .map(Self)
            .ok_or(io::ErrorKind::ConnectionRefused.into())
    }
    pub fn handshake(&mut self) -> io::Result<bool> {
        // SAFETY: a live, uniquely owned connection.
        match unsafe { tsnx_ssl_handshake(self.0.as_ptr()) } {
            1 => Ok(true),
            0 => Ok(false),
            _ => Err(io::ErrorKind::ConnectionAborted.into()),
        }
    }
    pub fn read(&mut self, data: &mut [u8]) -> io::Result<usize> {
        // SAFETY: paired buffer and length are valid for the duration of the call.
        let n = unsafe { tsnx_ssl_read(self.0.as_ptr(), data.as_mut_ptr(), data.len()) };
        usize::try_from(n).map_err(|_| io::Error::last_os_error())
    }
    pub fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        // SAFETY: paired buffer and length are valid for the duration of the call.
        let n = unsafe { tsnx_ssl_write(self.0.as_ptr(), data.as_ptr(), data.len()) };
        usize::try_from(n).map_err(|_| io::Error::last_os_error())
    }
}
impl Drop for Connection {
    fn drop(&mut self) {
        // SAFETY: release exactly once before closing the associated socket.
        unsafe { tsnx_ssl_free(self.0.as_ptr()) }
    }
}
