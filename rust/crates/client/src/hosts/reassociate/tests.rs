//! Legacy C++ Settings.cpp stored label, address and priority only.
//! Use a synthetic VPN provider plus a mock for the pinned HTTPS transport.
use super::super::tests::{mesh, wait};
use super::*;
use crate::control::Transport;
use artemis_host::Request;
use std::{
    fs,
    sync::{Arc, Mutex},
};

struct Fixture {
    root: PathBuf,
    lib: Library,
    events: Arc<Mutex<Vec<&'static str>>>,
}

impl Fixture {
    fn new(name: &str) -> Self {
        // Native tests can run from another target directory with a read-only checkout.
        let root =
            std::env::temp_dir().join(format!("artemis-route-{}-{name}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let old = root.join("Moonlight-Switch");
        fs::create_dir(&old).unwrap();
        fs::write(
            old.join("settings.json"),
            r#"{
          "hosts": [{
            "hostname":"Desk", "mac":"00:01:02:03:04:05",
            "favorites":[{"id":4, "name":"Desktop"}],
            "endpoints":[
              {"address":"pc.invalid","label":"LAN","priority":0},
              {"label":"VPN","address":"192.0.2.80:50000","priority":3,"custom":42}
            ]
          }]
        }"#,
        )
        .unwrap();
        artemis_migration::migrate(&root).unwrap();
        let mut lib = Library::open(root.join("AriaNX-Rust")).unwrap();
        let events = Arc::default();
        lib.mesh = mesh(Arc::clone(&events), None);
        wait(|| lib.mesh.status().online == 1);
        Self { root, lib, events }
    }

    fn review(&self) -> RouteReview {
        self.lib.target(0).unwrap().review_route(0, 1).unwrap()
    }

    fn identity(&self) -> PathBuf {
        let dir = self.lib.target(0).unwrap().dir;
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("client.pem"), b"fixture-client").unwrap();
        fs::write(dir.join("key.pem"), b"fixture-key").unwrap();
        dir
    }

    fn interrupt(&mut self, committed: bool) -> PathBuf {
        let dir = self.identity();
        let verified = self.verify(Reply::Paired).unwrap();
        self.interrupt_save(verified, committed);
        assert!(dir.join(PENDING).is_file());
        assert!(!credentials::has_pin(&dir).unwrap());
        dir
    }

    fn interrupt_save(&mut self, verified: VerifiedRoute, committed: bool) {
        let stopped = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            verified.save_with(&mut self.lib, |lib, hosts| {
                if committed {
                    lib.commit_hosts(hosts)?;
                }
                panic!("simulated power loss");
            })
        }));
        assert!(stopped.is_err());
    }

    fn verify(&self, response: Reply) -> Result<VerifiedRoute> {
        let review = self.review();
        review.check_selection(&self.lib)?;
        let cancel = Cancellation::default();
        let endpoint = review.open(&cancel)?;
        let pin = review
            .old_pin
            .clone()
            .unwrap_or_else(|| b"new-pin".to_vec());
        let cert = credentials::client_certificate(&review.target.dir).unwrap_or_default();
        review.check_server(endpoint, response, pin, &cert, &cancel)
    }
}

#[test]
fn settings_failure_never_publishes_a_new_pin_or_changes_existing_trust() {
    let mut f = Fixture::new("save-failure");
    let dir = f.identity();
    let before = f.lib.hosts.clone();
    for paired in [false, true] {
        if paired {
            credentials::save_pin(&dir, b"existing").unwrap();
        }
        let verified = f.verify(Reply::Paired).unwrap();
        let failure = verified.save_with(&mut f.lib, |_, _| {
            assert_eq!(dir.join(PENDING).is_file(), !paired);
            assert_eq!(credentials::has_pin(&dir)?, paired);
            Err("injected settings write failure".into())
        });
        assert_eq!(
            failure.unwrap_err().to_string(),
            "injected settings write failure"
        );
        assert_eq!(Library::open(f.lib.home()).unwrap().hosts, before);
        assert_eq!(f.lib.hosts, before);
        assert!(!dir.join(PENDING).exists());
        assert_eq!(credentials::has_pin(&dir).unwrap(), paired);
        if paired {
            assert_eq!(credentials::load_pin(&dir).unwrap(), b"existing");
        }
        assert_eq!(fs::read(dir.join("client.pem")).unwrap(), b"fixture-client");
        assert_eq!(fs::read(dir.join("key.pem")).unwrap(), b"fixture-key");
    }
}

