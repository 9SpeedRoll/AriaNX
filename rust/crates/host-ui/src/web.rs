//! Web configuration endpoint and batched dark-module spans. Draw a white
//! square of side `size()` first, then all runs in a single path/fill.
use artemis_host::HostKind;
use qrcodegen::{QrCode, QrCodeEcc};
use std::ffi::{CStr, CString};
use std::net::Ipv6Addr;

/// Match HostIdentityProbe.cpp. GameStream port overrides do not select the
/// web service port. Reject URLs, credentials and control characters.
pub fn console_url(address: &str, kind: HostKind) -> Option<String> {
    let port = |s: &str| {
        !s.is_empty()
            && s.bytes().all(|b| b.is_ascii_digit())
            && s.parse::<u16>().is_ok_and(|n| n != 0)
    };
    let host = if let Some(rest) = address.strip_prefix('[') {
        let (ip, suffix) = rest.split_once(']')?;
        if !suffix.is_empty() && !port(suffix.strip_prefix(':')?) {
            return None;
        }
        // Validate without reformatting the active host spelling in the QR payload.
        ip.parse::<Ipv6Addr>().ok()?;
        format!("[{ip}]")
    } else if address.parse::<Ipv6Addr>().is_ok() {
        format!("[{address}]")
    } else {
        let name = match address.split_once(':') {
            Some((h, p)) if port(p) => h,
            Some(_) => return None,
            None => address,
        };
        if name.len() > 254
            || name.is_empty()
            || name
                .strip_suffix('.')
                .unwrap_or(name)
                .split('.')
                .any(|label| {
                    label.is_empty()
                        || label.len() > 63
                        || !label
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
                })
        {
            return None;
        }
        name.into()
    };
    Some(format!("https://{host}:{}/", kind.web_console_port()))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Run {
    pub x: usize,
    pub y: usize,
    pub width: usize,
}

pub struct WebConfig {
    pub url: String,
    size: usize,
    runs: Vec<Run>,
}

impl WebConfig {
    /// The applet borrows the URL only during this call. Keep the QR page
    /// alive on failure so the user can still scan it or retry.
    pub fn open(url: &str, applet: impl FnOnce(&CStr) -> bool) -> Result<(), &'static str> {
        let address = CString::new(url).map_err(|_| "Invalid web configuration address.")?;
        if applet(&address) {
            Ok(())
        } else {
            Err("Browser unavailable. Scan the QR code on another device.")
        }
    }

    pub(crate) fn new(url: String) -> Self {
        let mut runs = Vec::new();
        let mut size = 0;
        if let Ok(code) = QrCode::encode_text(&url, QrCodeEcc::Medium) {
            // ISO quiet zone of four white modules per side.
            size = code.size() as usize + 8;
            for y in 0..code.size() {
                let mut x = 0;
                while x < code.size() {
                    if !code.get_module(x, y) {
                        x += 1;
                        continue;
                    }
                    let start = x;
                    while x < code.size() && code.get_module(x, y) {
                        x += 1;
                    }
                    runs.push(Run {
                        x: start as usize + 4,
                        y: y as usize + 4,
                        width: (x - start) as usize,
                    });
                }
            }
        }
        Self { url, size, runs }
    }
    pub fn size(&self) -> usize {
        self.size
    }
    pub fn runs(&self) -> &[Run] {
        &self.runs
    }

    pub(crate) fn render(&self, ansi: bool) -> String {
        let mut text = "Host web configuration    B Back\n".to_string();
        for chunk in self.url.as_bytes().chunks(76) {
            // console_url emits ASCII only.
            text.push_str(&String::from_utf8_lossy(chunk));
            text.push('\n');
        }
        // libnx PrintConsole has 80x45 square cells. Larger codes can be
        // drawn in a framebuffer with runs(); keep the entire URL onscreen.
        if self.size == 0 || self.size > 41 {
            text.push_str("QR exceeds console size. Open the URL shown above.\n");
            return text;
        }
        let mut runs = self.runs.iter().peekable();
        for y in 0..self.size {
            if ansi {
                text.push_str("\x1b[47m");
            }
            let mut x = 0;
            while let Some(&run) = runs.peek().filter(|r| r.y == y) {
                text.push_str(&" ".repeat(run.x - x));
                if ansi {
                    text.push_str("\x1b[40m");
                    text.push_str(&" ".repeat(run.width));
                    text.push_str("\x1b[47m");
                } else {
                    text.push_str(&"#".repeat(run.width));
                }
                x = run.x + run.width;
                runs.next();
            }
            text.push_str(&" ".repeat(self.size - x));
            if ansi {
                text.push_str("\x1b[0m");
            }
            text.push('\n');
        }
        text
    }
}
