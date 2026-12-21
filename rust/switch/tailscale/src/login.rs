//! Selection-local secrets and interactive registration. Never persist prompts.
pub use crate::state::Protection;
use crate::{state::StateStore, Config};
use artemis_remote::config::parse_auth_key;
use artemis_tailscale::auth;
use std::{
    path::Path,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use zeroize::Zeroizing;

pub(crate) fn store(root: &Path) -> StateStore {
    StateStore(root.join("tailscale/state.bin"))
}

/// Only after the provider stops. Keep separately configured auth keys.
pub fn forget_login(root: &Path) -> Result<(), &'static str> {
    store(root).remove()
}

/// Inspect on a worker before deciding whether to request a passphrase.
pub fn saved_protection(root: &Path) -> Result<Option<Protection>, &'static str> {
    store(root).saved_protection()
}

/// Run only after the provider has stopped. None explicitly removes protection.
pub fn change_protection(
    root: &Path,
    current: Zeroizing<Vec<u8>>,
    new: Option<Zeroizing<Vec<u8>>>,
) -> Result<(), &'static str> {
    store(root).change_protection(&current, new.as_ref().map(|p| p.as_slice()))
}

/// Consumed once by the lifecycle worker. Default preserves configured file login.
#[derive(Default)]
pub struct Launch {
    pub(crate) monitor: crate::Monitor,
    pub(crate) password: Option<Zeroizing<Vec<u8>>>,
    one_off: Option<Zeroizing<String>>,
    pub(crate) prompt: Option<Prompt>,
}
impl Launch {
    /// Observe only this selection, including while control reconnects.
    pub fn monitor(&self) -> crate::Monitor {
        self.monitor.clone()
    }

    pub fn one_off(key: Zeroizing<String>) -> Self {
        Self {
            one_off: Some(key),
            ..Self::default()
        }
    }

    pub fn interactive() -> (Self, LoginHandle) {
        let shared = Arc::new(Mutex::new(Challenge {
            status: LoginStatus::Starting,
            url: None,
            started: Instant::now(),
        }));
        let prompt = Prompt {
            shared: shared.clone(),
            authority: String::new(),
        };
        (
            Self {
                prompt: Some(prompt),
                ..Self::default()
            },
            LoginHandle(shared),
        )
    }

    pub fn with_passphrase(mut self, password: Zeroizing<Vec<u8>>) -> Self {
        self.password = Some(password);
        self
    }

