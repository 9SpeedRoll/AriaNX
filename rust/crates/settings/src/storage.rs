use serde_json::Value;
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

pub(crate) fn id() -> String {
    static SEQ: AtomicU32 = AtomicU32::new(0);
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    format!("p-{now}-{:08x}", SEQ.fetch_add(1, Ordering::Relaxed))
}

/// Individual JSON documents on the SD card, including external profile imports.
pub const MAX_SETTINGS_BYTES: usize = 4 * 1024 * 1024;

fn too_large() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "settings document exceeds 4 MiB",
    )
}

pub(crate) fn read(path: &Path) -> io::Result<Option<Value>> {
    let file = match fs::File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let mut bytes = Vec::new();
    // Limit the underlying reader in case the file grows after opening.
    file.take((MAX_SETTINGS_BYTES + 1) as u64)
        .read_to_end(&mut bytes)?;
    if bytes.len() > MAX_SETTINGS_BYTES {
        return Err(too_large());
    }
    let v: Value = serde_json::from_slice(&bytes)?;
    if !v.is_object() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "expected a JSON object",
        ));
    }
    Ok(Some(v))
}

// Keep the last good file intact on a full card or interrupted write.
pub(crate) fn write(path: &Path, value: &Value) -> io::Result<()> {
    let bytes = serde_json::to_vec_pretty(value)?;
    if bytes.len() > MAX_SETTINGS_BYTES {
        return Err(too_large());
    }
    let tmp = path.with_file_name(format!("{}.tmp", id()));
    let mut options = OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut f = options.open(&tmp)?;
    let result = (move || {
        f.write_all(&bytes)?;
        f.sync_all()
    })()
    .and_then(|()| fs::rename(&tmp, path));
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}
