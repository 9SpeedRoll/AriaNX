use crate::{
    xml::{field, response},
    Error, Route,
};
use alloc::{format, string::String};
use core::net::Ipv6Addr;

const RTSP_PORT: u16 = 48010;
const INVALID_URL: Error = Error::InvalidField("sessionUrl0");

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Session {
    /// Absent for hosts that rely on the stream engine to construct its URL.
    pub url: Option<String>,
    /// Zero instructs NetBird to derive the destination from its configured base port.
    pub remote_rtsp_port: u16,
}

fn rtsp_authority_port(authority: &str) -> Result<Option<u16>, Error> {
    let suffix = if let Some(rest) = authority.strip_prefix('[') {
        let (addr, suffix) = rest.split_once(']').ok_or(INVALID_URL)?;
        addr.parse::<Ipv6Addr>().map_err(|_| INVALID_URL)?;
        suffix
    } else {
        let end = authority.find(':').unwrap_or(authority.len());
        let (host, suffix) = authority.split_at(end);
        if host.is_empty()
            || !host
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-._".contains(&b))
        {
            return Err(INVALID_URL);
        }
        suffix
    };
    if suffix.is_empty() {
        return Ok(None);
    }
    let port = suffix.strip_prefix(':').ok_or(INVALID_URL)?;
    if !port.bytes().all(|b| b.is_ascii_digit()) {
        return Err(INVALID_URL);
    }
    port.parse::<u16>()
        .ok()
        .filter(|p| *p != 0)
        .map(Some)
        .ok_or(INVALID_URL)
}

/// Handles both launch and resume acknowledgements. Proxy routes must open
/// the returned remote port before initiating RTSP.
pub fn parse_launch(xml: &str, route: Route, http_port: u16) -> Result<Session, Error> {
    LaunchAck::parse(xml, true)?.session(route, http_port)
}

/// The host can start the app even when its RTSP metadata is unusable.
/// Keep acceptance separate from local endpoint setup and never log the URL.
pub struct LaunchAck(String);

impl LaunchAck {
    /// Legacy hosts reply with gamesession for either operation. Only a
    /// /resume request may accept the alternative resume acknowledgement.
    pub fn parse(xml: &str, allow_resume: bool) -> Result<Self, Error> {
        let doc = response(xml)?;
        let root = doc.root_element();
        let invalid = Error::InvalidField("gamesession");
        if root.attribute("status_code") != Some("200") {
            return Err(Error::InvalidField("status_code"));
        }
        let mut fields = root
            .children()
            .filter(|n| n.has_tag_name("gamesession") || n.has_tag_name("resume"));
        let ack = fields.next().ok_or_else(|| invalid.clone())?;
        if fields.next().is_some()
            || (!allow_resume && ack.has_tag_name("resume"))
            || ack.children().any(|n| n.is_element())
        {
            return Err(invalid);
        }
        let value = crate::xml::text(ack);
        let number = value.trim();
        if !number.bytes().all(|b| b.is_ascii_digit()) {
            return Err(invalid);
        }
        if number.parse::<u64>().map_err(|_| invalid)? == 0 {
            return Err(Error::Rejected("Host refused to start or resume the app"));
        }
        Ok(Self(field(root, "sessionUrl0")))
    }

    pub fn session(self, route: Route, http_port: u16) -> Result<Session, Error> {
        session(self.0, route, http_port)
    }
}

fn session(url: String, route: Route, http_port: u16) -> Result<Session, Error> {
    let default_port = match route {
        Route::NetBird => 0,
        _ if http_port != 0 => http_port
            .checked_add(RTSP_PORT - 47989)
            .unwrap_or(RTSP_PORT),
        _ => RTSP_PORT,
    };
    if url.is_empty() {
        return Ok(Session {
            url: None,
            remote_rtsp_port: default_port,
        });
    }
    let (scheme, rest) = url.split_once("://").ok_or(INVALID_URL)?;
    if !matches!(scheme, "rtsp" | "rtspenc" | "rtspru" | "rtspu")
        || url.chars().any(|ch| ch.is_control() || ch.is_whitespace())
    {
        return Err(INVALID_URL);
    }
    let (authority, tail) = rest.split_at(rest.find(['/', '?', '#']).unwrap_or(rest.len()));
    let advertised = rtsp_authority_port(authority)?;
    let remote_rtsp_port = advertised.unwrap_or(default_port);
    let url = match route {
        // common-c parses the final colon as a port, even inside a
        // bracketed IPv6 literal. Supply the effective port explicitly.
        Route::Direct if advertised.is_none() => {
            format!("{scheme}://{authority}:{remote_rtsp_port}{tail}")
        }
        Route::Direct => url,
        Route::Loopback => format!("{scheme}://127.0.0.1:{remote_rtsp_port}{tail}"),
        Route::NetBird => format!("{scheme}://127.0.0.1:{RTSP_PORT}{tail}"),
    };
    Ok(Session {
        url: Some(url),
        remote_rtsp_port,
    })
}