#[test]
fn blocked_install_preserves_the_obstruction_and_retries_after_restart() {
    let mut f = Fixture::new("blocked");
    let dir = f.identity();
    let verified = f.verify(Reply::Paired).unwrap();
    let obstacle = dir.join("server.der");
    let result = verified.save_with(&mut f.lib, |lib, hosts| {
        lib.commit_hosts(hosts)?;
        fs::create_dir(&obstacle)?;
        Ok(())
    });
    assert!(result.is_err());
    Library::open(f.lib.home()).unwrap();
    assert!(obstacle.is_dir());
    assert!(dir.join(PENDING).is_file());
    fs::remove_dir(&obstacle).unwrap();
    Library::open(f.lib.home()).unwrap();
    assert_eq!(credentials::load_pin(&dir).unwrap(), b"new-pin");
    assert!(!dir.join(PENDING).exists());
}

#[test]
fn publish_rechecks_client_and_never_cleans_a_replaced_record() {
    let mut f = Fixture::new("replace");
    let dir = f.identity();
    let verified = f.verify(Reply::Paired).unwrap();
    fs::write(dir.join("client.pem"), b"new client").unwrap();
    assert!(verified.save(&mut f.lib).is_err());
    assert!(!credentials::has_pin(&dir).unwrap());
    let verified = f.verify(Reply::Paired).unwrap();
    let marker = dir.join(PENDING);
    let failure = verified.save_with(&mut f.lib, |_, _| {
        fs::write(&marker, b"unrelated")?;
        Err("injected settings failure".into())
    });
    assert!(failure.is_err());
    assert!(f.verify(Reply::Paired).unwrap().save(&mut f.lib).is_err());
    assert_eq!(fs::read(marker).unwrap(), b"unrelated");
    assert!(!credentials::has_pin(&dir).unwrap());
}

#[test]
fn interrupted_before_commit_uses_the_previous_settings_swap_and_allows_retry() {
    let mut f = Fixture::new("recover-previous");
    let dir = f.interrupt(false);
    let home = f.lib.home();
    let swap = home.join("settings.json.artemis-swap");
    fs::create_dir(&swap).unwrap();
    fs::write(swap.join("artemis-v1"), []).unwrap();
    fs::rename(home.join("settings.json"), swap.join("previous")).unwrap();
    fs::write(swap.join("next"), b"uncommitted").unwrap();
    let loaded = Library::open(home).unwrap();
    assert_eq!(loaded.hosts, f.lib.hosts);
    assert!(!credentials::has_pin(&dir).unwrap());
    assert!(!dir.join(PENDING).exists());
    f.verify(Reply::Paired).unwrap().save(&mut f.lib).unwrap();
    assert_eq!(credentials::load_pin(&dir).unwrap(), b"new-pin");
}

#[test]
fn interrupted_after_commit_only_completes_a_missing_pin() {
    for (name, existing) in [
        ("absent", None),
        ("marker-only", None),
        ("installed", Some("new-pin")),
        ("replaced", Some("other-pin")),
    ] {
        let mut f = Fixture::new(name);
        let dir = f.interrupt(true);
        if name == "marker-only" {
            // Simulate shutdown between marker creation and server.der publication.
            credentials::save_pin(&dir, b"new-pin").unwrap();
            fs::remove_file(dir.join("server.der")).unwrap();
        }
        if let Some(value) = existing {
            credentials::save_pin(&dir, value.as_bytes()).unwrap();
        }
        for _ in 0..2 {
            let loaded = Library::open(f.lib.home()).unwrap();
            assert_eq!(
                binding(&loaded.hosts.list()[0].endpoints[1]).unwrap(),
                Some((ProviderId::NetBird, "stable"))
            );
            assert_eq!(
                credentials::load_pin(&dir).unwrap(),
                existing.unwrap_or("new-pin").as_bytes()
            );
            assert!(!dir.join(PENDING).exists());
        }
    }
}

