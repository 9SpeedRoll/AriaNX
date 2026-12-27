use artemis_diagnostics::{
    Diagnostics, Provider::*, Request, Response, Severity::*, UploadDecision::*, UploadError,
};
use std::{
    fs,
    path::PathBuf,
    sync::atomic::{AtomicUsize, Ordering},
};

struct Fixture {
    root: PathBuf,
    log: Diagnostics,
}

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "artemis-diagnostics-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        let log = Diagnostics::new(&root).unwrap();
        Self { root, log }
    }

    fn read(&self, name: &str) -> String {
        fs::read_to_string(self.root.join(name)).unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.root).unwrap();
    }
}

#[test]
fn opt_in_queue_preserves_fifo_and_counts_dropped_records() {
    assert!(Diagnostics::new("").is_err());
    assert!(Diagnostics::new("../logs").is_err());
    let f = Fixture::new();
    assert!(!f.log.submit(Stream, Info, "not enabled"));
    f.log.drain().unwrap();
    assert_eq!(fs::read_dir(&f.root).unwrap().count(), 0);
    f.log.set_recording(true);
    for i in 0..300 {
        assert_eq!(f.log.submit(Stream, Info, &format!("record {i}")), i == 0);
        assert_eq!(f.log.crowded(), i >= 127);
    }
    assert_eq!(f.log.take_skipped(), 44);
    assert_eq!(f.log.take_skipped(), 0);
    assert_eq!(fs::read_dir(&f.root).unwrap().count(), 0);
    f.log.drain().unwrap();
    let log = f.read("stream_diag.log");
    assert_eq!(log.lines().count(), 256);
    for (i, line) in log.lines().enumerate() {
        assert_eq!(&line[22..], format!("[INFO] [Stream] record {i}"));
    }
    assert!(f.log.submit(Stream, Warning, "discarded"));
    f.log.set_recording(false);
    f.log.drain().unwrap();
    assert_eq!(f.read("stream_diag.log"), log);
}

#[test]
fn vpn_parity_and_additional_private_fields() {
    let f = Fixture::new();
    f.log.set_recording(true);
    assert!(f.log.submit(WireGuard, Info, "first entry"));
    assert!(!f.log.submit(NetBird, Warning, "second entry"));
    assert!(!f.log.submit(WireGuard, Error, "PrivateKey = avoid-this"));
    assert!(!f
        .log
        .submit(Tailscale, Info, "AuthKey = tskey-auth-avoid-this"));
    assert!(!f
        .log
        .submit(TailscaleControl, Error, "passphrase: avoid-this"));
    for field in [
        "Preshared Key",
        "setup_key",
        "MachinePrivate",
        "Node Private",
        "Disco-Private",
        "WireGuard Secret",
        "token",
        "password",
        "Authorization",
        "pin",
        "riKey",
        "clientpairingsecret",
        "API_KEY",
        "Cookie",
        "servercert",
    ] {
        assert!(!f.log.submit(Remote, Info, &format!("{field} = avoid-this")));
    }
    assert!(!f.log.submit(Remote, Info, "avoid-this AuthKey = value"));
    assert!(!f.log.submit(
        Remote,
        Info,
        "before\n-----BEGIN PRIVATE KEY-----\navoid-this\n-----END PRIVATE KEY-----\nafter"
    ));
    assert!(!f.log.submit(Stream, Info, ""));
    f.log.drain().unwrap();
    let vpn = f.read("vpn.log");
    for expected in [
        "[INFO] [WireGuard] first entry",
        "[WARN] [NetBird] second entry",
        "[ERROR] [WireGuard] PrivateKey = <redacted>",
        "[INFO] [TS]",
        "[ERROR] [TS-CTRL]",
        "before",
        "after",
    ] {
        assert!(vpn.contains(expected), "{expected}");
    }
    assert!(!vpn.contains("avoid-this"));
    assert!(f.read("stream_diag.log").ends_with("[INFO] [Stream] \n"));
}

