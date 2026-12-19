use super::Secret;
use serde_json::Value;
use std::{
    fs::File,
    io::{ErrorKind, Read},
    path::Path,
};

pub const DISPLAY_LIMIT: usize = 64 * 1024;
const MASK: &str = "[REDACTED]";

fn sensitive(key: &str) -> bool {
    let key = key
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .collect::<String>()
        .to_ascii_lowercase();
    key == "key"
        || ["password", "passwd", "token", "secret"]
            .iter()
            .any(|s| key.contains(s))
        || [
            "privatekey",
            "presharedkey",
            "setupkey",
            "authkey",
            "apikey",
            "apiaccesskey",
        ]
        .iter()
        .any(|s| key.ends_with(s))
}

fn redact_json(value: &mut Value) {
    match value {
        Value::Object(obj) => {
            for (k, v) in obj {
                if sensitive(k) {
                    *v = Value::from(MASK)
                } else {
                    redact_json(v)
                }
            }
        }
        Value::Array(array) => {
            for v in array {
                redact_json(v)
            }
        }
        _ => {}
    }
}

fn json_preview(input: &str) -> Option<String> {
    let mut value: Value = serde_json::from_str(input).ok()?;
    redact_json(&mut value);
    if input.trim().contains('\n') {
        serde_json::to_string_pretty(&value).ok()
    } else {
        Some(value.to_string())
    }
}

fn section_header(line: &str) -> bool {
    line.strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .is_some_and(|name| {
            !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        })
}

/// Reformat JSON after recursive redaction. Suppress incomplete JSON rather
/// than displaying an unparsed prefix of a credential.
pub fn redact(text: &str) -> String {
    let text = text.trim_start_matches('\u{feff}');
    if text.trim_start().starts_with(['{', '[']) {
        if let Some(json) = json_preview(text) {
            return json;
        }
    }
    let mut out = String::new();
    for line in text.split_inclusive('\n') {
        let body = line.trim_end();
        let trimmed = body.trim_start();
        if trimmed.starts_with(['{', '[']) && !section_header(trimmed) {
            let Some(json) = json_preview(trimmed) else {
                return MASK.to_owned();
            };
            out.push_str(&json);
        } else if trimmed.is_empty() || trimmed.starts_with(['#', ';']) || section_header(trimmed) {
            out.push_str(body);
        } else if let Some((key, value)) = body.split_once(['=', ':']) {
            if sensitive(key) {
                let value = value.trim_start();
                out.push_str(&body[..body.len() - value.len()]);
                out.push_str(MASK);
                if !value.starts_with(['"', '\'']) {
                    if let Some(pos) = value.find(" #").into_iter().chain(value.find(" ;")).min() {
                        let comment = &value[pos..];
                        if !comment.contains(['=', ':']) {
                            out.push_str(comment);
                        }
                    }
                }
            } else if ambiguous_value(key.trim(), value.trim()) {
                out.push_str(MASK);
            } else {
                out.push_str(body);
            }
        } else {
            // A Tailscale auth file may contain just a bare key.
            out.push_str(MASK);
        }
        out.push_str(&line[body.len()..]);
    }
    out
}

// Keep normal public key padding, endpoints and IP lists readable. Suppress
// lines with additional assignment delimiters rather than guessing quoting.
fn ambiguous_value(key: &str, value: &str) -> bool {
    if value.trim_end_matches('=').contains('=') {
        return true;
    }
    if !value.contains(':') || super::wireguard::valid_ip_list(value) {
        return false;
    }
    !(key.eq_ignore_ascii_case("endpoint")
        && crate::ports::parse_host(value).is_some_and(|(_, port)| port.is_some()))
}

#[derive(Debug, PartialEq, Eq)]
pub enum PreviewError {
    Missing,
    Unreadable,
    Empty,
}

#[derive(Debug)]
pub struct Preview {
    pub text: String,
    pub truncated: bool,
}

pub fn load_preview(path: &Path, limit: usize) -> Result<Preview, PreviewError> {
    if path.as_os_str().is_empty() {
        return Err(PreviewError::Missing);
    }
    let file = File::open(path).map_err(|e| {
        if e.kind() == ErrorKind::NotFound {
            PreviewError::Missing
        } else {
            PreviewError::Unreadable
        }
    })?;
    let mut buf = Vec::new();
    file.take((limit as u64).saturating_add(1))
        .read_to_end(&mut buf)
        .map_err(|_| PreviewError::Unreadable)?;
    let truncated = buf.len() > limit;
    if buf.iter().all(u8::is_ascii_whitespace) {
        return Err(PreviewError::Empty);
    }
    let text = Secret::new(String::from_utf8_lossy(&buf[..buf.len().min(limit)]).into_owned());
    buf.fill(0);
    Ok(Preview {
        text: redact(text.expose()),
        truncated,
    })
}
