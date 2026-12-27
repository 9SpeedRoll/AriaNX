//! Opt-in diagnostic records. See the crate README for worker and UI integration.
#![forbid(unsafe_code)]

mod files;
#[cfg(feature = "upload")]
mod publisher;
#[cfg(feature = "upload")]
pub use publisher::Publisher;
mod redact;
mod upload;

pub use upload::{Issue, Preview, Request, Response, UploadDecision, UploadError};

use chrono::{DateTime, Utc};
use std::{
    collections::VecDeque,
    io,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU32, Ordering},
        Arc, Mutex,
    },
    time::SystemTime,
};

// Holds more than one batch interval of stream records, at most 256 KiB.
const CAPACITY: usize = 256;
const MESSAGE_BYTES: usize = 1024;

#[derive(Clone, Copy)]
pub enum Provider {
    Stream,
    Remote,
    WireGuard,
    NetBird,
    Tailscale,
    TailscaleControl,
}

impl Provider {
    fn label(self) -> &'static str {
        match self {
            Self::Stream => "Stream",
            Self::Remote => "Remote",
            Self::WireGuard => "WireGuard",
            Self::NetBird => "NetBird",
            Self::Tailscale => "TS",
            Self::TailscaleControl => "TS-CTRL",
        }
    }
}

#[derive(Clone, Copy)]
pub enum Severity {
    Info,
    Warning,
    Error,
}

impl Severity {
    fn label(self) -> &'static str {
        match self {
            Self::Info => "INFO",
            Self::Warning => "WARN",
            Self::Error => "ERROR",
        }
    }
}

fn timestamp(at: SystemTime) -> String {
    DateTime::<Utc>::from(at)
        .format("%Y-%m-%d %H:%M:%S")
        .to_string()
}

struct Record {
    at: SystemTime,
    provider: Provider,
    severity: Severity,
    message: String,
}

#[derive(Default)]
struct Queue {
    recording: bool,
    active: bool,
    records: VecDeque<Record>,
}

/// Share one instance per trusted application directory, e.g. via Arc.
pub struct Diagnostics {
    root: PathBuf,
    queue: Mutex<Queue>,
    skipped: AtomicU32,
    // Serializes file access. Clearing replaces the token to revoke outstanding previews.
    files: Mutex<Arc<()>>,
}

impl Diagnostics {
    /// Starts disabled. No files are created until the worker drains a record.
    pub fn new(root: impl AsRef<Path>) -> io::Result<Self> {
        Ok(Self {
            root: files::root(root.as_ref())?,
            queue: Mutex::new(Queue::default()),
            skipped: AtomicU32::new(0),
            files: Mutex::new(Arc::new(())),
        })
    }

    /// Disabling discards pending records. A write already in progress can finish.
    pub fn set_recording(&self, enabled: bool) {
        let mut queue = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        queue.recording = enabled;
        if !enabled {
            queue.records.clear();
        }
    }

    /// Returns true only when the caller must schedule a drain. Never waits
    /// for another producer or the file worker. No file I/O on this path.
    #[must_use]
    pub fn submit(&self, provider: Provider, severity: Severity, message: &str) -> bool {
        let Ok(mut queue) = self.queue.try_lock() else {
            self.skipped.fetch_add(1, Ordering::Relaxed);
            return false;
        };
        if !queue.recording {
            return false;
        }
        if queue.records.len() == CAPACITY {
            self.skipped.fetch_add(1, Ordering::Relaxed);
            return false;
        }
        // Redact on the worker, before anything reaches a file.
        queue.records.push_back(Record {
            at: SystemTime::now(),
            provider,
            severity,
            message: redact::limit(message, MESSAGE_BYTES).to_owned(),
        });
        !std::mem::replace(&mut queue.active, true)
    }

    /// A delayed worker should drain now to avoid losing records.
    pub fn crowded(&self) -> bool {
        self.queue
            .try_lock()
            .is_ok_and(|queue| queue.records.len() >= CAPACITY / 2)
    }

    pub fn take_skipped(&self) -> u32 {
        self.skipped.swap(0, Ordering::Relaxed)
    }

    /// Run on a worker. Writes everything pending with one append per log.
    /// Keep draining after a failed append so the worker always relinquishes
    /// ownership and the other log can still progress.
    pub fn drain(&self) -> io::Result<()> {
        let mut result = Ok(());
        loop {
            // Let clear and preview run between batches even on a busy stream.
            let _files = self
                .files
                .lock()
                .map_err(|_| io::Error::other("log lock poisoned"))?;
            let records = {
                let mut queue = self.queue.lock().unwrap_or_else(|e| e.into_inner());
                if queue.records.is_empty() {
                    queue.active = false;
                    return result;
                }
                std::mem::take(&mut queue.records)
            };
            result = result.and(files::append(&self.root, &records));
        }
    }

    /// Call only after the user confirms Clear Diagnostic Logs. Does not
    /// change the recording preference. Future records can create new logs.
    pub fn clear_confirmed(&self) -> io::Result<()> {
        let mut token = self
            .files
            .lock()
            .map_err(|_| io::Error::other("log lock poisoned"))?;
        *token = Arc::new(());
        self.queue
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .records
            .clear();
        self.take_skipped();
        files::clear(&self.root)
    }
}
