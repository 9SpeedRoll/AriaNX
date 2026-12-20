//! A single authenticated POST of the exact reviewed snapshot. Never borrow
//! update credentials, log a request or expose a server's error text.
use super::{
    files,
    upload::{DESTINATION, RESPONSE_LIMIT},
    Issue, Preview, Request, Response, UploadDecision, UploadError,
};
use std::{
    fs::File,
    io::{self, Read},
    net::ToSocketAddrs,
    path::Path,
    sync::{mpsc, Arc, Mutex},
    thread::{self, JoinHandle},
    time::Duration,
};
use ureq::{
    config::Config,
    http::{self, header, HeaderValue, Uri},
    tls::{RootCerts, TlsConfig},
    unversioned::{
        resolver::{ResolvedSocketAddrs, Resolver},
        transport::{DefaultConnector, NextTimeout},
    },
    Agent,
};
use zeroize::Zeroizing;

const TOKEN: &str = "diagnostics.token";
const MAX_FILE: usize = 258; // 256 ASCII bytes plus optional CRLF

/// Check availability using metadata alone. The worker rechecks the file
/// after confirmation, before opening it read-only.
pub(super) fn configured(root: &Path) -> bool {
    files::check_directory(root).is_ok()
        && matches!(files::file_size(&root.join(TOKEN)), Ok(Some(n)) if (32..=MAX_FILE as u64).contains(&n))
}

fn authorization(root: &Path) -> io::Result<HeaderValue> {
    let invalid = io::ErrorKind::InvalidData;
    if !configured(root) {
        return Err(invalid.into());
    }
    let mut bytes = Zeroizing::new(Vec::with_capacity(MAX_FILE + 1));
    File::open(root.join(TOKEN))?
        .take((MAX_FILE + 1) as u64)
        .read_to_end(&mut bytes)?;
    let token = std::str::from_utf8(&bytes).map_err(|_| invalid)?;
    let token = token
        .strip_suffix("\r\n")
        .or_else(|| token.strip_suffix('\n'))
        .unwrap_or(token);
    if !(32..=256).contains(&token.len())
        || !(token.starts_with("github_pat_") || token.starts_with("ghp_"))
        || !token
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'_')
    {
        return Err(invalid.into());
    }
    let bearer = Zeroizing::new(format!("Bearer {token}"));
    let mut header = HeaderValue::from_str(&bearer).map_err(|_| invalid)?;
    header.set_sensitive(true);
    Ok(header)
}

pub(super) fn printable(text: &str, limit: usize) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        if ch == '\n' || ch == ' ' || ch.is_ascii_graphic() {
            out.push(ch);
        } else {
            out.extend(ch.escape_unicode());
        }
        if out.len() >= limit {
            out.truncate(limit);
            break;
        }
    }
    out
}

impl Preview {
    /// A dedicated token file was present when this preview was made.
    /// This does not inspect credentials, authorize or initiate a request.
    pub fn can_publish(&self) -> bool {
        self.credential_root.is_some()
    }
}

// ureq's default timed resolver detaches its thread on timeout. Hold at most
// one outstanding OS lookup and join it before the socket service exits.
#[derive(Default, Debug)]
struct Lookup {
    job: Mutex<Option<JoinHandle<()>>>,
}

impl Drop for Lookup {
    fn drop(&mut self) {
        if let Some(task) = self.job.get_mut().unwrap_or_else(|p| p.into_inner()).take() {
            let _ = task.join();
        }
    }
}

#[derive(Debug)]
struct Dns(Arc<Lookup>);

