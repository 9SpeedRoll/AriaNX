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
    let home = root.join("AriaNX-Rust");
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
    for button in [DOWN, R, UP, A, DOWN, A, B] {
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

// Compare the full old trees, including unexpected files and empty directories.
fn snapshot(root: &Path) -> std::collections::BTreeMap<std::path::PathBuf, Option<Vec<u8>>> {
    let mut files = std::collections::BTreeMap::new();
    let mut dirs = vec![root.to_owned()];
    while let Some(dir) = dirs.pop() {
        for item in fs::read_dir(dir).unwrap() {
            let path = item.unwrap().path();
            if path.is_dir() {
                dirs.push(path.clone());
                files.insert(path, None);
            } else {
                files.insert(path.clone(), Some(fs::read(path).unwrap()));
            }
        }
    }
    files
}

#[test]
fn side_by_side_startup_import_and_subsequent_saves_leave_all_old_clients_untouched() {
    let identity = Identity::generate().unwrap();
    for (index, source) in IdentitySource::ALL.iter().enumerate() {
        let root =
            std::env::temp_dir().join(format!("aria-isolated-{}-{index}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let home = root.join("AriaNX-Rust");
        fs::create_dir(&home).unwrap();
        fs::write(home.join("AriaNX-Rust.nro"), b"new binary").unwrap();
        for old in IdentitySource::ALL {
            let dir = root.join(old.directory());
            fs::create_dir_all(dir.join("key")).unwrap();
            fs::write(dir.join("settings.json"), format!(
                r#"{{"settings":{{"app_locale":"fr","remote_access_auto_connect":true,"remote_access_provider":2,
                      "netbird_setup_key":"legacy-key","netbird_config_path":"legacy.json",
                      "tailscale_hostname":"other-device",
                      "wireguard_config_path":"legacy.conf","tailscale_auth_key_path":"legacy.key"}},"hosts":[{{"hostname":"{}","address":"desk.invalid"}}]}}"#,
                old.directory()
            )).unwrap();
            fs::write(
                dir.join("artemis_profiles.json"),
                r#"{"profiles":[{"id":"imported","name":"Old"}]}"#,
            )
            .unwrap();
            fs::write(
                dir.join("artemis_motion.json"),
                r#"{"allow_gamepad_motion_sensors":true}"#,
            )
            .unwrap();
            fs::write(dir.join("key/key.pem"), identity.key_pem()).unwrap();
            fs::write(dir.join("key/client.pem"), identity.cert_pem()).unwrap();
            fs::write(dir.join("key/server.der"), b"old pin").unwrap();
            fs::write(dir.join("wg0.conf"), b"private").unwrap();
        }
        let originals = || IdentitySource::ALL.map(|old| snapshot(&root.join(old.directory())));
        let before = originals();
        let mut ui = Console::with_locale(Library::open(&home).unwrap(), "en-US".into());
        assert!(ui.library_mut().hosts.list().is_empty());
        assert!(ui.library_mut().profiles.get("imported").is_none());
        assert_eq!(ui.catalog().unwrap().code(), "en-US");
        assert!(!home.join("profile.json").exists());
        assert!(!home.join("key").exists());
        assert!(originals() == before);

        // Use the same R and touchscreen routes as the Switch browser.
        let page = ui.page();
        assert_eq!(page.title, "AriaNX-Rust");
        assert_eq!(page.tabs[3], "Import settings");
        ui.touch(Action::Tab(3)).unwrap();
        assert_eq!(ui.page().rows[index].label, source.directory());
        ui.touch(Action::Activate(index)).unwrap();
        assert!(ui
            .page()
            .confirmation
            .unwrap()
            .message
            .contains(source.directory()));
        ui.input(B).unwrap();
        ui.input(B).unwrap();
        assert!(!home.join("settings.json").exists());
        assert!(originals() == before);
        ui.input(R).unwrap();
        ui.touch(Action::Activate(index)).unwrap();
        ui.touch(Action::Confirm).unwrap();
        assert_eq!(
            ui.library_mut().hosts.list()[0].hostname,
            source.directory()
        );
        assert_eq!(ui.catalog().unwrap().code(), "fr");
        assert!(ui.library_mut().settings.stream.forward_motion);
        let settings = &ui.library_mut().settings.global;
        assert!(!settings.remote_access_auto_connect);
        assert_eq!(settings.remote_access_provider, 0);
        assert!(settings.netbird_setup_key.is_empty());
        assert!(settings.netbird_config_path.is_empty());
        assert!(settings.wireguard_config_path.is_empty());
        assert!(settings.tailscale_auth_key_path.is_empty());
        assert_eq!(settings.tailscale_hostname, "arianx-rust");
        assert!(!fs::read_to_string(home.join("settings.json"))
            .unwrap()
            .contains("legacy-key"));
        assert_eq!(ui.library_mut().profiles.active().unwrap().id, "imported");
        assert!(!home.join("wg0.conf").exists());
        assert!(!home.join("key").exists());
        assert!(!ui.library_mut().target(0).unwrap().has_pin().unwrap());
        assert!(originals() == before);

        // Only the separate per-host consent copies the client key.
        ui.input(R).unwrap();
        ui.touch(Action::Activate(6)).unwrap(); // Import identity
        ui.touch(Action::Activate(index)).unwrap();
        ui.touch(Action::Confirm).unwrap();
        let lib = ui.library_mut();
        let slot = home.join("key").join(lib.hosts.list()[0].credential_id());
        assert!(credentials::load(&slot).unwrap().key_pem() == identity.key_pem());
        assert!(!lib.target(0).unwrap().has_pin().unwrap());
        credentials::save_pin(&slot, b"new pin").unwrap();
        lib.settings.global.app_locale = "de".into();
        lib.rename(0, "New host").unwrap();
        assert!(lib.profiles.rename("imported", "New profile"));
        lib.profiles.save(&home).unwrap();
        drop(ui);

        let saved = snapshot(&home);
        assert_eq!(
            artemis_migration::import_into_empty(&root, artemis_migration::Source::Moonlight)
                .unwrap(),
            artemis_migration::Migration::AlreadyConfigured
        );
        assert!(snapshot(&home) == saved);
        let reopened = Library::open(&home).unwrap();
        assert_eq!(reopened.settings.global.app_locale, "de");
        assert_eq!(reopened.hosts.list()[0].hostname, "New host");
        assert_eq!(reopened.profiles.active().unwrap().name, "New profile");
        assert_eq!(credentials::load_pin(&slot).unwrap(), b"new pin");
        assert_eq!(
            fs::read(home.join("AriaNX-Rust.nro")).unwrap(),
            b"new binary"
        );
        drop(reopened);
        assert!(originals() == before);
        fs::remove_dir_all(root).unwrap();
    }
}
