use super::{redact, timestamp, Provider, Record, MESSAGE_BYTES};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, ErrorKind, Read, Seek, SeekFrom, Write},
    path::{Component, Path, PathBuf},
};

const MAX_LOG_BYTES: u64 = 1024 * 1024;
pub(super) const STREAM: &str = "stream_diag.log";
pub(super) const VPN: &str = "vpn.log";

pub(super) fn root(path: &Path) -> io::Result<PathBuf> {
    if path.as_os_str().is_empty() || path.components().any(|c| c == Component::ParentDir) {
        return Err(ErrorKind::InvalidInput.into());
    }
    #[cfg(not(target_os = "horizon"))]
    let path = std::path::absolute(path)?;
    #[cfg(target_os = "horizon")]
    if !path.starts_with("sdmc:/switch") {
        return Err(ErrorKind::InvalidInput.into());
    }
    Ok(path.to_path_buf())
}

fn metadata(path: &Path) -> io::Result<Option<fs::Metadata>> {
    let meta = match fs::symlink_metadata(path) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        result => result?,
    };
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return Err(ErrorKind::InvalidInput.into());
        }
    }
    if meta.is_symlink() {
        return Err(ErrorKind::InvalidInput.into());
    }
    Ok(Some(meta))
}

pub(super) fn check_directory(root: &Path) -> io::Result<()> {
    let mut current = PathBuf::new();
    for part in root.components() {
        current.push(part);
        if let Component::Normal(_) = part {
            #[cfg(target_os = "horizon")]
            if current == Path::new("sdmc:") {
                continue;
            }
            if metadata(&current)?.is_some_and(|m| !m.is_dir()) {
                return Err(ErrorKind::NotADirectory.into());
            }
        }
    }
    Ok(())
}

pub(super) fn file_size(path: &Path) -> io::Result<Option<u64>> {
    match metadata(path)? {
        None => Ok(None),
        Some(meta) if meta.is_file() => Ok(Some(meta.len())),
        _ => Err(ErrorKind::InvalidInput.into()),
    }
}

fn remove(path: &Path) -> io::Result<()> {
    if file_size(path)?.is_some() {
        fs::remove_file(path)?;
    }
    Ok(())
}

pub(super) fn append<'a>(
    root: &Path,
    records: impl IntoIterator<Item = &'a Record>,
) -> io::Result<()> {
    let (mut stream, mut vpn) = (String::new(), String::new());
    for record in records {
        let text = match record.provider {
            Provider::Stream => &mut stream,
            _ => &mut vpn,
        };
        *text += &format!(
            "[{}] [{}] [{}] {}\n",
            timestamp(record.at),
            record.severity.label(),
            record.provider.label(),
            redact::sanitize(&record.message, MESSAGE_BYTES)
        );
    }
    let mut result = Ok(());
    for (name, text) in [(STREAM, stream), (VPN, vpn)] {
        if !text.is_empty() {
            result = result.and(append_text(root, name, &text));
        }
    }
    result
}

fn append_text(root: &Path, name: &str, text: &str) -> io::Result<()> {
    check_directory(root)?;
    fs::create_dir_all(root)?;
    let path = root.join(name);
    if file_size(&path)?.unwrap_or_default() + text.len() as u64 > MAX_LOG_BYTES {
        let backup = root.join(format!("{name}.1"));
        if file_size(&path)?.is_some() {
            remove(&backup)?;
            fs::rename(&path, backup)?;
        }
    }
    OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?
        .write_all(text.as_bytes())
}

pub(super) fn clear(root: &Path) -> io::Result<()> {
    check_directory(root)?;
    let mut result = Ok(());
    for name in [STREAM, VPN] {
        result = result.and(remove(&root.join(name)));
        result = result.and(remove(&root.join(format!("{name}.1"))));
    }
    result
}

pub(super) fn tail(root: &Path, name: &str, limit: usize) -> io::Result<String> {
    let path = root.join(name);
    let Some(len) = file_size(&path)? else {
        return Ok("(file not found)".into());
    };
    if len == 0 {
        return Ok("(empty)".into());
    }
    let mut file = File::open(path)?;
    let start = len.saturating_sub(limit as u64);
    file.seek(SeekFrom::Start(start))?;
    let mut bytes = Vec::new();
    file.take(limit as u64).read_to_end(&mut bytes)?;
    // A partial field might lack its sensitive key name. Drop the entire
    // first line when truncated, even if it occupies the whole tail.
    let slice = if start == 0 {
        &bytes[..]
    } else if let Some(end) = bytes.iter().position(|&b| b == b'\n') {
        &bytes[end + 1..]
    } else {
        return Ok("(truncated)".into());
    };
    Ok(redact::sanitize(&String::from_utf8_lossy(slice), limit))
}