#[test]
fn single_label_peer_names_are_private_in_new_records_and_legacy_previews() {
    // C++ TailscaleProvider, NetBirdProvider and RemoteRouting log names
    // and stable peer identifiers that need not look like URLs, IPs or FQDNs.
    let messages = [
        "resolve familyPC -> provider not running",
        "resolve familyPC -> tailnet peer node17",
        "GameStream route: requested=familyPC effective=desk remote=node17",
        "GameStream handshake succeeded for peer node17 via desk",
        "route released for peer node17",
        "refusing route: peer node17 has no valid authenticated identity",
        "refusing route to unknown peer node17",
        "logging in to familyPC",
        "one-off login-key loaded from /familyPC/tailscale",
        "peer_id=node17",
        "endpoint=familyPC:51820",
    ];
    let f = Fixture::new();
    f.log.set_recording(true);
    for msg in messages {
        let _ = f.log.submit(Tailscale, Info, msg);
    }
    f.log.drain().unwrap();
    let persisted = f.read("vpn.log");
    assert_eq!(persisted.matches("<redacted>").count(), messages.len());
    let metrics = "background pump alive: polls=17 max_gap=100ms ready=yes peers=2";
    let legacy = messages
        .iter()
        .map(|msg| format!("[2026-01-01 01:02:03] [INFO] [TS] {msg}\n"))
        .collect::<String>();
    fs::write(f.root.join("vpn.log"), format!("{legacy}{metrics}\n")).unwrap();
    let preview = f.log.preview("1").unwrap();
    assert_eq!(preview.body().matches("<redacted>").count(), messages.len());
    for private in ["familyPC", "node17", "desk"] {
        assert!(!persisted.contains(private));
        assert!(!preview.body().contains(private));
    }
    assert!(preview.body().contains(metrics));
}

#[test]
fn rotate_at_one_mib_and_bound_multibyte_records() {
    let f = Fixture::new();
    f.log.set_recording(true);
    let full = "x".repeat(1024 * 1024);
    fs::write(f.root.join("vpn.log"), &full).unwrap();
    fs::write(f.root.join("vpn.log.1"), "obsolete").unwrap();
    assert!(f.log.submit(NetBird, Info, "after rotation"));
    assert!(!f.log.submit(Stream, Info, &"日".repeat(1024 * 1024)));
    f.log.drain().unwrap();
    assert_eq!(f.read("vpn.log.1"), full);
    assert!(f.read("vpn.log").ends_with("after rotation\n"));
    assert!(f
        .read("stream_diag.log")
        .ends_with(&format!("{}\n", "日".repeat(341))));
}

fn never(_: Request) -> Result<Response, ()> {
    panic!("transport must not be called")
}

#[test]
fn four_producers_account_for_every_submission() {
    let f = Fixture::new();
    f.log.set_recording(true);
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                for _ in 0..100 {
                    if f.log
                        .submit(Stream, Info, "tick rx=60.0 dfps=60.0 dec=1.1ms drop=0")
                    {
                        f.log.drain().unwrap();
                    }
                }
            });
        }
    });
    let written = f.read("stream_diag.log").lines().count();
    assert_eq!(written + f.log.take_skipped() as usize, 400);
    assert!(f.log.submit(Stream, Info, "new worker"));
    f.log.drain().unwrap();
    let preview = f.log.preview("1").unwrap();
    assert!(preview.body().contains("[INFO] [Stream] tick rx=60.0"));
}

#[test]
fn truncated_pem_and_incomplete_legacy_line_stay_local() {
    let f = Fixture::new();
    let stream = format!(
        "-----BEGIN PRIVATE KEY-----\n{}\nremaining-key\n-----END PRIVATE KEY-----\nframes=60\n",
        "a".repeat(36_000)
    );
    fs::write(f.root.join("stream_diag.log"), stream).unwrap();
    let vpn = format!("AuthKey={}remaining-auth", "q".repeat(20_000));
    fs::write(f.root.join("vpn.log"), vpn).unwrap();
    let preview = f.log.preview("1").unwrap();
    assert!(!preview.body().contains("remaining"));
    assert!(preview.body().contains("frames=60"));
    assert!(preview.body().contains("(truncated)"));
}

#[test]
fn clear_only_four_files_discard_pending_and_expire_preview() {
    let f = Fixture::new();
    f.log.set_recording(true);
    for name in [
        "stream_diag.log",
        "stream_diag.log.1",
        "vpn.log",
        "vpn.log.1",
        "vpn.log.2",
    ] {
        fs::write(f.root.join(name), "existing").unwrap();
    }
    let preview = f.log.preview("1.2.3").unwrap();
    assert!(f.log.submit(Stream, Info, "pending"));
    f.log.clear_confirmed().unwrap();
    f.log.drain().unwrap();
    assert_eq!(
        preview.submit(ConfirmUpload, never),
        Err(UploadError::Expired)
    );
    assert_eq!(fs::read_dir(&f.root).unwrap().count(), 1);
    assert_eq!(f.read("vpn.log.2"), "existing");
    f.log.clear_confirmed().unwrap();
    assert!(f.log.submit(Stream, Info, "fresh"));
    f.log.drain().unwrap();
    assert!(!f.read("stream_diag.log").contains("pending"));
}

