//! AddHostTab first obtains a verified pairing, then saves the selected host.
//! Deleting a saved row deliberately keeps pins. Revocation or certificate
//! replacement must require confirmation, even with no selected host row.
use super::host;
use artemis_client::{console::Console, credentials, hosts::Library};
use artemis_host_ui::keys::*;
use artemis_library::Host;
use artemis_pairing::Identity;
use rustls::pki_types::{pem::PemObject, CertificateDer};
use std::{
    fs,
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
enum Case {
    Saved,
    Cancel,
    CancelPin,
    Reappeared,
    Restored,
    ChangedLink,
    RaceAtReview,
    RaceBeforeSave,
    Revoked,
    Rotated,
}

fn wait(ui: &mut Console) {
    let until = Instant::now() + Duration::from_secs(15);
    // Receipt of the server certificate redraws the progress indicator
    // before the authenticated final reply can be saved.
    while !ui.poll() || ui.pairing().is_some_and(|(_, pin)| pin.is_empty()) {
        assert!(Instant::now() < until, "pairing worker did not finish");
        thread::sleep(Duration::from_millis(5));
    }
}

fn cert(id: &Identity) -> CertificateDer<'static> {
    CertificateDer::from_pem_slice(id.cert_pem()).unwrap()
}

#[test]
fn forgotten_host_requires_consent_and_keeps_raced_pins() {
    let original = Identity::generate().unwrap();
    let replacement = Identity::generate().unwrap();
    let root = std::env::temp_dir().join(format!("artemis-forgotten-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    for case in [
        Case::Saved,
        Case::Cancel,
        Case::CancelPin,
        Case::Reappeared,
        Case::Restored,
        Case::ChangedLink,
        Case::RaceAtReview,
        Case::RaceBeforeSave,
        Case::Revoked,
        Case::Rotated,
    ] {
        let home = root.join(format!("{case:?}"));
        let mut lib = Library::open(&home).unwrap();
        let http = host::listen();
        let https = host::listen();
        let address = http.local_addr().unwrap().to_string();
        let host = Host {
            address: address.clone(),
            ..Default::default()
        };
        lib.remember(host).unwrap();
        let dir = home.join("key").join(lib.hosts.list()[0].credential_id());
        let identity = credentials::load_or_create(&dir).unwrap();
        credentials::save_pin(&dir, &cert(&original)).unwrap();
        if case != Case::Saved {
            lib.forget(0).unwrap();
        }
        let mut ui = Console::with_locale(lib, "en-US".into());
        let rotated = matches!(
            case,
            Case::Rotated | Case::RaceBeforeSave | Case::ChangedLink
        );
        let server = if rotated { &replacement } else { &original };
        thread::scope(|scope| {
            let (tx, rx) = mpsc::channel();
            let task = scope.spawn(|| {
                host::serve_forgotten(
                    http,
                    https,
                    server,
                    identity.cert_pem(),
                    rotated,
                    case == Case::Restored,
                    case == Case::Revoked,
                    rx,
                )
            });
            ui.input(X).unwrap();
            ui.take_action().unwrap();
            ui.text(Some(&address)).unwrap();
            wait(&mut ui);
            wait(&mut ui);
            if case == Case::Saved {
                assert!(ui.page().confirmation.unwrap().accept.contains("Retry"));
                assert!(ui.render_text(false).contains("Pairing required"));
                return;
            }
            let prompt = ui.page().confirmation.unwrap().message;
            assert!(
                prompt.contains(&address)
                    && prompt.contains("certificate")
                    && prompt.contains("PIN")
            );
            assert!(ui.library_mut().hosts.list().is_empty());
            assert_eq!(
                credentials::load_pin(&dir).unwrap(),
                cert(&original).as_ref()
            );
            match case {
                Case::Cancel => {
                    ui.input(B).unwrap();
                    assert!(ui.page().confirmation.is_none());
                    return;
                }
                Case::Reappeared => {
                    ui.library_mut()
                        .remember(Host {
                            address: address.clone(),
                            hostname: "Already saved".into(),
                            ..Default::default()
                        })
                        .unwrap();
                    assert!(ui.input(A).is_err());
                    return;
                }
                Case::RaceAtReview => {
                    credentials::save_pin(&dir, b"intervening pin").unwrap();
                    assert!(ui.input(A).is_err());
                    return;
                }
                _ => {}
            }
            ui.touch(artemis_display::Action::Confirm).unwrap();
            if case == Case::CancelPin {
                ui.input(B).unwrap();
                drop(tx);
                wait(&mut ui);
                return;
            }
            tx.send(String::new()).unwrap();
            if case == Case::Restored {
                task.join().unwrap();
                wait(&mut ui);
                assert!(ui.pairing().is_none());
                return;
            }
            host::wait_for(&mut ui, |u| u.pairing().is_some());
            let (_, pin) = ui.pairing().unwrap();
            assert!(pin.len() == 4 && pin.bytes().all(|c| c.is_ascii_digit()));
            tx.send(pin.to_owned()).unwrap();
            task.join().unwrap();
            if case == Case::ChangedLink {
                ui.network([10, 0, 0, 7], [255, 255, 255, 0]);
                wait(&mut ui); // consume the invalidation, then drain the worker
            }
            if case == Case::RaceBeforeSave {
                credentials::save_pin(&dir, b"intervening pin").unwrap();
            }
            wait(&mut ui);
        });
        let saved = Library::open(&home).unwrap();
        let pin = credentials::load_pin(&dir).unwrap();
        match case {
            Case::Rotated | Case::Revoked => {
                assert_eq!(saved.hosts.list().len(), 1, "{}", ui.render_text(false));
                assert_eq!(saved.hosts.list()[0].address, address);
                assert_eq!(saved.hosts.list()[0].hostname, "Fixture");
                assert_eq!(pin, cert(server).as_ref());
            }
            Case::Saved | Case::Reappeared => {
                assert_eq!(saved.hosts.list().len(), 1);
                if case == Case::Reappeared {
                    assert_eq!(saved.hosts.list()[0].hostname, "Already saved");
                }
                assert_eq!(pin, cert(&original).as_ref());
            }
            Case::RaceAtReview | Case::RaceBeforeSave => {
                assert!(saved.hosts.list().is_empty());
                assert_eq!(pin, b"intervening pin");
            }
            Case::Restored | Case::Cancel | Case::CancelPin | Case::ChangedLink => {
                if case == Case::Restored {
                    assert!(ui.render_text(false).contains("already paired"));
                }
                assert!(saved.hosts.list().is_empty());
                assert_eq!(pin, cert(&original).as_ref());
            }
        }
        assert_eq!(
            credentials::load(&dir).unwrap().cert_pem(),
            identity.cert_pem()
        );
    }
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn changed_link_cannot_publish_a_new_or_replacement_pin_after_server_acceptance() {
    let original = Identity::generate().unwrap();
    let server = Identity::generate().unwrap();
    let root = std::env::temp_dir().join(format!("artemis-link-pair-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    for adding in [true, false] {
        let home = root.join(if adding { "new" } else { "repair" });
        let mut lib = Library::open(&home).unwrap();
        let http = host::listen();
        let https = host::listen();
        let address = http.local_addr().unwrap().to_string();
        let host = Host {
            address: address.clone(),
            ..Default::default()
        };
        let dir = home.join("key").join(host.credential_id());
        if !adding {
            lib.remember(host).unwrap();
            credentials::load_or_create(&dir).unwrap();
            credentials::save_pin(&dir, &cert(&original)).unwrap();
        }
        let mut ui = Console::with_locale(lib, "en-US".into());
        thread::scope(|scope| {
            let (tx, rx) = mpsc::channel();
            let previous = (!adding).then(|| cert(&credentials::load(&dir).unwrap()));
            let task = scope.spawn(|| host::serve_add_or_pair(http, https, &server, previous, rx));
            if adding {
                ui.input(X).unwrap();
                ui.take_action().unwrap();
                ui.text(Some(&address)).unwrap();
                wait(&mut ui);
            } else {
                for key in [R, DOWN, DOWN, DOWN, A, A] {
                    ui.input(key).unwrap();
                }
            }
            host::wait_for(&mut ui, |u| u.pairing().is_some());
            let (_, pin) = ui.pairing().unwrap();
            assert!(pin.len() == 4 && pin.bytes().all(|c| c.is_ascii_digit()));
            tx.send(pin.to_owned()).unwrap();
            task.join().unwrap();
            ui.network([10, 0, 0, 1], [255, 255, 255, 0]);
            wait(&mut ui);
            wait(&mut ui);
        });
        assert!(ui.take_action().is_none());
        let saved = Library::open(&home).unwrap();
        if adding {
            assert!(saved.hosts.list().is_empty());
            assert!(!credentials::has_pin(&dir).unwrap());
        } else {
            assert_eq!(saved.hosts.list().len(), 1);
            assert_eq!(
                credentials::load_pin(&dir).unwrap(),
                cert(&original).as_ref()
            );
        }
    }
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn pair_again_never_unpairs_a_healthy_host_or_an_interrupted_handshake() {
    let server = Identity::generate().unwrap();
    let root = std::env::temp_dir().join(format!("aria-check-pair-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    for disconnect in [false, true] {
        let home = root.join(disconnect.to_string());
        let mut lib = Library::open(&home).unwrap();
        let http = host::listen();
        let https = host::listen();
        lib.remember(Host {
            address: http.local_addr().unwrap().to_string(),
            ..Default::default()
        })
        .unwrap();
        let dir = home.join("key").join(lib.hosts.list()[0].credential_id());
        let identity = credentials::load_or_create(&dir).unwrap();
        credentials::save_pin(&dir, &cert(&server)).unwrap();
        let target = lib.target(0).unwrap();
        thread::scope(|scope| {
            let attempt = scope.spawn(move || target.pair_again(host::PIN, Default::default()));
            host::guard_repair(http, https, &server, &identity, disconnect, || {
                attempt.is_finished()
            });
            let error = attempt.join().unwrap().unwrap_err();
            assert_eq!(error.to_string().contains("already paired"), !disconnect);
        });
        assert_eq!(credentials::load_pin(&dir).unwrap(), cert(&server).as_ref());
        assert!(credentials::load(&dir).unwrap().cert_pem() == identity.cert_pem());
    }
    fs::remove_dir_all(root).unwrap();
}
