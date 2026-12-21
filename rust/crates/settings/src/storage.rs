use serde_json::Value;
use std::fs;
use std::io::{self, Read};
use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

mod replace;
pub(crate) mod transaction;

// Do not let another application worker recover an in-progress fallback.
static STORE: std::sync::Mutex<()> = std::sync::Mutex::new(());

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

/// Open the committed version, including a backup stranded by an interrupted
/// libnx rename. A read never promotes pending data or modifies the source.
pub fn open_saved(path: &Path) -> io::Result<Option<fs::File>> {
    let _guard = STORE
        .lock()
        .map_err(|_| io::Error::other("storage lock poisoned"))?;
    replace::readable(path)?.map(fs::File::open).transpose()
}

pub(crate) fn read(path: &Path) -> io::Result<Option<Value>> {
    let Some(file) = open_saved(path)? else {
        return Ok(None);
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
    replace_file(path, &bytes)
}

/// Sync before publishing. Readers must use `open_saved` to see the last
/// committed file after a power loss between the two FAT renames.
pub fn replace_file(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let _guard = STORE
        .lock()
        .map_err(|_| io::Error::other("storage lock poisoned"))?;
    replace::install(path, bytes, |from, to| fs::rename(from, to))
}