#[test]
fn interrupted_pairing_keeps_the_negotiated_query_id_across_restarts() {
    use rustls::pki_types::{pem::PemObject, CertificateDer};

    for legacy in [true, false] {
        let mut f = Fixture::new(if legacy {
            "legacy-id"
        } else {
            "certificate-id"
        });
        let dir = f.lib.target(0).unwrap().dir;
        let client = credentials::load_or_create(&dir).unwrap();
        let pem = client.cert_pem();
        let pin = CertificateDer::from_pem_slice(pem).unwrap();
        let before = f.lib.hosts.list()[0].clone();
        let mut verified = f.verify(Reply::Paired).unwrap();
        verified.pin = pin.to_vec();
        f.interrupt_save(verified, true);

        let pending = dir.join(PENDING);
        let expected = if legacy {
            // Reconstruct the previous binary's record independently of stage().
            let magic = b"Artemis VPN pairing v1\0";
            let mut bytes = magic.to_vec();
            for (host, committed) in [(&before, 0u8), (&f.lib.hosts.list()[0], 1)] {
                bytes.extend(
                    Sha256::new()
                        .chain_update(magic)
                        .chain_update([committed])
                        .chain_update(Sha256::digest(serde_json::to_vec(host).unwrap()))
                        .chain_update(Sha256::digest(pem))
                        .chain_update(pin.as_ref())
                        .finalize(),
                );
            }
            bytes.extend_from_slice(pin.as_ref());
            fs::write(&pending, &bytes).unwrap();
            // A conflicting marker is never removed or silently adopted.
            credentials::save_pin(&dir, pin.as_ref()).unwrap();
            fs::remove_file(dir.join("server.der")).unwrap();
            let marker = fs::read_dir(&dir)
                .unwrap()
                .flatten()
                .find(|e| e.file_name().to_string_lossy().starts_with("client-id-v1-"))
                .unwrap()
                .path();
            Library::open(f.lib.home()).unwrap();
            assert_eq!(fs::read(&pending).unwrap(), bytes);
            assert!(!credentials::has_pin(&dir).unwrap());
            fs::remove_file(marker).unwrap();
            None
        } else {
            assert!(fs::read(&pending)
                .unwrap()
                .starts_with(b"Artemis VPN pairing v2\0"));
            Some(credentials::client_id(pem))
        };
        for _ in 0..2 {
            let reopened = Library::open(f.lib.home()).unwrap();
            let target = reopened.target(0).unwrap();
            let backend = target.authenticated(&Cancellation::default()).unwrap();
            assert_eq!(backend.client_id(), expected);
            assert_eq!(credentials::load_pin(&dir).unwrap(), pin.as_ref());
            assert!(!pending.exists());
        }
    }
}

#[test]
fn recovery_requires_exact_client_host_and_pin_and_preserves_unknown_files() {
    let mut f = Fixture::new("unrecognized");
    let dir = f.interrupt(true);
    let marker = dir.join(PENDING);
    let record = fs::read(&marker).unwrap();
    fs::write(dir.join("client.pem"), b"other client").unwrap();
    Library::open(f.lib.home()).unwrap();
    assert!(!credentials::has_pin(&dir).unwrap());
    assert_eq!(fs::read(&marker).unwrap(), record);
    fs::write(dir.join("client.pem"), b"fixture-client").unwrap();
    f.lib.rename(0, "Edited host").unwrap();
    Library::open(f.lib.home()).unwrap();
    assert!(!credentials::has_pin(&dir).unwrap());
    assert_eq!(fs::read(&marker).unwrap(), record);
    f.lib.rename(0, "Desk").unwrap();
    let mut retyped = record.clone();
    retyped[..MAGIC.len()].copy_from_slice(LEGACY_MAGIC);
    let truncated = record[..HEADER].to_vec();
    let mut damaged = record;
    *damaged.last_mut().unwrap() ^= 1;
    for bytes in [damaged, retyped, truncated, b"other app's file".to_vec()] {
        fs::write(&marker, &bytes).unwrap();
        Library::open(f.lib.home()).unwrap();
        assert!(!credentials::has_pin(&dir).unwrap());
        assert_eq!(fs::read(&marker).unwrap(), bytes);
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.lib.mesh.shutdown();
        fs::remove_dir_all(&self.root).unwrap();
    }
}

enum Reply {
    Paired,
    Unpaired,
    WrongMac,
    PinMismatch,
}
impl Transport for Reply {
    fn send(&self, url: &str, request: &Request) -> Result<Vec<u8>> {
        let info = include_str!("../../../../host/tests/server.xml");
        assert!(request.path.starts_with("/serverinfo?"));
        if !request.https {
            assert!(url.starts_with("http://127.0.0.1:47989/"));
            return Ok(info.as_bytes().to_vec());
        }
        assert!(url.starts_with("https://127.0.0.1:47984/"));
        Ok(match self {
            Self::Paired => info.as_bytes().to_vec(),
            Self::Unpaired => info.replace("<PairStatus>1", "<PairStatus>0").into_bytes(),
            Self::WrongMac => info
                .replace("00:01:02:03:04:05", "06:07:08:09:10:11")
                .into_bytes(),
            Self::PinMismatch => return Err("Pinned certificate mismatch".into()),
        })
    }
}

