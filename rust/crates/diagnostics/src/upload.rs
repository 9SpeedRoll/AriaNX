//! Request construction only. No HTTP client, authentication or automatic retry.
use super::{files, timestamp, Diagnostics};
use serde_json::{json, Value};
use std::{
    fmt, io,
    sync::{Arc, Weak},
    time::Duration,
};

pub(super) const DESTINATION: &str = "https://api.github.com/repos/9SpeedRoll/AriaNX/issues";
pub(super) const RESPONSE_LIMIT: usize = 256 * 1024;

pub struct Preview {
    #[cfg(feature = "upload")]
    pub(super) credential_root: Option<std::path::PathBuf>,
    title: String,
    body: String,
    valid: Weak<()>,
}

impl Diagnostics {
    /// Snapshot current files only. Call on a worker after draining pending records.
    pub fn preview(&self, app_version: &str) -> io::Result<Preview> {
        if app_version.is_empty()
            || app_version.len() > 64
            || !app_version
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b".-+_".contains(&b))
        {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let token = self
            .files
            .lock()
            .map_err(|_| io::Error::other("log lock poisoned"))?;
        files::check_directory(&self.root)?;
        const STREAM_LIMIT: usize = 36_000;
        const VPN_LIMIT: usize = 20_000;
        let stream = files::tail(&self.root, files::STREAM, STREAM_LIMIT)?;
        let vpn = files::tail(&self.root, files::VPN, VPN_LIMIT)?;
        // Both the graphical viewer and the plain libnx console must display
        // every character exactly as sent, including invisible Unicode.
        #[cfg(feature = "upload")]
        let credential_root = super::publisher::configured(&self.root).then(|| self.root.clone());
        #[cfg(feature = "upload")]
        let (stream, vpn) = if credential_root.is_some() {
            (
                super::publisher::printable(&stream, STREAM_LIMIT),
                super::publisher::printable(&vpn, VPN_LIMIT),
            )
        } else {
            (stream, vpn)
        };
        let body = format!(
            "## stream_diag.log (tail)\n```text\n{stream}\n```\n\n## vpn.log (tail)\n```text\n{vpn}\n```\n"
        );
        Ok(Preview {
            #[cfg(feature = "upload")]
            credential_root,
            title: format!(
                "Switch logs v{app_version} ({})",
                timestamp(std::time::SystemTime::now())
            ),
            body,
            valid: Arc::downgrade(&token),
        })
    }
}

pub enum UploadDecision {
    Cancel,
    ConfirmUpload,
}

pub struct Request {
    pub method: &'static str,
    pub url: &'static str,
    pub headers: [(&'static str, &'static str); 3],
    pub json: String,
    pub connect_timeout: Duration,
    pub timeout: Duration,
}

pub struct Response {
    pub status: u16,
    pub body: Vec<u8>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Issue {
    pub number: u64,
    pub url: String,
}

#[derive(Debug, PartialEq, Eq)]
pub enum UploadError {
    Expired,
    Transport,
    Status(u16),
    InvalidResponse,
}

impl fmt::Display for UploadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Expired => f.write_str("Log preview expired"),
            Self::Transport => f.write_str("Log upload failed"),
            Self::Status(code) => write!(f, "Log upload returned HTTP {code}"),
            Self::InvalidResponse => f.write_str("Invalid upload response"),
        }
    }
}

impl std::error::Error for UploadError {}

impl Preview {
    pub fn title(&self) -> &str {
        &self.title
    }

    pub fn body(&self) -> &str {
        &self.body
    }

    /// Consumes the displayed snapshot. Dropping it or cancelling never calls
    /// the transport. The transport must enforce the timeouts and refuse redirects.
    pub fn submit<E>(
        self,
        decision: UploadDecision,
        transport: impl FnOnce(Request) -> Result<Response, E>,
    ) -> Result<Option<Issue>, UploadError> {
        if matches!(decision, UploadDecision::Cancel) {
            return Ok(None);
        }
        if self.valid.upgrade().is_none() {
            return Err(UploadError::Expired);
        }
        let request = Request {
            method: "POST",
            url: DESTINATION,
            headers: [
                ("Accept", "application/vnd.github+json"),
                ("Content-Type", "application/json"),
                ("X-GitHub-Api-Version", "2022-11-28"),
            ],
            json: json!({"title": self.title, "body": self.body}).to_string(),
            connect_timeout: Duration::from_secs(15),
            timeout: Duration::from_secs(45),
        };
        let response = transport(request).map_err(|_| UploadError::Transport)?;
        if response.status != 201 {
            return Err(UploadError::Status(response.status));
        }
        if response.body.len() > RESPONSE_LIMIT {
            return Err(UploadError::InvalidResponse);
        }
        let value: Value =
            serde_json::from_slice(&response.body).map_err(|_| UploadError::InvalidResponse)?;
        let number = value["number"]
            .as_u64()
            .filter(|n| *n > 0)
            .ok_or(UploadError::InvalidResponse)?;
        let url = format!("https://github.com/9SpeedRoll/AriaNX/issues/{number}");
        if value["html_url"].as_str() != Some(&url) {
            return Err(UploadError::InvalidResponse);
        }
        Ok(Some(Issue { number, url }))
    }
}
