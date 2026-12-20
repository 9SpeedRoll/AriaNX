#![cfg(not(target_os = "horizon"))]

#[path = "pair_loopback/host.rs"]
mod host;

use artemis_client::{
    control::{Endpoint, Transport},
    credentials,
    desktop::Desktop,
    pair::Cancellation,
};
use artemis_pairing::Identity;
use host::Scenario;
use std::thread::{self, JoinHandle};

fn start(scenario: Scenario) -> (Endpoint, JoinHandle<()>) {
    let server = Identity::generate().unwrap();
    let http = host::listen();
    let https = host::listen();
    let endpoint = Endpoint::direct(http.local_addr().unwrap().to_string().parse().unwrap());
    let worker = thread::spawn(move || host::serve(http, https, server, scenario));
    (endpoint, worker)
}

#[test]
fn pairs_over_loopback_then_requires_the_authenticated_leaf_for_apps() {
    let root = std::env::temp_dir().join(format!("aria-paired-{}", std::process::id()));
    std::fs::create_dir(&root).unwrap();
    let dir = root.join("host");
    let client = credentials::load_or_create(&dir).unwrap();
    let replacement = Box::new(Identity::generate().unwrap());
    let (endpoint, worker) = start(Scenario::RotateAfterApps(replacement));
    let token = Cancellation::default();
    let authenticated = |der: &[u8]| Desktop::paired(client.cert_pem(), client.key_pem(), der);
    let pin = endpoint
        .pair(
            &Desktop::plain(),
            &client,
            host::PIN,
            token.clone(),
            authenticated,
        )
        .unwrap();
    assert!(!token.cancel());
    credentials::save_pin(&dir, &pin).unwrap();
    drop(client);
    // The fixture checks that both serverinfo and applist still carry the
    // exact ID negotiated before the client was restarted.
    let reopened = credentials::load(&dir).unwrap();
    let backend = Desktop::paired(
        reopened.cert_pem(),
        reopened.key_pem(),
        &credentials::load_pin(&dir).unwrap(),
    )
    .unwrap();
    assert!(backend.identity_transport().unwrap().client_id().is_none());
    let connected = endpoint.connect(backend).unwrap();
    assert!(connected.info().paired);
    let apps = connected.apps().unwrap();
    assert_eq!(apps.len(), 1);
    assert_eq!(apps[0].id, 17);
    assert_eq!(apps[0].name, "Loopback Desktop");
    let error = connected.apps().unwrap_err();
    assert_eq!(
        error.downcast_ref(),
        Some(&artemis_transport::Error::CertificateRejected)
    );
    worker.join().unwrap();
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn cancellation_during_tls_confirmation_withholds_pin_and_unpairs() {
    let client = Identity::generate().unwrap();
    let token = Cancellation::default();
    let (endpoint, worker) = start(Scenario::CancelBeforeAck(token.clone()));
    let result = endpoint.pair(
        &Desktop::plain(),
        &client,
        host::PIN,
        token.clone(),
        |der| Desktop::paired(client.cert_pem(), client.key_pem(), der),
    );
    worker.join().unwrap();
    assert!(token.cancelled());
    assert_eq!(result.unwrap_err().to_string(), "Pairing cancelled");
}

#[path = "pair_loopback/forgotten.rs"]
mod forgotten;

#[test]
fn failed_pairing_cleans_up_only_the_attempting_installation() {
    let http = host::listen();
    let endpoint = Endpoint::direct(http.local_addr().unwrap().to_string().parse().unwrap());
    let one = Identity::generate().unwrap();
    let two = Identity::generate().unwrap();
    let reopened = Identity::from_pem(one.cert_pem(), one.key_pem()).unwrap();
    let worker = thread::spawn(move || host::reject(http));
    for identity in [&one, &two, &reopened] {
        assert!(endpoint
            .pair(
                &Desktop::plain(),
                identity,
                host::PIN,
                Cancellation::default(),
                |_| -> artemis_client::control::Result<Desktop> { panic!("rejected PIN") },
            )
            .is_err());
    }
    let removed = worker.join().unwrap();
    assert!(removed[0] != removed[1]);
    assert!(removed[0] == removed[2]);
}
