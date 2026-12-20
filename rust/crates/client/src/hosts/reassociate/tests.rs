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
        let parent = Path::new(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .nth(2)
            .unwrap()
            .join("target");
        fs::create_dir_all(&parent).unwrap();
        let root = parent.join(format!("route-review-{}-{name}", std::process::id()));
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
        let mut lib = Library::open(root.join("Artemis-Switch")).unwrap();
        let events = Arc::default();
        lib.mesh = mesh(Arc::clone(&events), None);
        wait(|| lib.mesh.status().online == 1);
        Self { root, lib, events }
    }

    fn review(&self) -> RouteReview {
        self.lib.target(0).unwrap().review_route(0, 1).unwrap()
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
        review.check_server(endpoint, response, pin, &cancel)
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
