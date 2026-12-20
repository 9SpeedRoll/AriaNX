//! Local configuration only. No authentication, key decoding, or network I/O.
mod netbird;
mod preview;
mod wireguard;
pub use netbird::*;
pub use preview::*;
pub use wireguard::*;

use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

/// Owned UTF-8 secret buffer. No implicit formatting or cloning. Clearing this
/// allocation is best effort and does not wipe caller buffers or parser copies.
pub struct Secret(Vec<u8>);

impl Secret {
    pub fn new(value: String) -> Self {
        Self(value.into_bytes())
    }
    pub fn expose(&self) -> &str {
        std::str::from_utf8(&self.0).unwrap()
    }

    pub fn read(path: &Path) -> io::Result<Self> {
        std::fs::read_to_string(path).map(Self::new)
    }
}

impl Drop for Secret {
    fn drop(&mut self) {
        self.0.fill(0);
        std::hint::black_box(&self.0);
    }
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum AuthKeyError {
    Missing,
    Unreadable,
    Size,
    Invalid,
    NoKey,
}

pub fn auth_key_paths(dir: &Path, configured: &Path) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if !configured.as_os_str().is_empty() {
        paths.push(configured.to_owned());
    }
    for name in [
        "tailscale/auth.key",
        "tailscale/auth-key.txt",
        "tailscale/tailscale.key",
        "tailscale/tailscale.key.txt",
        "tailscale.key",
        "tailscale.key.txt",
        "tailscale.txt",
    ] {
        let path = dir.join(name);
        if !paths.contains(&path) {
            paths.push(path)
        }
    }
    paths
}

pub fn parse_auth_key(text: &str) -> Result<&str, AuthKeyError> {
    if text.is_empty() || text.len() > 4096 {
        return Err(AuthKeyError::Size);
    }
    let trim = [' ', '\t', '\r', '\n', '"', '\''];
    for line in text.lines() {
        let line = line.trim_matches(trim);
        if line.is_empty() || line.starts_with(['#', ';']) {
            continue;
        }
        let key = if let Some((name, value)) = line.split_once(['=', ':']) {
            if !matches!(
                name.trim_matches(trim).to_ascii_lowercase().as_str(),
                "authkey" | "auth_key" | "key"
            ) {
                continue;
            }
            value.trim_matches(trim)
        } else {
            line
        };
        if !(16..=1024).contains(&key.len()) || !key.bytes().all(|b| b.is_ascii_graphic()) {
            return Err(AuthKeyError::Invalid);
        }
        return Ok(key);
    }
    Err(AuthKeyError::NoKey)
}

fn read_auth_key(path: &Path) -> Result<Secret, AuthKeyError> {
    let mut text = String::new();
    File::open(path)
        .and_then(|file| file.take(4097).read_to_string(&mut text))
        .map_err(|_| AuthKeyError::Unreadable)?;
    let input = Secret::new(text);
    parse_auth_key(input.expose()).map(|k| Secret::new(k.to_owned()))
}

pub fn load_auth_key(dir: &Path, configured: &Path) -> Result<(PathBuf, Secret), AuthKeyError> {
    let mut first_error = None;
    for path in auth_key_paths(dir, configured) {
        if !path.is_file() {
            continue;
        }
        match read_auth_key(&path) {
            Ok(key) => return Ok((path, key)),
            Err(err) => {
                first_error.get_or_insert(err);
            }
        }
    }
    Err(first_error.unwrap_or(AuthKeyError::Missing))
}
