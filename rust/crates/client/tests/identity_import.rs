//! app/src/main.cpp copied the global legacy key folder on first run.
//! The Rust browser requires explicit consent per host and never adopts pins.
use artemis_client::{console::Console, credentials, hosts::Library};
use artemis_display::Action;
use artemis_host_ui::{keys::*, IdentitySource};
use artemis_pairing::Identity;
use std::{fs, path::Path};

#[test]
fn browser_import_requires_consent_and_still_needs_a_pin() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .unwrap()
        .join("target")
        .join(format!("identity-ui-{}", std::process::id()));
    fs::create_dir_all(root.parent().unwrap()).unwrap();
    fs::create_dir(&root).unwrap();
    let home = root.join("Artemis-Switch");
    let old = root.join("Moonlight-Switch");
    fs::create_dir_all(old.join("key")).unwrap();
    let id = Identity::generate().unwrap();
    fs::write(old.join("key/client.pem"), id.cert_pem()).unwrap();
    fs::write(old.join("key/key.pem"), id.key_pem()).unwrap();
    fs::write(old.join("key/server.der"), b"untrusted").unwrap();
    fs::write(
        old.join("settings.json"),
        r#"{"hosts":[{"address":"desk.invalid"},{"address":"studio.invalid"}]}"#,
    )
    .unwrap();
    artemis_migration::migrate(&root).unwrap();
    let lib = Library::open(&home).unwrap();
    let slot = |index: usize| {
        home.join("key")
            .join(lib.hosts.list()[index].credential_id())
    };
    let (first, second) = (slot(0), slot(1));
    assert!(lib.import_identity(0, IdentitySource::Artemis).is_err());
    assert!(lib.import_identity(2, IdentitySource::Moonlight).is_err());
    let mut ui = Console::new(lib);
    for button in [DOWN, R, UP, A, B] {
        assert!(ui.input(button).unwrap());
    }
    assert!(!home.join("key").exists());
    ui.input(A).unwrap();
    assert!(ui.render().contains("Moonlight-Switch"));
    assert!(!second.exists());
    ui.touch(Action::Confirm).unwrap();
    assert!(ui.take_action().is_none());
    assert!(!first.exists());
    assert!(!ui.library_mut().target(1).unwrap().has_pin().unwrap());
    let copy = credentials::load_or_create(&second).unwrap();
    assert!(copy.cert_pem() == id.cert_pem());
    assert!(copy.key_pem() == id.key_pem());
    assert!(fs::read(old.join("key/key.pem")).unwrap() == id.key_pem());
    assert!(!second.with_extension("import").exists());
    credentials::save_pin(&second, b"existing").unwrap();
    ui.input(A).unwrap();
    assert!(ui.input(A).is_err());
    assert_eq!(credentials::load_pin(&second).unwrap(), b"existing");
    assert!(credentials::load(&second).unwrap().key_pem() == id.key_pem());
    drop(ui);
    fs::remove_dir_all(root).unwrap();
}