#[test]
fn bad_file_does_not_block_worker_or_delete_a_directory() {
    let f = Fixture::new();
    fs::create_dir(f.root.join("vpn.log")).unwrap();
    f.log.set_recording(true);
    assert!(f.log.submit(NetBird, Warning, "error"));
    assert!(!f.log.submit(Stream, Info, "safe"));
    assert!(f.log.drain().is_err());
    assert!(f.read("stream_diag.log").contains("safe"));
    assert!(f.log.preview("1").is_err());
    assert!(f.log.clear_confirmed().is_err());
    assert!(f.root.join("vpn.log").is_dir());
    assert!(f.log.submit(Stream, Info, "new worker"));
    f.log.drain().unwrap();
}

#[test]
fn upload_is_one_explicit_action_on_the_exact_reviewed_snapshot() {
    let f = Fixture::new();
    let empty = f.log.preview("1.0").unwrap();
    assert!(empty.body().contains("(file not found)"));
    assert_eq!(empty.submit(Cancel, never), Ok(None));
    fs::write(f.root.join("stream_diag.log.1"), "backup").unwrap();
    fs::write(f.root.join("stream_diag.log"),
        "PIN=8384\nhttps://a.example/x\nBearer reject\n192.0.2.2\nfd00::1\nperson@example.com\n\x60\x60\x60\nframes=800\n").unwrap();
    fs::write(f.root.join("vpn.log"), "").unwrap();
    let preview = f.log.preview("1.2.3").unwrap();
    assert!(preview.title().starts_with("Switch logs v1.2.3 ("));
    assert!(preview
        .body()
        .contains("## stream_diag.log (tail)\n\x60\x60\x60text\n"));
    assert!(preview
        .body()
        .contains("## vpn.log (tail)\n\x60\x60\x60text\n(empty)"));
    assert_eq!(preview.body().matches("\x60\x60\x60").count(), 4);
    assert!(preview.body().contains("frames=800"));
    for secret in [
        "backup",
        "8384",
        "example",
        "reject",
        "192.0.2.2",
        "fd00",
        "person",
    ] {
        assert!(!preview.body().contains(secret));
    }
    let expected = serde_json::json!({"title": preview.title(), "body": preview.body()});
    fs::write(f.root.join("vpn.log"), "not reviewed").unwrap();
    let issue = preview
        .submit(ConfirmUpload, |request| {
            assert_eq!(request.method, "POST");
            assert_eq!(
                request.url,
                "https://api.github.com/repos/9SpeedRoll/AriaNX/issues"
            );
            assert_eq!(request.connect_timeout.as_secs(), 15);
            assert_eq!(request.timeout.as_secs(), 45);
            assert_eq!(request.headers.len(), 3);
            assert!(!request
                .headers
                .iter()
                .any(|(name, _)| *name == "Authorization"));
            assert_eq!(
                serde_json::from_str::<serde_json::Value>(&request.json).unwrap(),
                expected
            );
            Ok::<_, ()>(Response {
                status: 201,
                body: br#"{"number":2,"html_url":"https://github.com/9SpeedRoll/AriaNX/issues/2"}"#
                    .to_vec(),
            })
        })
        .unwrap()
        .unwrap();
    assert_eq!(issue.number, 2);
}

#[test]
fn tail_limits_skip_partial_lines_and_reject_untrusted_responses() {
    let f = Fixture::new();
    for (name, limit) in [("stream_diag.log", 36_000), ("vpn.log", 20_000)] {
        let content = format!("must skip\n{}last line\n", "ok\n".repeat((limit - 15) / 3));
        assert!(content.len() > limit);
        fs::write(f.root.join(name), content).unwrap();
    }
    let preview = f.log.preview("1").unwrap();
    assert!(!preview.body().contains("must skip"));
    assert_eq!(preview.body().matches("last line").count(), 2);
    assert!(preview.body().len() < 56_100);
    assert_eq!(
        preview.submit(ConfirmUpload, |_| Err("do not expose")),
        Err(UploadError::Transport)
    );
    for (status, error) in [
        (403, UploadError::Status(403)),
        (201, UploadError::InvalidResponse),
    ] {
        let preview = f.log.preview("1").unwrap();
        let result = preview.submit(ConfirmUpload, |_| {
            Ok::<_, ()>(Response {
                status,
                body: br#"{"number":2,"html_url":"https://other.invalid/2"}"#.to_vec(),
            })
        });
        assert_eq!(result, Err(error));
    }
}