#[test]
fn console_does_not_activate_the_proxy_until_route_confirmation() {
    use artemis_host_ui::keys::*;
    let mut fixture = Fixture::new("prompt");
    let mut lib = Library::open(fixture.lib.home()).unwrap();
    std::mem::swap(&mut lib.mesh, &mut fixture.lib.mesh);
    let mut console = crate::console::Console::new(lib);
    for key in [R, UP, A] {
        assert!(console.input(key).unwrap());
    }
    wait(|| console.poll());
    let prompt = console.page().confirmation.unwrap().message;
    assert!(
        prompt.contains("NetBird") && prompt.contains("192.0.2.80:50000") && prompt.contains("PIN")
    );
    console.input(B).unwrap();
    assert!(console.page().confirmation.is_none());
    assert_eq!(*fixture.events.lock().unwrap(), ["start"]);
    assert!(!console.library_mut().target(0).unwrap().has_pin().unwrap());
}

#[test]
fn migrated_row_needs_pairing_then_updates_only_the_confirmed_endpoint() {
    let mut fixture = Fixture::new("legacy");
    let before = fixture.lib.hosts.list()[0].clone();
    let review = fixture.review();
    assert!(review.pair());
    assert_eq!(*fixture.events.lock().unwrap(), ["start"]);
    assert!(review.verify(None, Cancellation::default()).is_err());
    let cancel = Cancellation::default();
    cancel.cancel();
    assert!(fixture.review().verify(Some("1234"), cancel).is_err());
    assert_eq!(*fixture.events.lock().unwrap(), ["start"]);
    assert!(!fixture.lib.target(0).unwrap().has_pin().unwrap());
    assert!(fixture.lib.target(0).unwrap().review_route(0, 0).is_err());
    for reply in [Reply::Unpaired, Reply::WrongMac, Reply::PinMismatch] {
        assert!(fixture.verify(reply).is_err());
        assert!(!fixture.lib.target(0).unwrap().has_pin().unwrap());
        assert_eq!(fixture.lib.hosts.list()[0], before);
    }
    // The fixture replaces the PIN exchange. Exercise its normal per-host
    // identity creation before publishing the authenticated pin.
    credentials::load_or_create(&fixture.lib.target(0).unwrap().dir).unwrap();
    let verified = fixture.verify(Reply::Paired).unwrap();
    assert!(!fixture.lib.target(0).unwrap().has_pin().unwrap());
    assert_eq!(verified.save(&mut fixture.lib).unwrap(), 0);
    let reloaded = Library::open(fixture.lib.home()).unwrap();
    let saved = reloaded.target(0).unwrap();
    assert_eq!(credentials::load_pin(&saved.dir).unwrap(), b"new-pin");
    let mut restored = saved.host;
    assert_eq!(
        binding(&restored.endpoints[1]).unwrap(),
        Some((ProviderId::NetBird, "stable"))
    );
    restored.endpoints[1].extra.remove("peer_id");
    restored.endpoints[1].extra.remove("provider_id");
    assert_eq!(restored, before);
}

#[test]
fn pinned_host_refuses_downgrade_changed_pin_or_stale_peer() {
    let mut fixture = Fixture::new("pinned");
    let target = fixture.lib.target(0).unwrap();
    fs::create_dir_all(&target.dir).unwrap();
    credentials::save_pin(&target.dir, b"old").unwrap();
    let original = fs::read(fixture.lib.home().join("settings.json")).unwrap();
    let review = fixture.review();
    assert!(!review.pair());
    assert!(review
        .verify(Some("1234"), Cancellation::default())
        .is_err());
    assert_eq!(*fixture.events.lock().unwrap(), ["start"]);
    assert!(fixture.verify(Reply::PinMismatch).is_err());
    let verified = fixture.verify(Reply::Paired).unwrap();
    credentials::save_pin(&target.dir, b"replaced").unwrap();
    assert!(verified.save(&mut fixture.lib).is_err());
    assert_eq!(credentials::load_pin(&target.dir).unwrap(), b"replaced");
    let review = fixture.review();
    let verified = fixture.verify(Reply::Paired).unwrap();
    fixture.lib.mesh.link_changed(false);
    wait(|| fixture.review().owner.peer_id == "replacement");
    assert!(review.open(&Cancellation::default()).is_err());
    assert!(verified.save(&mut fixture.lib).is_err());
    assert_eq!(
        fs::read(fixture.lib.home().join("settings.json")).unwrap(),
        original
    );
    fixture
        .verify(Reply::Paired)
        .unwrap()
        .save(&mut fixture.lib)
        .unwrap();
    assert_eq!(credentials::load_pin(&target.dir).unwrap(), b"replaced");
    assert_eq!(
        binding(&fixture.lib.hosts.list()[0].endpoints[1]).unwrap(),
        Some((ProviderId::NetBird, "replacement"))
    );
}
