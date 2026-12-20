//! Mock requests only. No live sockets, system credentials or updater state.
use super::*;
use crate::Diagnostics;
use std::{
    fs,
    path::PathBuf,
    sync::atomic::{AtomicUsize, Ordering},
};

struct Fixture(PathBuf, Diagnostics);

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let home = std::env::temp_dir().join(format!(
            "artemis-publish-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&home).unwrap();
        let logs = Diagnostics::new(&home).unwrap();
        Self(home, logs)
    }

    fn configure(&self) -> String {
        let token = format!("github_pat_{}", "fixture".repeat(5));
        fs::write(self.0.join(TOKEN), format!("{token}\r\n")).unwrap();
        token
    }

    fn preview(&self) -> Preview {
        self.1.preview("1.0").unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn never(_: Config, _: http::Request<String>) -> io::Result<Response> {
    panic!("request must not be dispatched")
}

#[test]
fn opt_in_is_read_only_bounded_and_rechecked_after_review() {
    let f = Fixture::new();
    let path = f.0.join(TOKEN);
    fs::write(f.0.join("update.token"), "unused".repeat(8)).unwrap();
    let missing = f.preview();
    assert!(!missing.can_publish());
    f.configure();
    assert_eq!(publish(missing, never), Err(UploadError::Transport));
    let deleted = f.preview();
    fs::remove_file(&path).unwrap();
    assert_eq!(publish(deleted, never), Err(UploadError::Transport));
    assert!(!path.exists());
    for invalid in [
        "".into(),
        "x".repeat(64),
        format!("ghp_{}", "x".repeat(253)),
        format!("ghp_{}\r\nBad: injection", "x".repeat(40)),
        format!("ghp_{} ", "x".repeat(40)),
    ] {
        fs::write(&path, &invalid).unwrap();
        let preview = f.preview();
        assert_eq!(publish(preview, never), Err(UploadError::Transport));
        assert_eq!(fs::read_to_string(&path).unwrap(), invalid);
    }
    fs::remove_file(&path).unwrap();
    fs::create_dir(&path).unwrap();
    assert!(!f.preview().can_publish());
    fs::remove_dir(&path).unwrap();
    f.configure();
    let expired = f.preview();
    f.1.clear_confirmed().unwrap();
    assert_eq!(publish(expired, never), Err(UploadError::Expired));
    assert!(path.exists());
}

#[test]
fn single_verified_direct_post_has_only_the_reviewed_snapshot() {
    let f = Fixture::new();
    let token = f.configure();
    fs::write(f.0.join(files::STREAM), "frames=99\n日\u{202e}!\n").unwrap();
    fs::write(f.0.join(files::VPN), "latency=2").unwrap();
    let preview = f.preview();
    assert!(preview.can_publish());
    assert!(preview.body().contains("\\u{65e5}\\u{202e}!"));
    assert!(preview.body().is_ascii());
    let expected = serde_json::json!({"title":preview.title(), "body":preview.body()});
    fs::write(f.0.join(files::VPN), "unreviewed sample").unwrap();
    let issue = publish(preview, |cfg, post| {
        assert!(cfg.https_only());
        assert!(cfg.proxy().is_none());
        assert_eq!(cfg.max_redirects(), 0);
        assert_eq!(cfg.max_idle_connections(), 0);
        assert_eq!(cfg.timeouts().global, Some(Duration::from_secs(45)));
        assert_eq!(cfg.timeouts().resolve, Some(Duration::from_secs(15)));
        assert_eq!(cfg.timeouts().connect, Some(Duration::from_secs(15)));
        assert!(matches!(cfg.tls_config().root_certs(), RootCerts::WebPki));
        assert!(cfg.tls_config().use_sni());
        assert!(!cfg.tls_config().disable_verification());
        assert_eq!(post.method(), http::Method::POST);
        assert_eq!(
            post.uri(),
            "https://api.github.com/repos/9SpeedRoll/AriaNX/issues"
        );
        let auth = &post.headers()[header::AUTHORIZATION];
        assert!(auth.is_sensitive());
        assert_eq!(auth, &format!("Bearer {token}"));
        assert!(!post.body().contains(&token));
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(post.body()).unwrap(),
            expected
        );
        Ok(Response {
            status: 201,
            body: br#"{"number":7,"html_url":"https://github.com/9SpeedRoll/AriaNX/issues/7"}"#
                .to_vec(),
        })
    })
    .unwrap();
    assert_eq!(issue.number, 7);
    assert_eq!(
        fs::read_to_string(f.0.join(TOKEN)).unwrap(),
        format!("{token}\r\n")
    );
}

#[test]
fn errors_never_echo_server_data_or_retry() {
    let f = Fixture::new();
    f.configure();
    for code in [301, 302, 303, 307, 308, 401, 403, 429, 500] {
        assert_eq!(
            publish(f.preview(), |_, _| Ok(Response {
                status: code,
                body: b"server detail".to_vec()
            })),
            Err(UploadError::Status(code))
        );
    }
    for body in [
        b"bad response".to_vec(),
        vec![0; RESPONSE_LIMIT + 1],
        br#"{"number":7,"html_url":"https://github.com/9SpeedRoll/AriaNX/issues/8"}"#.to_vec(),
    ] {
        assert_eq!(
            publish(f.preview(), |_, _| Ok(Response { status: 201, body })),
            Err(UploadError::InvalidResponse)
        );
    }
    assert_eq!(
        publish(f.preview(), |_, _| Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "private"
        ))),
        Err(UploadError::Transport)
    );
}
