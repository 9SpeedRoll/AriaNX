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
fn discovered_vpn_address_requires_matching_peer_and_existing_certificate() {
    let mut f = Fixture::new("select-pinned");
    let dir = f.identity();
    let routes = f.lib.mesh.routes();
    let mut candidate = routes
        .discover(None, &Cancellation::default())
        .unwrap()
        .pop()
        .unwrap();
    candidate.target_address = "192.0.2.80:50000".into();
    let select = |c| routes.selected_route(c, &f.lib.hosts, f.lib.home());
    assert!(select(&candidate).is_err());
    credentials::save_pin(&dir, b"existing").unwrap();
    let mut other = candidate.clone();
    other.peer_id = "replacement".into();
    assert!(select(&other).is_err());
    let review = select(&candidate).unwrap().unwrap();
    assert!(!review.pair());
    let cancel = Cancellation::default();
    let endpoint = review.open(&cancel).unwrap();
    let verified = review
        .check_server(
            endpoint,
            Reply::Paired,
            b"existing".to_vec(),
            b"fixture-client",
            &cancel,
        )
        .unwrap();
    verified.save(&mut f.lib).unwrap();
    let saved = &f.lib.hosts.list()[0];
    assert_eq!(f.lib.hosts.list().len(), 1);
    assert_eq!(
        binding(&saved.endpoints[1]).unwrap(),
        Some((ProviderId::NetBird, "stable"))
    );
    assert_eq!(credentials::load_pin(&dir).unwrap(), b"existing");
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
        ("installed", Some("new-pin")),
        ("replaced", Some("other-pin")),
    ] {
        let mut f = Fixture::new(name);
        let dir = f.interrupt(true);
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

    let mut f = Fixture::new("certificate-id");
    let dir = f.lib.target(0).unwrap().dir;
    let client = credentials::load_or_create(&dir).unwrap();
    let pem = client.cert_pem();
    let pin = CertificateDer::from_pem_slice(pem).unwrap();
    let mut verified = f.verify(Reply::Paired).unwrap();
    verified.pin = pin.to_vec();
    f.interrupt_save(verified, true);

    for _ in 0..2 {
        let reopened = Library::open(f.lib.home()).unwrap();
        let target = reopened.target(0).unwrap();
        let backend = target.authenticated(&Cancellation::default()).unwrap();
        assert_eq!(backend.client_id(), Some(credentials::client_id(pem)));
        assert_eq!(credentials::load_pin(&dir).unwrap(), pin.as_ref());
        assert!(!dir.join(PENDING).exists());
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
    retyped[0] ^= 1;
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
fn connect_stops_before_a_new_vpn_peer_and_requires_review_only_for_changes() {
    let fixture = Fixture::new("connect-review");
    let mut target = fixture.lib.target(0).unwrap();
    target.host.endpoints[1].priority = -1;
    for changed in [false, true] {
        if changed {
            let extra = &mut target.host.endpoints[1].extra;
            extra.insert(
                "provider_id".into(),
                ProviderId::NetBird.runtime_id().into(),
            );
            extra.insert("peer_id".into(), "previous".into());
        }
        for pinned in [false, true] {
            let error = target
                .attempt_routes(
                    &Cancellation::default(),
                    pinned,
                    true,
                    |_, _| -> Result<()> { panic!("review must precede dialing") },
                )
                .unwrap_err();
            let review = target.pending_review(0, error.as_ref()).unwrap().unwrap();
            assert_eq!(review.endpoint, 1);
            assert_eq!(review.changed_peer().unwrap(), changed);
            assert!(review.pair());
        }
    }
    assert_eq!(*fixture.events.lock().unwrap(), ["start"]);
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
fn address_edits_preserve_verified_peer_pin_and_favorites() {
    use artemis_host_ui::EndpointAction::*;
    let mut f = Fixture::new("address-edit");
    let before = f.lib.target(0).unwrap();
    credentials::load_or_create(&before.dir).unwrap();
    f.verify(Reply::Paired).unwrap().save(&mut f.lib).unwrap();
    f.lib.change_endpoint(0, 1, Label, "Away").unwrap();
    f.lib.change_endpoint(0, 1, Up, "").unwrap();
    assert!(f.lib.change_endpoint(0, 0, Edit, "pc.example").is_err());
    let loaded = Library::open(f.lib.home()).unwrap();
    let saved = loaded.target(0).unwrap();
    assert_eq!(saved.dir, before.dir);
    assert_eq!(saved.host.favorites, before.host.favorites);
    assert_eq!(credentials::load_pin(&saved.dir).unwrap(), b"new-pin");
    let route = saved.single_endpoint(0).unwrap();
    assert_eq!(route.host.endpoints.len(), 1);
    let endpoint = &route.host.endpoints[0];
    assert_eq!(endpoint.label, "Away");
    assert_eq!(endpoint.extra["custom"], 42);
    assert_eq!(
        binding(endpoint).unwrap(),
        Some((ProviderId::NetBird, "stable"))
    );
    let cancel = Cancellation::default();
    cancel.cancel();
    assert!(route
        .route_attempts(&cancel, false, |_, _| -> Result<()> {
            panic!("cancelled route attempted")
        })
        .is_err());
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

#[test]
fn adding_a_vpn_address_needs_the_selected_hosts_pin_and_preserves_its_lan() {
    use artemis_host_ui::EndpointAction::{Add, Remove};
    let mut f = Fixture::new("alternate-verified");
    f.lib.change_endpoint(0, 1, Remove, "").unwrap();
    let address = "192.0.2.80:50000";
    let before = f.lib.hosts.clone();
    assert!(f
        .lib
        .target(0)
        .unwrap()
        .alternate(0, address.parse().unwrap())
        .is_err());
    assert!(f.lib.change_endpoint(0, 0, Add, address).is_err());
    let dir = f.identity();
    credentials::save_pin(&dir, b"existing").unwrap();
    let cancel = Cancellation::default();
    let check = |response| {
        let review = f.lib.target(0)?.alternate(0, address.parse()?)?;
        let endpoint = review.open(&cancel)?;
        review.check_server(
            endpoint,
            response,
            b"existing".to_vec(),
            b"fixture-client",
            &cancel,
        )
    };
    assert!(check(Reply::PinMismatch).is_err());
    assert_eq!(f.lib.hosts, before);
    let verified = check(Reply::Paired).unwrap();
    verified.save_alternate(&mut f.lib, 0, Add).unwrap();
    let saved = &f.lib.hosts.list()[0];
    assert_eq!(saved.endpoints[0], before.list()[0].endpoints[0]);
    assert_eq!(
        binding(&saved.endpoints[1]).unwrap(),
        Some((ProviderId::NetBird, "stable"))
    );
}
