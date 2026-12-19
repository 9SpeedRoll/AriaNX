use artemis_host::App;
use artemis_library::*;
use artemis_settings::Settings;
use serde_json::json;

#[test]
fn legacy_endpoints_and_unknown_metadata_survive_merge() {
    let mut s = Settings::default();
    s.hosts = vec![
        json!({"address":"lan","remoteAddress":"remote","hostname":"PC","mac":"00:00:00:00:00:00","token":12,
        "favorites":[{"name":"Desktop","id":42,"custom":"first"}]}),
        json!({"hostname":" pc ","mac":"AA:BB:CC:DD:EE:FF","endpoints":[{"address":"vpn","label":"WG","priority":-5,"route":2}],
        "favorites":[{"name":"Renamed","id":42,"note":"second"},{"name":"Game","id":7}],"version":3}),
    ];
    let library = HostLibrary::from_settings(&s).unwrap();
    assert_eq!(library.list().len(), 1);
    let h = &library.list()[0];
    assert_eq!(h.connection_addresses(), ["lan", "remote", "vpn"]);
    assert_eq!(h.profile_key("11:22:33:44:55:66"), "AA:BB:CC:DD:EE:FF");
    assert_eq!(h.favorites.len(), 2);
    library.write_to(&mut s).unwrap();
    assert_eq!(s.hosts[0]["token"], 12);
    assert_eq!(s.hosts[0]["version"], 3);
    assert_eq!(s.hosts[0]["endpoints"][2]["route"], 2);
    assert_eq!(s.hosts[0]["favorites"][0]["note"], "second");
    assert_eq!(s.hosts[0]["favorites"][0]["custom"], "first");
    assert_eq!(HostLibrary::from_settings(&s).unwrap(), library);
}

#[test]
fn priority_stable_dedup_and_canonical_mac_matching() {
    let mut host = Host {
        mac: "AA:BB:CC:DD:EE:FF".into(),
        ..Default::default()
    };
    for (address, priority) in [("vpn", 1), ("lan", 0), ("remote", 1), ("lan", 2)] {
        host.endpoints.push(HostEndpoint {
            address: address.into(),
            priority,
            ..Default::default()
        });
    }
    host.add_endpoint("", "other");
    host.add_endpoint("", "vpn");
    assert_eq!(
        host.connection_addresses(),
        ["lan", "vpn", "remote", "other"]
    );
    assert_eq!((&*host.address, &*host.remote_address), ("lan", "vpn"));
    assert_eq!(host.endpoints.last().unwrap().priority, 3);
    let mut library = HostLibrary::default();
    assert_eq!(library.upsert(Host::default()), None);
    assert_eq!(library.upsert(host.clone()), Some(0));
    let mut other = Host {
        address: "second".into(),
        mac: "aa-bb-cc-dd-ee-ff".into(),
        ..Default::default()
    };
    assert_eq!(library.upsert(other.clone()), Some(0));
    assert_eq!(library.list()[0].profile_key(""), host.mac);
    other.mac = "00:00:00:00:00:00".into();
    let mut app = App {
        id: 22,
        name: "Desktop".into(),
        uuid: String::new(),
        server_order: 0,
    };
    assert!(library.set_favorite(&host, &app, true));
    app.name = "New".into();
    assert!(library.set_favorite(&other, &app, true));
    assert!(library.has_any_favorite());
    assert_eq!(library.list()[0].favorites.len(), 1);
    assert_eq!(library.list()[0].favorites[0].name, "New");
    assert!(library.set_favorite(&other, &app, false));
    assert!(!library.has_any_favorite());
    assert!(library.remove(&other));
    assert!(library.list().is_empty());
}
