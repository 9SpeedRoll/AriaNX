use std::fmt;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::str::FromStr;

pub const HTTP_PORT: u16 = 47989;

#[derive(Debug, Clone, Eq, PartialEq)]
pub struct Address {
    host: String,
    port: Option<u16>,
}

impl Address {
    pub fn host(&self) -> &str {
        &self.host
    }
    pub fn http_port(&self) -> u16 {
        self.port.unwrap_or(HTTP_PORT)
    }

    pub fn is_remote(&self) -> bool {
        match self.host.parse::<Ipv4Addr>() {
            Ok(ip) => !(ip.is_private() || ip.is_link_local() || ip.is_loopback()),
            Err(_) => true,
        }
    }

    pub fn authority(&self, port: u16) -> String {
        format!("{}:{port}", self.url_host())
    }

    fn url_host(&self) -> String {
        if self.host.contains(':') {
            format!("[{}]", self.host)
        } else {
            self.host.clone()
        }
    }
}

impl fmt::Display for Address {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.url_host())?;
        if let Some(port) = self.port {
            write!(f, ":{port}")?;
        }
        Ok(())
    }
}

impl FromStr for Address {
    type Err = &'static str;

    fn from_str(input: &str) -> Result<Self, Self::Err> {
        let input = input.trim();
        let (host, port) = if let Some(rest) = input.strip_prefix('[') {
            let (ip, tail) = rest.split_once(']').ok_or("missing IPv6 bracket")?;
            ip.parse::<Ipv6Addr>().map_err(|_| "invalid IPv6 address")?;
            (
                ip,
                if tail.is_empty() {
                    None
                } else {
                    Some(tail.strip_prefix(':').ok_or("unexpected IPv6 suffix")?)
                },
            )
        } else if input.parse::<Ipv6Addr>().is_ok() {
            (input, None)
        } else {
            let (name, port) = input
                .split_once(':')
                .map_or((input, None), |(h, p)| (h, Some(p)));
            // Only accept a host here. Paths, credentials and URI delimiters
            // must never be able to change the destination of a request.
            if name.is_empty()
                || name.len() > 254
                || !name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_'))
                || name
                    .trim_end_matches('.')
                    .split('.')
                    .any(|s| s.is_empty() || s.len() > 63)
                || name.ends_with("..")
                || (name.bytes().all(|b| b.is_ascii_digit() || b == b'.')
                    && name.parse::<Ipv4Addr>().is_err())
            {
                return Err("invalid hostname or IPv4 address");
            }
            (name, port)
        };
        let port = port
            .map(|s| {
                s.parse::<u16>()
                    .ok()
                    .filter(|&p| p != 0 && s.bytes().all(|b| b.is_ascii_digit()))
                    .ok_or("invalid port")
            })
            .transpose()?;
        Ok(Self {
            host: host.into(),
            port,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn classification_and_format() {
        for (s, remote) in [
            ("192.168.1.10:47989", false),
            ("10.0.0.1", false),
            ("172.16.0.1", false),
            ("172.32.0.1", true),
            ("169.254.0.1", false),
            ("127.0.0.1", false),
            ("stream.example.com:47989", true),
            ("pc.lan", true),
            ("[2001:db8::1]:47989", true),
            ("8.8.8.8:47989", true),
        ] {
            let addr: Address = s.parse().unwrap();
            assert_eq!(addr.is_remote(), remote);
            assert_eq!(addr.to_string(), s);
            assert_eq!(addr.http_port(), HTTP_PORT);
        }
        let addr: Address = " 2001:db8::1 ".parse().unwrap();
        assert_eq!(addr.authority(48001), "[2001:db8::1]:48001");
        assert_eq!("pc:50000".parse::<Address>().unwrap().http_port(), 50000);
    }

    #[test]
    fn invalid_targets_never_fall_back_to_default_port() {
        for s in [
            "",
            ":1",
            "pc:0",
            "pc:65536",
            "pc:+5",
            "[::1]x",
            "[::1",
            "PC:",
            "999.0.1.2",
            "https://pc",
            "other@pc",
            "pc/a",
            "pc#x",
            "pc?query",
            "pc\r\nX:foo",
        ] {
            assert!(s.parse::<Address>().is_err(), "{s}");
        }
    }
}
