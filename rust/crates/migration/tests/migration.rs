use artemis_library::HostLibrary;
use artemis_migration::{import_identity, import_identity_for_host, migrate, Migration, Source};
use artemis_pairing::Identity;
use artemis_settings::{ProfileStore, Settings, MAX_SETTINGS_BYTES};
use serde_json::json;
use std::{fs, io::ErrorKind, path::PathBuf, sync::OnceLock};

struct Tree {
    root: PathBuf,
    old: PathBuf,
    new: PathBuf,
}

impl Tree {
    fn new(name: &str) -> Self {
        let parent = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .nth(2)
            .unwrap()
            .join("target");
        fs::create_dir_all(&parent).unwrap();
        let root = parent.join(format!("migration-{}-{name}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let old = root.join("Moonlight-Switch");
        let new = root.join("AriaNX-Rust");
        fs::create_dir(&old).unwrap();
        Self { root, old, new }
    }
}

impl Drop for Tree {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.root).unwrap();
    }
}

fn client() -> &'static Identity {
    static CLIENT: OnceLock<Identity> = OnceLock::new();
    CLIENT.get_or_init(|| Identity::generate().unwrap())
}

#[test]
fn cpp_layout_matches_the_original_files_and_rust_decoders() {
    let tree = Tree::new("parity");
    let mac = "12:34:56:78:9A:BC";
    let settings = json!({
        "hosts":[
            {"hostname":"Desk", "address":"lan", "remoteAddress":"remote", "mac":mac,
             "favorites":[{"id":23,"name":"Desktop"}]},
            {"hostname":"Desk", "mac":mac,
             "endpoints":[{"label":"VPN","address":"vpn","priority":3}]}
        ],
        "mapping_layouts":[{"title":"Custom","mapping":{"2":"3"}}],
        "settings":{"app_locale":"fr","bitrate":9600,"stream_volume":82},
        "unknown_field":{"preserved":true}
    });
    let profiles = json!({
        "schema_version":14,
        "profiles":[{"id":"wide","name":"Custom","bitrate_kbps":12000}],
        "active_profile_id":"wide","host_profile":{(mac):"wide"}
    });
    let files = [
        ("settings.json", settings.to_string()),
        ("profile.json", profiles.to_string()),
        (
            "artemis_profiles.json",
            r#"{"profiles":[{"id":"shadowed"}]}"#.to_string(),
        ),
        (
            "artemis_motion.json",
            r#"{"allow_gamepad_motion_sensors":true}"#.to_string(),
        ),
    ];
    for (name, bytes) in &files {
        fs::write(tree.old.join(name), bytes).unwrap();
    }
    fs::create_dir(tree.old.join("key")).unwrap();
    fs::write(tree.old.join("key/server.der"), b"untrusted").unwrap();
    fs::write(tree.old.join("wg0.conf"), b"ignored").unwrap();

    let before = Settings::load(&tree.old).unwrap();
    let library = HostLibrary::from_settings(&before).unwrap();
    let store = ProfileStore::load(&tree.old).unwrap();
    let Migration::Copied {
        files: copied,
        hosts,
    } = migrate(&tree.root).unwrap()
    else {
        panic!("expected a fresh migration");
    };
    assert_eq!((hosts, copied.len()), (1, files.len() - 1));
    assert!(!copied.contains(&"artemis_profiles.json"));
    let after = Settings::load(&tree.new).unwrap();
    assert_eq!(before.snapshot(), after.snapshot());
    assert_eq!(after.stream.volume, 82);
    assert!(after.stream.forward_motion);
    assert_eq!(after.mapping_layouts, before.mapping_layouts);
    assert_eq!(HostLibrary::from_settings(&after).unwrap(), library);
    let host = &library.list()[0];
    assert_eq!(host.connection_addresses(), ["lan", "remote", "vpn"]);
    assert!(host.is_favorite(23));
    assert_eq!(ProfileStore::load(&tree.new).unwrap(), store);
    assert_eq!(
        store.selected_for_host(host.profile_key("")).unwrap().id,
        "wide"
    );
    for (name, expected) in &files {
        assert_eq!(fs::read_to_string(tree.old.join(name)).unwrap(), *expected);
        if *name == "artemis_profiles.json" {
            assert!(!tree.new.join(name).exists());
        } else {
            assert_eq!(fs::read_to_string(tree.new.join(name)).unwrap(), *expected);
        }
    }
    assert_eq!(fs::read_dir(&tree.new).unwrap().count(), copied.len());
    assert_eq!(migrate(&tree.root).unwrap(), Migration::AlreadyConfigured);
}

