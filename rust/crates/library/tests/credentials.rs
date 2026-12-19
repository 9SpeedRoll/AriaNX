use artemis_library::{Host, HostLibrary};
use artemis_settings::Settings;
use serde_json::json;

fn host(address: &str, mac: &str) -> Host {
    Host {
        hostname: "Desktop".into(),
        address: address.into(),
        mac: mac.into(),
        ..Default::default()
    }
}

const MAC: &str = "11:22:33:44:55:66";
const OTHER: &str = "AA:BB:CC:DD:EE:FF";
const ID: &str = "artemis_credential_id";

#[test]
fn unauthenticated_discovery_never_rebinds_an_existing_host() {
    let mut library = HostLibrary::default();
    library.upsert(host("first", MAC)).unwrap();
    let original = library.clone();
    assert_eq!(library.upsert(host("first", OTHER)), None);
    assert_eq!(library, original);
    assert!(!library.remove(&host("first", OTHER)));
    assert_eq!(library.upsert(host("second", OTHER)), Some(1));
    assert_eq!(library.upsert(host("third", "")), Some(2));
    assert_eq!(library.list()[0], original.list()[0]);
    let before = library.clone();
    let mut ambiguous = host("first", MAC);
    ambiguous.add_endpoint("VPN", "second");
    assert_eq!(library.upsert(ambiguous), None);
    assert_eq!(library, before);
}

#[test]
fn path_is_fixed_across_metadata_and_priority_changes() {
    let mut library = HostLibrary::default();
    let mut first = host("../first", MAC);
    first.extra.insert(ID.into(), json!("c".repeat(64)));
    library.upsert(first).unwrap();
    let id = library.list()[0].credential_id();
    assert_eq!(id.len(), 64);
    assert!(id.bytes().all(|b| b.is_ascii_hexdigit()));
    assert_ne!(id, "c".repeat(64));
    let mut discovery = host("second", "11-22-33-44-55-66");
    discovery.extra.insert(ID.into(), json!("a".repeat(64)));
    assert_eq!(library.upsert(discovery), Some(0));
    let mut s = Settings::default();
    library.write_to(&mut s).unwrap();
    assert_eq!(s.hosts[0][ID], id);
    s.hosts[0]["endpoints"][1]["priority"] = json!(-1);
    s.hosts[0]["mac"] = json!(OTHER);
    let edited = HostLibrary::from_settings(&s).unwrap();
    assert_eq!(edited.list()[0].profile_key(""), OTHER);
    assert_eq!(edited.list()[0].preferred_address(), "second");
    assert_eq!(edited.list()[0].credential_id(), id);
}

#[test]
fn legacy_rows_retain_profile_keys_metadata_and_separate_pins() {
    let mut s = Settings::default();
    s.hosts = vec![
        json!({"hostname":"Desktop","address":"first","custom":13}),
        json!({"hostname":" desktop ","address":"second","mac":MAC}),
        json!({"hostname":"Desktop","address":"second","mac":OTHER}),
    ];
    let mut library = HostLibrary::from_settings(&s).unwrap();
    assert_eq!(library.list().len(), 3);
    let id = library.list()[0].credential_id();
    assert_eq!(library.upsert(host("first", MAC)), None);
    assert_eq!(library.list()[0].credential_id(), id);
    for (i, key) in ["first", MAC, OTHER].into_iter().enumerate() {
        assert_eq!(library.list()[i].profile_key(""), key);
    }
    assert_ne!(
        library.list()[1].credential_id(),
        library.list()[2].credential_id()
    );
    library.write_to(&mut s).unwrap();
    assert_eq!(s.hosts[0]["custom"], 13);
    assert_eq!(HostLibrary::from_settings(&s).unwrap(), library);
}

#[test]
fn invalid_or_duplicate_saved_ids_fail_closed() {
    let mut s = Settings::default();
    for value in [json!("../../test"), json!("F".repeat(64)), json!(true)] {
        s.hosts = vec![json!({"address":"local", "artemis_credential_id":value})];
        assert!(HostLibrary::from_settings(&s).is_err());
    }
    s.hosts = vec![
        json!({"address":"one","artemis_credential_id":"f".repeat(64)}),
        json!({"address":"two","artemis_credential_id":"f".repeat(64)}),
    ];
    assert!(HostLibrary::from_settings(&s).is_err());
}

#[test]
fn legacy_profile_paths_preserve_exact_mac_spelling() {
    let mut settings = Settings::default();
    settings.hosts = vec![
        json!({"address":"one", "mac": MAC}),
        json!({"address":"two", "mac":"11-22-33-44-55-66"}),
        json!({"address":"abc"}),
    ];
    let mut hosts = HostLibrary::from_settings(&settings).unwrap();
    assert_eq!(hosts.list().len(), 3);
    assert_ne!(
        hosts.list()[0].credential_id(),
        hosts.list()[1].credential_id()
    );
    // SHA-256 of "abc" as used by the preview's previous key directory.
    assert_eq!(
        hosts.list()[2].credential_id(),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_eq!(hosts.upsert(host("third", MAC)), None);
    let mut changed = hosts.list()[0].clone();
    changed.mac = OTHER.into();
    assert!(!hosts.remove(&changed));
}
