use crate::{hosts::mac_key, Host, HostLibrary};
use artemis_host::App;

pub const DEEP_LINK_SCHEME: &str = "moonlightswitch";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchRequest {
    pub mac: String,
    pub ip: String,
    pub app_id: i32,
    pub app_name: String,
}

#[derive(Default)]
struct Fields {
    mac: String,
    ip: String,
    app_id: String,
    app_name: String,
}
impl Fields {
    fn set(&mut self, key: &str, value: String) {
        match key.replace(['-', '_'], "").to_ascii_lowercase().as_str() {
            "host" | "mac" => self.mac = value,
            "ip" | "address" => self.ip = value,
            "appid" => self.app_id = value,
            "appname" | "name" => self.app_name = value,
            _ => {}
        }
    }
    fn arg(&mut self, token: &str) {
        if let Some((key, value)) = token.strip_prefix("--").and_then(|s| s.split_once('=')) {
            self.set(key, value.into());
        }
    }
    fn finish(self) -> Option<LaunchRequest> {
        if (self.ip.is_empty() && mac_key(&self.mac).is_none())
            || self.app_id.starts_with('+')
            || [&self.ip, &self.mac, &self.app_name]
                .iter()
                .any(|s| s.chars().any(char::is_control))
        {
            return None;
        }
        Some(LaunchRequest {
            mac: self.mac,
            ip: self.ip,
            app_id: self.app_id.parse().ok()?,
            app_name: self.app_name.replace("&#160;", " "),
        })
    }
}

fn decode(s: &str, plus_as_space: bool) -> Option<String> {
    let mut src = s.bytes();
    let mut out = Vec::with_capacity(s.len());
    while let Some(b) = src.next() {
        out.push(match b {
            b'%' => {
                let hi = char::from(src.next()?).to_digit(16)?;
                let lo = char::from(src.next()?).to_digit(16)?;
                (hi * 16 + lo) as u8
            }
            b'+' if plus_as_space => b' ',
            _ => b,
        });
    }
    String::from_utf8(out).ok()
}

// Legacy iOS shortcuts can contain a URL-encoded argv string, including
// quoted titles. These arguments are parsed in memory, never by a shell.
fn payload(raw: &str, fields: &mut Fields) -> Option<()> {
    let mut quote = None;
    let mut token = String::new();
    for ch in decode(raw, true)?.replace('&', " ").chars() {
        if let Some(q) = quote {
            if q == ch {
                quote = None;
            } else {
                token.push(ch);
            }
        } else if matches!(ch, '\'' | '"') {
            quote = Some(ch);
        } else if ch.is_ascii_whitespace() {
            fields.arg(&token);
            token.clear();
        } else {
            token.push(ch);
        }
    }
    if quote.is_some() {
        return None;
    }
    fields.arg(&token);
    Some(())
}

impl LaunchRequest {
    /// Includes argv[0] (the executable name).
    pub fn from_args(argv: &[&str]) -> Option<Self> {
        let mut fields = Fields::default();
        for arg in argv.iter().skip(1) {
            fields.arg(arg);
        }
        fields.finish()
    }
    pub fn from_url(url: &str) -> Option<Self> {
        let (scheme, rest) = url.split_once(':')?;
        if !scheme.eq_ignore_ascii_case(DEEP_LINK_SCHEME) {
            return None;
        }
        let rest = rest.split('#').next()?;
        let (path, query) = rest.split_once('?').unwrap_or((rest, ""));
        let mut fields = Fields::default();
        for pair in query.split(['&', ';']).filter(|p| !p.is_empty()) {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            fields.set(&decode(key, true)?, decode(value, true)?);
        }
        if let Some(authority) = path.strip_prefix("//") {
            let host = decode(authority.split('/').next()?, false)?;
            if !host.is_empty() && host != "launch" && fields.mac.is_empty() && fields.ip.is_empty()
            {
                fields.ip = host;
            }
        }
        if fields.mac.is_empty() && fields.ip.is_empty() && fields.app_id.is_empty() {
            payload(path.strip_prefix("//").unwrap_or(path), &mut fields)?;
        }
        fields.finish()
    }
    /// Resolve only against saved hosts. Missing MACs must never select the
    /// first address-only tunnel host by accident.
    pub fn resolve<'a>(&self, library: &'a HostLibrary) -> Option<&'a Host> {
        if let Some(mac) = mac_key(&self.mac) {
            if let Some(host) = library
                .list()
                .iter()
                .find(|h| mac_key(&h.mac).as_ref() == Some(&mac))
            {
                return Some(host);
            }
        }
        if self.ip.is_empty() {
            return None;
        }
        library
            .list()
            .iter()
            .find(|h| h.connection_addresses().contains(&self.ip.as_str()))
    }
}

pub fn forwarder_args(host: &Host, app: &App) -> Option<String> {
    let (key, target) = if mac_key(&host.mac).is_some() {
        ("host", host.mac.as_str())
    } else {
        ("ip", host.preferred_address())
    };
    if target.is_empty()
        || target.chars().any(|c| c.is_whitespace() || c.is_control())
        || app.name.chars().any(char::is_control)
    {
        return None;
    }
    let name = app.name.replace(' ', "&#160;");
    Some(format!(
        "--{key}={target} --appid={} --appname={name}",
        app.id
    ))
}