    pub(crate) fn auth_key(
        &mut self,
        cfg: &Config,
    ) -> Result<Option<Zeroizing<String>>, &'static str> {
        if self.password.as_ref().is_some_and(|p| p.is_empty()) {
            return Err("passphrase is required");
        }
        if let Some(prompt) = &mut self.prompt {
            if !prompt.active() {
                return Err("Tailscale login cancelled");
            }
            prompt.authority = if cfg.port == 443 {
                cfg.host.clone()
            } else {
                format!("{}:{}", cfg.host, cfg.port)
            };
            return Ok(None);
        }
        if let Some(key) = self.one_off.take() {
            let key = parse_auth_key(&key).map_err(|_| "invalid one-off login key")?;
            return Ok(Some(Zeroizing::new(key.to_owned())));
        }
        let Some(path) = &cfg.auth_file else {
            return Ok(None);
        };
        if path.as_os_str().is_empty()
            && store(&cfg.root).has_state()
            && !auth::candidates(&cfg.root, None)
                .iter()
                .any(|p| p.is_file())
        {
            return Ok(None);
        }
        let file = auth::load(&cfg.root, Some(path))?;
        Ok(Some(Zeroizing::new(file.key().to_owned())))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoginStatus {
    Starting,
    Waiting,
    Authorized,
    Cancelled,
    Expired,
    Failed,
    Stopped,
}

struct Challenge {
    status: LoginStatus,
    url: Option<Zeroizing<String>>,
    started: Instant,
}
impl Challenge {
    fn pending(&self) -> bool {
        matches!(self.status, LoginStatus::Starting | LoginStatus::Waiting)
    }
    fn finish(&mut self, status: LoginStatus) {
        self.url = None;
        self.status = status;
    }
    fn expire(&mut self) {
        if self.pending() && self.started.elapsed() >= Duration::from_secs(600) {
            self.finish(LoginStatus::Expired);
        }
    }
}

type Shared = Arc<Mutex<Challenge>>;
/// Retain until authorization. Dropping a pending handle cancels this launch.
pub struct LoginHandle(Shared);
impl LoginHandle {
    pub fn status(&self) -> LoginStatus {
        let mut challenge = self.0.lock().unwrap();
        challenge.expire();
        challenge.status
    }
    /// Consume a new URL once for a user-initiated browser or QR prompt.
    /// Clear any displayed copy as soon as status leaves Waiting.
    pub fn take_url(&self) -> Option<Zeroizing<String>> {
        let mut challenge = self.0.lock().unwrap();
        challenge.expire();
        challenge.url.take()
    }
    pub fn cancel(&self) {
        let mut challenge = self.0.lock().unwrap();
        if challenge.pending() {
            challenge.finish(LoginStatus::Cancelled);
        }
    }
}
impl Drop for LoginHandle {
    fn drop(&mut self) {
        self.cancel();
    }
}

pub(crate) struct Prompt {
    shared: Shared,
    authority: String,
}
impl Prompt {
    pub fn active(&self) -> bool {
        let mut challenge = self.shared.lock().unwrap();
        challenge.expire();
        challenge.pending() || challenge.status == LoginStatus::Authorized
    }
    pub fn authorized(&self) -> bool {
        self.shared.lock().unwrap().status == LoginStatus::Authorized
    }
    pub fn approve(&self) -> bool {
        let mut challenge = self.shared.lock().unwrap();
        challenge.expire();
        if challenge.pending() {
            challenge.finish(LoginStatus::Authorized);
        }
        challenge.status == LoginStatus::Authorized
    }
    pub fn publish(&self, url: Zeroizing<String>) -> bool {
        let mut challenge = self.shared.lock().unwrap();
        challenge.expire();
        if !challenge.pending() || !allowed_url(&self.authority, &url) {
            return false;
        }
        challenge.url = Some(url);
        challenge.status = LoginStatus::Waiting;
        true
    }
    pub fn fail(&self) {
        let mut challenge = self.shared.lock().unwrap();
        if challenge.pending() || challenge.status == LoginStatus::Authorized {
            challenge.finish(LoginStatus::Failed);
        }
    }
}
impl Drop for Prompt {
    fn drop(&mut self) {
        let mut challenge = self.shared.lock().unwrap();
        if challenge.pending() {
            challenge.finish(LoginStatus::Failed);
        } else if challenge.status == LoginStatus::Authorized {
            challenge.finish(LoginStatus::Stopped);
        }
    }
}

fn allowed_url(control: &str, url: &str) -> bool {
    if url.len() > 2048 || !url.bytes().all(|c| c.is_ascii_graphic() && c != b'\\') {
        return false;
    }
    let Some((host, path)) = url.strip_prefix("https://").and_then(|s| s.split_once('/')) else {
        return false;
    };
    !host.is_empty()
        && !path.is_empty()
        && !host.contains(['@', '?', '#', '%'])
        && (host.eq_ignore_ascii_case(control)
            || (control.eq_ignore_ascii_case("controlplane.tailscale.com")
                && host.eq_ignore_ascii_case("login.tailscale.com")))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn config() -> Config {
        Config {
            root: std::env::temp_dir().join(format!("artemis-no-auth-{}", std::process::id())),
            host: "control.example.invalid".into(),
            port: 443,
            hostname: "fixture".into(),
            control_key: String::new(),
            auth_file: Some("not-a-file".into()),
            direct: false,
        }
    }

    #[test]
    fn only_expected_https_authorities_are_presented() {
        let custom = "control.example.invalid:8443";
        assert!(allowed_url(
            custom,
            "https://control.example.invalid:8443/register/fixture?x=1"
        ));
        assert!(allowed_url(
            "controlplane.tailscale.com",
            "https://login.tailscale.com/a/fixture"
        ));
        for url in [
            "http://control.example.invalid:8443/a",
            "https://control.example.invalid/a",
            "https://control.example.invalid:8443@other.invalid/a",
            "https://other.invalid/control.example.invalid:8443/a",
            "https://login.tailscale.com/a/fixture",
            "https://control.example.invalid:8443/line\nbreak",
            "https://control.example.invalid:8443/path\\x",
            "https://control.example.invalid:8443/",
        ] {
            assert!(!allowed_url(custom, url));
        }
        assert!(!allowed_url(
            custom,
            &format!("https://{custom}/{}", "a".repeat(2048))
        ));
    }

    #[test]
    fn one_off_credentials_override_paths_and_are_consumed() {
        let mut launch = Launch::one_off(Zeroizing::new("0123456789fixture".into()));
        assert_eq!(
            launch.auth_key(&config()).unwrap().unwrap().as_str(),
            "0123456789fixture"
        );
        assert!(launch.one_off.is_none());
        let mut invalid = Launch::one_off(Zeroizing::new("bad".into()));
        assert_eq!(
            invalid.auth_key(&config()).err(),
            Some("invalid one-off login key")
        );
        let mut empty = Launch::default().with_passphrase(Zeroizing::new(vec![]));
        assert_eq!(
            empty.auth_key(&config()).err(),
            Some("passphrase is required")
        );
    }

    #[test]
    fn expiry_and_drop_cancel_pending_prompts_and_reject_late_approval() {
        let (mut launch, handle) = Launch::interactive();
        let prompt = launch.prompt.as_ref().unwrap();
        drop(handle);
        assert!(!prompt.approve());
        assert_eq!(
            launch.auth_key(&config()).err(),
            Some("Tailscale login cancelled")
        );

        let (mut launch, handle) = Launch::interactive();
        launch.auth_key(&config()).unwrap();
        let prompt = launch.prompt.as_ref().unwrap();
        assert!(prompt.publish(Zeroizing::new(
            "https://control.example.invalid/a/fixture".into()
        )));
        handle.0.lock().unwrap().started -= Duration::from_secs(601);
        assert!(handle.take_url().is_none());
        assert_eq!(handle.status(), LoginStatus::Expired);
        assert!(!prompt.active());
        assert!(!prompt.approve());
    }
}