#[test]
fn existing_settings_win_even_if_legacy_is_unreadable() {
    let tree = Tree::new("gate");
    assert_eq!(migrate(&tree.root).unwrap(), Migration::NoLegacySettings);
    assert!(!tree.new.exists());
    fs::create_dir(&tree.new).unwrap();
    fs::write(tree.new.join("settings.json"), b"current").unwrap();
    fs::write(tree.old.join("settings.json"), b"broken").unwrap();
    fs::write(tree.old.join("profile.json"), b"{}").unwrap();
    assert_eq!(migrate(&tree.root).unwrap(), Migration::AlreadyConfigured);
    assert_eq!(
        fs::read(tree.new.join("settings.json")).unwrap(),
        b"current"
    );
    assert!(!tree.new.join("profile.json").exists());
}

#[test]
fn existing_fallback_and_sidecars_are_never_shadowed() {
    let tree = Tree::new("fallback");
    fs::create_dir(&tree.new).unwrap();
    fs::write(tree.old.join("settings.json"), "{}").unwrap();
    fs::write(
        tree.old.join("profile.json"),
        r#"{"profiles":[{"id":"old"}]}"#,
    )
    .unwrap();
    fs::write(tree.old.join("artemis_motion.json"), "{}").unwrap();
    fs::write(tree.new.join("artemis_motion.json"), r#"{"keep":true}"#).unwrap();
    fs::write(tree.new.join("artemis_profiles.json"), r#"{"profiles":[]}"#).unwrap();
    migrate(&tree.root).unwrap();
    assert!(!tree.new.join("profile.json").exists());
    assert!(ProfileStore::load(&tree.new).unwrap().list().is_empty());
    assert_eq!(
        fs::read_to_string(tree.new.join("artemis_motion.json")).unwrap(),
        r#"{"keep":true}"#
    );
}

#[test]
fn fallback_does_not_generate_a_profile_file_in_the_source() {
    let tree = Tree::new("legacy");
    fs::write(tree.old.join("settings.json"), "{}").unwrap();
    fs::write(
        tree.old.join("artemis_profiles.json"),
        r#"{"profiles":[{"id":"old"}]}"#,
    )
    .unwrap();
    let Migration::Copied { files, .. } = migrate(&tree.root).unwrap() else {
        panic!()
    };
    assert!(files.contains(&"profile.json"));
    let primary = fs::read(tree.new.join("profile.json")).unwrap();
    assert_eq!(
        ProfileStore::load(&tree.new).unwrap().active().unwrap().id,
        "old"
    );
    assert_eq!(fs::read(tree.new.join("profile.json")).unwrap(), primary);
    assert!(!tree.old.join("profile.json").exists());
}

#[test]
fn primary_profiles_take_precedence_over_an_unreadable_fallback() {
    let tree = Tree::new("primary");
    let primary = br#"{"profiles":[{"id":"desk","unknown":"keep"}],"host_profile":{"pc":"desk"}}"#;
    fs::write(tree.old.join("settings.json"), "{}").unwrap();
    fs::write(tree.old.join("profile.json"), primary).unwrap();
    fs::create_dir(tree.old.join("artemis_profiles.json")).unwrap();
    migrate(&tree.root).unwrap();
    let store = ProfileStore::load(&tree.new).unwrap();
    assert_eq!(store.selected_for_host("pc").unwrap().id, "desk");
    assert_eq!(fs::read(tree.new.join("profile.json")).unwrap(), primary);
    assert!(!tree.new.join("artemis_profiles.json").exists());
    assert!(tree.old.join("artemis_profiles.json").is_dir());
}

#[test]
fn oversized_normalized_fallback_cannot_publish_a_broken_installation() {
    let tree = Tree::new("expanded-fallback");
    fs::create_dir(&tree.new).unwrap();
    fs::write(tree.new.join("AriaNX-Rust.nro"), b"existing").unwrap();
    fs::write(tree.old.join("settings.json"), "{}").unwrap();
    fs::write(tree.old.join("artemis_motion.json"), "{}").unwrap();
    let fallback = tree.old.join("artemis_profiles.json");
    let compact =
        json!({"profiles":[{"id":"old", "name":"a".repeat(MAX_SETTINGS_BYTES - 256)}]}).to_string();
    assert!(compact.len() < MAX_SETTINGS_BYTES);
    fs::write(&fallback, &compact).unwrap();
    let import = || artemis_migration::import_into_empty(&tree.root, Source::Moonlight);
    assert_eq!(import().unwrap_err().kind(), ErrorKind::InvalidData);
    assert_eq!(fs::read_dir(&tree.new).unwrap().count(), 1);
    assert_eq!(
        fs::read(tree.new.join("AriaNX-Rust.nro")).unwrap(),
        b"existing"
    );
    assert_eq!(fs::read_to_string(&fallback).unwrap(), compact);
    assert!(!tree.old.join("profile.json").exists());
    fs::write(&fallback, r#"{"profiles":[]}"#).unwrap();
    assert!(matches!(import(), Ok(Migration::Copied { .. })));
    assert!(tree.new.join("profile.json").is_file());
    assert!(ProfileStore::load(&tree.new).unwrap().list().is_empty());
}

#[test]
fn settings_without_profiles_publish_defaults_in_the_same_import() {
    let tree = Tree::new("preset");
    fs::write(tree.old.join("settings.json"), "{}").unwrap();
    migrate(&tree.root).unwrap();
    assert!(tree.new.join("profile.json").is_file());
    assert!(!ProfileStore::load(&tree.new).unwrap().list().is_empty());
    assert!(!tree.old.join("profile.json").exists());
}

#[test]
fn reject_malformed_and_oversized_inputs_before_copying() {
    let tree = Tree::new("invalid");
    let path = tree.old.join("settings.json");
    for bad in [
        b"not JSON".as_slice(),
        br#"{"hosts":[{"favorites":"broken"}]}"#,
    ] {
        fs::write(&path, bad).unwrap();
        assert!(migrate(&tree.root).is_err());
        assert!(!tree.new.exists());
    }
    fs::File::create(&path)
        .unwrap()
        .set_len(MAX_SETTINGS_BYTES as u64 + 1)
        .unwrap();
    assert!(migrate(&tree.root).is_err());
    fs::write(&path, "{}").unwrap();
    fs::write(tree.old.join("profile.json"), r#"{"profiles":false}"#).unwrap();
    assert!(migrate(&tree.root).is_err());
    assert!(!tree.new.exists());
}

#[test]
fn validated_identity_never_imports_a_pin_or_overwrites_an_existing_slot() {
    let tree = Tree::new("identity");
    fs::write(
        tree.old.join("settings.json"),
        r#"{"hosts":[{"address":"desk"},{"address":"office:47989"}]}"#,
    )
    .unwrap();
    migrate(&tree.root).unwrap();
    let library = HostLibrary::from_settings(&Settings::load(&tree.new).unwrap()).unwrap();
    for (dir, source, slot) in [
        (&tree.old, Source::Moonlight, "desk"),
        (
            &tree.root.join("Artemis-Switch"),
            Source::Artemis,
            "office:47989",
        ),
    ] {
        let key = dir.join("key");
        fs::create_dir_all(&key).unwrap();
        fs::write(key.join("client.pem"), client().cert_pem()).unwrap();
        fs::write(key.join("key.pem"), client().key_pem()).unwrap();
        fs::write(key.join("server.der"), b"untrusted").unwrap();
        let path = import_identity(&tree.root, source, slot).unwrap();
        let host = library
            .list()
            .iter()
            .find(|h| h.preferred_address() == slot)
            .unwrap();
        assert_eq!(path, tree.new.join("key").join(host.credential_id()));
        assert_eq!(fs::read_dir(&path).unwrap().count(), 2);
        assert!(!path.join("server.der").exists());
        let identity = Identity::from_pem(
            &fs::read(path.join("client.pem")).unwrap(),
            &fs::read(path.join("key.pem")).unwrap(),
        )
        .unwrap();
        assert!(identity.key_pem() == client().key_pem());
        assert!(fs::read(key.join("key.pem")).unwrap() == client().key_pem());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(path.join("key.pem"))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o077,
                0
            );
        }
        fs::write(path.join("server.der"), b"existing").unwrap();
        assert_eq!(
            import_identity(&tree.root, source, slot)
                .unwrap_err()
                .kind(),
            ErrorKind::AlreadyExists
        );
        assert_eq!(fs::read(path.join("server.der")).unwrap(), b"existing");
    }
}

#[test]
fn changed_route_and_interrupted_import_cannot_redirect_or_publish_a_private_key() {
    let tree = Tree::new("staged");
    let keys = tree.old.join("key");
    fs::create_dir_all(&keys).unwrap();
    fs::write(keys.join("client.pem"), client().cert_pem()).unwrap();
    fs::write(keys.join("key.pem"), client().key_pem()).unwrap();
    fs::create_dir(&tree.new).unwrap();
    let settings = tree.new.join("settings.json");
    let original = r#"{"hosts":[{"address":"desk"}]}"#;
    fs::write(&settings, original).unwrap();
    let library = HostLibrary::from_settings(&Settings::load(&tree.new).unwrap()).unwrap();
    let selected = &library.list()[0];
    let slot = tree.new.join("key").join(selected.credential_id());
    let attempt = || import_identity_for_host(&tree.root, Source::Moonlight, selected);
    for changed in [
        json!({"hosts":[{"address":"desk","artemis_credential_id":"c".repeat(64)}]}),
        json!({"hosts":[{"address":"desk","remoteAddress":"changed"}]}),
    ] {
        fs::write(&settings, changed.to_string()).unwrap();
        assert_eq!(attempt().unwrap_err().kind(), ErrorKind::InvalidInput);
        assert!(!tree.new.join("key").exists());
    }
    fs::write(&settings, original).unwrap();
    let staging = slot.with_extension("import");
    fs::create_dir_all(&staging).unwrap();
    fs::write(staging.join("key.pem"), b"unfinished").unwrap();
    assert_eq!(attempt().unwrap_err().kind(), ErrorKind::AlreadyExists);
    assert!(!slot.exists());
    assert_eq!(fs::read(staging.join("key.pem")).unwrap(), b"unfinished");
    assert!(!staging.join("client.pem").exists());
    assert!(fs::read(keys.join("key.pem")).unwrap() == client().key_pem());
}

#[test]
fn malformed_mismatched_and_incomplete_pem_pairs_create_no_slot() {
    let tree = Tree::new("badkey");
    fs::create_dir(&tree.new).unwrap();
    fs::write(
        tree.new.join("settings.json"),
        r#"{"hosts":[{"address":"fixture"}]}"#,
    )
    .unwrap();
    let key = tree.old.join("key");
    fs::create_dir(&key).unwrap();
    fs::write(key.join("client.pem"), client().cert_pem()).unwrap();
    let attempt = || import_identity(&tree.root, Source::Moonlight, "fixture");
    assert!(attempt().is_err());
    fs::write(key.join("key.pem"), b"not-secret-sentinel").unwrap();
    let error = attempt().unwrap_err();
    assert!(!format!("{error:?}").contains("sentinel"));
    fs::write(key.join("key.pem"), Identity::generate().unwrap().key_pem()).unwrap();
    assert!(attempt().is_err());
    fs::write(key.join("key.pem"), vec![0; 65537]).unwrap();
    assert!(attempt().is_err());
    assert!(!tree.new.join("key").exists());
}

#[test]
fn certificate_preamble_cannot_be_sent_to_a_host() {
    let tree = Tree::new("preamble");
    fs::create_dir(&tree.new).unwrap();
    fs::write(
        tree.new.join("settings.json"),
        r#"{"hosts":[{"address":"pc"}]}"#,
    )
    .unwrap();
    let keys = tree.old.join("key");
    fs::create_dir(&keys).unwrap();
    let mut cert = b"private notes\n".to_vec();
    cert.extend_from_slice(client().cert_pem());
    fs::write(keys.join("client.pem"), cert).unwrap();
    fs::write(keys.join("key.pem"), client().key_pem()).unwrap();
    let err = import_identity(&tree.root, Source::Moonlight, "pc").unwrap_err();
    assert_eq!(err.kind(), ErrorKind::InvalidData);
    assert!(!tree.new.join("key").exists());
}

#[test]
fn imported_hosts_cannot_claim_an_existing_pin_or_use_a_path_as_an_id() {
    let tree = Tree::new("collision");
    let file = tree.old.join("settings.json");
    fs::write(
        &file,
        r#"{"hosts":[{"address":"pc","artemis_credential_id":"../other"}]}"#,
    )
    .unwrap();
    assert!(migrate(&tree.root).is_err());
    let id = "f".repeat(64);
    let keys = tree.new.join("key").join(&id);
    fs::create_dir_all(&keys).unwrap();
    fs::write(keys.join("server.der"), b"existing").unwrap();
    fs::write(
        &file,
        json!({"hosts":[{"address":"pc","artemis_credential_id":id}]}).to_string(),
    )
    .unwrap();
    assert_eq!(
        migrate(&tree.root).unwrap_err().kind(),
        ErrorKind::AlreadyExists
    );
    assert!(!tree.new.join("settings.json").exists());
    assert_eq!(fs::read(keys.join("server.der")).unwrap(), b"existing");
}

#[test]
fn identity_import_requires_an_unambiguous_saved_host() {
    let tree = Tree::new("ambiguous");
    fs::create_dir(&tree.new).unwrap();
    fs::write(tree.new.join("settings.json"),r#"{"hosts":[{"address":"pc","mac":"11:22:33:44:55:66"},{"address":"pc","mac":"22:22:33:44:55:66"}]}"#).unwrap();
    assert_eq!(
        import_identity(&tree.root, Source::Moonlight, "pc")
            .unwrap_err()
            .kind(),
        ErrorKind::InvalidInput
    );
    assert_eq!(
        import_identity(&tree.root, Source::Moonlight, "missing")
            .unwrap_err()
            .kind(),
        ErrorKind::NotFound
    );
    assert!(!tree.new.join("key").exists());
}

#[test]
fn reject_unsafe_slots_ancestors_and_directory_substitutions() {
    let tree = Tree::new("paths");
    for slot in ["", "..", "/absolute", "../other", r"..\file", "slot "] {
        assert_eq!(
            import_identity(&tree.root, Source::Artemis, slot)
                .unwrap_err()
                .kind(),
            ErrorKind::InvalidInput
        );
    }
    assert!(migrate(tree.old.join("..")).is_err());
    fs::write(tree.old.join("settings.json"), "{}").unwrap();
    fs::create_dir(tree.old.join("artemis_stream.json")).unwrap();
    assert!(migrate(&tree.root).is_err());
    assert!(!tree.new.exists());
}

#[cfg(unix)]
#[test]
fn never_follow_links_in_parent_source_or_destination() {
    use std::os::unix::fs::symlink;
    let tree = Tree::new("links");
    let link = tree.root.join("redirect");
    symlink(&tree.root, &link).unwrap();
    assert!(migrate(&link).is_err());
    fs::write(tree.old.join("settings.json"), "{}").unwrap();
    symlink(tree.root.join("missing"), tree.old.join("profile.json")).unwrap();
    assert!(migrate(&tree.root).is_err());
    fs::remove_file(tree.old.join("profile.json")).unwrap();
    symlink(&tree.old, &tree.new).unwrap();
    assert!(migrate(&tree.root).is_err());
}

/// Power was lost between the two libnx renames. The reader uses previous.
fn interrupted(tree: &Tree, name: &str, contents: &str) {
    let swap = tree.new.join(format!("{name}.artemis-swap"));
    fs::create_dir(&swap).unwrap();
    fs::write(swap.join("artemis-v1"), []).unwrap();
    fs::write(swap.join("previous"), contents).unwrap();
    fs::write(swap.join("next"), b"unfinished").unwrap();
}

#[test]
fn interrupted_settings_are_already_configured_before_legacy_import() {
    let tree = Tree::new("interrupted-settings");
    fs::create_dir(&tree.new).unwrap();
    fs::write(tree.old.join("settings.json"), "broken").unwrap();
    interrupted(
        &tree,
        "settings.json",
        r#"{"hosts":[{"address":"current"}]}"#,
    );
    assert_eq!(migrate(&tree.root).unwrap(), Migration::AlreadyConfigured);
    assert!(!tree.new.join("settings.json").exists());
    let saved = Settings::load(&tree.new).unwrap();
    assert_eq!(saved.hosts[0]["address"], "current");
}

#[test]
fn interrupted_sidecar_and_profile_are_not_masked_by_import() {
    for name in ["profile.json", "artemis_profiles.json"] {
        let tree = Tree::new(name);
        fs::create_dir(&tree.new).unwrap();
        fs::write(tree.old.join("settings.json"), "{}").unwrap();
        fs::write(tree.old.join("profile.json"), "{}").unwrap();
        fs::write(tree.old.join("artemis_motion.json"), "{}").unwrap();
        interrupted(&tree, name, r#"{"profiles":[{"id":"current"}]}"#);
        interrupted(&tree, "artemis_motion.json", "{}");
        assert_eq!(
            migrate(&tree.root).unwrap(),
            Migration::Copied {
                files: vec!["settings.json"],
                hosts: 0
            }
        );
        assert!(!tree.new.join("profile.json").exists());
        assert!(!tree.new.join("artemis_motion.json").exists());
        assert!(artemis_settings::open_saved(&tree.new.join(name))
            .unwrap()
            .is_some());
        assert!(
            artemis_settings::open_saved(&tree.new.join("artemis_motion.json"))
                .unwrap()
                .is_some()
        );
    }
}

#[test]
fn first_install_import_refuses_partial_rust_configuration_and_never_tries_other_sources() {
    use artemis_migration::import_into_empty;
    let tree = Tree::new("first-install");
    fs::write(tree.old.join("settings.json"), "{}").unwrap();
    assert_eq!(
        import_into_empty(&tree.root, Source::Artemis).unwrap(),
        Migration::NoLegacySettings
    );
    assert!(!tree.new.exists());
    fs::create_dir(&tree.new).unwrap();
    for name in [
        "profile.json",
        "artemis_profiles.json",
        "artemis_motion.json",
        "settings.json",
    ] {
        let path = tree.new.join(name);
        fs::write(&path, b"preserve").unwrap();
        assert_eq!(
            import_into_empty(&tree.root, Source::Moonlight).unwrap(),
            Migration::AlreadyConfigured
        );
        assert_eq!(fs::read(&path).unwrap(), b"preserve");
        fs::remove_file(path).unwrap();
    }
    let slot = tree.new.join("key").join("c".repeat(64));
    fs::create_dir_all(&slot).unwrap();
    fs::write(slot.join("server.der"), b"pin").unwrap();
    assert_eq!(
        import_into_empty(&tree.root, Source::Moonlight).unwrap(),
        Migration::AlreadyConfigured
    );
    assert!(!tree.new.join("settings.json").exists());
    assert_eq!(fs::read(slot.join("server.der")).unwrap(), b"pin");
}