impl Resolver for Dns {
    fn resolve(
        &self,
        uri: &Uri,
        _: &Config,
        timeout: NextTimeout,
    ) -> Result<ResolvedSocketAddrs, ureq::Error> {
        if uri.host() != Some("api.github.com")
            || uri.scheme_str() != Some("https")
            || uri.port_u16().is_some_and(|p| p != 443)
        {
            return Err(ureq::Error::HostNotFound);
        }
        let mut slot = self
            .0
            .job
            .try_lock()
            .map_err(|_| ureq::Error::HostNotFound)?;
        if slot.as_ref().is_some_and(|t| !t.is_finished()) {
            return Err(ureq::Error::HostNotFound);
        }
        if let Some(done) = slot.take() {
            let _ = done.join();
        }
        let (tx, rx) = mpsc::sync_channel(1);
        *slot = Some(thread::Builder::new().spawn(move || {
            let _ = tx.send(("api.github.com", 443).to_socket_addrs());
        })?);
        let addrs = rx.recv_timeout(*timeout.after).map_err(|e| match e {
            mpsc::RecvTimeoutError::Timeout => ureq::Error::Timeout(timeout.reason),
            mpsc::RecvTimeoutError::Disconnected => ureq::Error::HostNotFound,
        })??;
        let mut result = self.empty();
        for addr in addrs
            .filter(|a| !cfg!(target_os = "horizon") || a.is_ipv4())
            .take(16)
        {
            result.push(addr);
        }
        if result.is_empty() {
            return Err(ureq::Error::HostNotFound);
        }
        Ok(result)
    }
}

/// Worker-local publisher. Drop before shutting down the network service.
/// Construction never opens a socket, reads credentials or starts a job.
#[derive(Default)]
pub struct Publisher {
    lookup: Arc<Lookup>,
}

impl Publisher {
    /// Call once, only after separate explicit confirmation of the displayed
    /// title, body and public destination. Even failure consumes the snapshot.
    pub fn publish_confirmed(&mut self, preview: Preview) -> Result<Issue, UploadError> {
        publish(preview, |config, post| {
            let agent = Agent::with_parts(
                config,
                DefaultConnector::default(),
                Dns(self.lookup.clone()),
            );
            let mut reply = agent.run(post).map_err(|_| io::ErrorKind::Other)?;
            let status = reply.status().as_u16();
            let body = if status == 201 {
                reply
                    .body_mut()
                    .with_config()
                    .limit(RESPONSE_LIMIT as u64)
                    .read_to_vec()
                    .map_err(|_| io::ErrorKind::InvalidData)?
            } else {
                Vec::new()
            };
            Ok(Response { status, body })
        })
    }
}

fn publish(
    mut preview: Preview,
    send: impl FnOnce(Config, http::Request<String>) -> io::Result<Response>,
) -> Result<Issue, UploadError> {
    let root = preview
        .credential_root
        .take()
        .ok_or(UploadError::Transport)?;
    preview
        .submit(UploadDecision::ConfirmUpload, |req: Request| {
            let auth = authorization(&root)?;
            #[allow(deprecated)]
            let provider = rustls::crypto::ring::default_provider();
            let tls = TlsConfig::builder()
                .unversioned_rustls_crypto_provider(Arc::new(provider))
                .root_certs(RootCerts::WebPki)
                .build();
            let config = Agent::config_builder()
                .proxy(None)
                .https_only(true)
                .tls_config(tls)
                .max_redirects(0)
                .max_idle_connections(0)
                .http_status_as_error(false)
                .timeout_global(Some(req.timeout))
                .timeout_resolve(Some(req.connect_timeout))
                .timeout_connect(Some(req.connect_timeout))
                .timeout_per_read(Some(Duration::from_secs(5)))
                .timeout_per_write(Some(Duration::from_secs(5)))
                .max_response_header_size(64 * 1024)
                .user_agent("Artemis-Switch-Diagnostics")
                .build();
            let mut post = http::Request::post(DESTINATION)
                .header(header::AUTHORIZATION, auth)
                .header(header::ACCEPT_ENCODING, "identity");
            for (name, value) in req.headers {
                post = post.header(name, value);
            }
            let post = post
                .body(req.json)
                .map_err(|_| io::ErrorKind::InvalidData)?;
            send(config, post)
        })?
        .ok_or(UploadError::Transport)
}

#[cfg(test)]
mod tests;
