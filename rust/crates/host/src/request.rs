use crate::{Error, ServerInfo, DEFAULT_HTTPS_PORT, MAX_RESPONSE_BYTES};
use alloc::{format, string::String};
use core::fmt::{self, Write};

const UNIQUE_ID: &str = "0123456789ABCDEF";
const CLIPBOARD_LIMIT: usize = 64 * 1024;

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum Route {
    Direct,
    /// WireGuard and Tailscale use the advertised port on loopback.
    Loopback,
    /// NetBird maps default local ports to advertised remote ports.
    NetBird,
}

impl Route {
    pub fn https_port(self, advertised: u16) -> u16 {
        if self == Self::NetBird || advertised == 0 {
            DEFAULT_HTTPS_PORT
        } else {
            advertised
        }
    }

    pub(crate) fn timeout(self, direct: u32, relay: u32) -> u32 {
        if self == Self::Direct {
            direct
        } else {
            relay
        }
    }
}

/// Transport must treat the query and body as sensitive. Never log either.
pub struct Request {
    pub https: bool,
    pub path: String,
    pub timeout_ms: u32,
    pub connect_timeout_ms: Option<u32>,
    pub max_response_bytes: usize,
    /// Some means POST with Content-Type text/plain; charset=utf-8, even if empty.
    pub body: Option<String>,
}

impl fmt::Debug for Request {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Request")
            .field("https", &self.https)
            .field("endpoint", &self.path.split('?').next())
            .finish_non_exhaustive()
    }
}

impl Request {
    pub(crate) fn new(endpoint: &str, https: bool, timeout_ms: u32) -> Self {
        Self {
            https,
            path: format!("/{endpoint}?uniqueid={UNIQUE_ID}"),
            timeout_ms,
            connect_timeout_ms: None,
            max_response_bytes: MAX_RESPONSE_BYTES,
            body: None,
        }
    }

    /// Override only the GameStream query prefix. Web and clipboard requests
    /// do not carry a GameStream identity, even when their body contains one.
    pub fn with_client_id(mut self, id: u64) -> Self {
        if let Some((path, query)) = self.path.split_once('?') {
            let first = query.split('&').next().unwrap_or_default();
            if first.strip_prefix("uniqueid=") == Some(UNIQUE_ID) {
                let end = path.len() + 1 + first.len();
                self.path
                    .replace_range(end - UNIQUE_ID.len()..end, &format!("{id:016X}"));
            }
        }
        self
    }

    pub fn server_info(https: bool, route: Route) -> Self {
        Self::new("serverinfo", https, route.timeout(1000, 20000))
    }

    pub fn app_list(route: Route) -> Self {
        Self::new("applist", true, route.timeout(5000, 20000))
    }

    pub fn cancel(route: Route) -> Self {
        Self::new("cancel", true, route.timeout(5000, 20000))
    }

    pub fn box_art(id: i32, route: Route) -> Self {
        let mut request = Self::new("appasset", true, route.timeout(5000, 10000));
        if route != Route::Direct {
            request.connect_timeout_ms = Some(5000);
        }
        write!(request.path, "&appid={id}&AssetType=2&AssetIdx=0").unwrap();
        request
    }

    pub fn unpair() -> Self {
        Self::new("unpair", false, 1000)
    }

    pub fn clipboard_get(server: &ServerInfo, route: Route) -> Result<Self, Error> {
        if !server.can_read_clipboard() {
            return Err(Error::Rejected("Clipboard read unavailable or denied"));
        }
        Ok(Self::clipboard(None, route))
    }

    pub fn clipboard_set(server: &ServerInfo, text: &str, route: Route) -> Result<Self, Error> {
        if !server.can_write_clipboard() {
            return Err(Error::Rejected("Clipboard upload unavailable or denied"));
        }
        if text.len() > CLIPBOARD_LIMIT {
            return Err(Error::Rejected("Clipboard text exceeds 64 KiB"));
        }
        Ok(Self::clipboard(Some(text.into()), route))
    }

    fn clipboard(body: Option<String>, route: Route) -> Self {
        Self {
            https: true,
            path: "/actions/clipboard?type=text".into(),
            timeout_ms: route.timeout(5000, 20000),
            connect_timeout_ms: None,
            max_response_bytes: if body.is_some() {
                4096
            } else {
                CLIPBOARD_LIMIT
            },
            body,
        }
    }
}

pub(crate) fn append_hex(path: &mut String, bytes: &[u8]) {
    for b in bytes {
        write!(path, "{b:02X}").unwrap();
    }
}
