use artemis_discovery::*;

fn host(name: &str, mac: &str, address: &str) -> DiscoveredHost {
    DiscoveredHost {
        hostname: name.into(),
        mac: mac.into(),
        endpoints: vec![DiscoveryCandidate::direct(address)],
    }
}

#[test]
fn direct_and_provider_routes_preserve_priority_and_stable_ties() {
    let direct = DiscoveryCandidate::direct("192.168.1.10");
    assert!(direct.is_direct());
    let remote = DiscoveryCandidate {
        target_address: "100.64.0.5".into(),
        provider_id: "netbird".into(),
        peer_id: "peer123".into(),
        display_name: "Home".into(),
        priority: 10,
    };
    assert!(!remote.is_direct());
    let extra = DiscoveryCandidate::direct("192.168.1.12");
    let duplicate = DiscoveryCandidate {
        priority: 12,
        ..direct.clone()
    };
    let ordered = ordered_candidates(vec![
        remote.clone(),
        duplicate,
        direct.clone(),
        extra.clone(),
        DiscoveryCandidate::default(),
    ]);
    assert_eq!(ordered, [direct, extra, remote]);
}

#[test]
fn same_address_on_distinct_routes_remains_independently_reachable() {
    let direct = DiscoveryCandidate::direct("192.168.1.10");
    let vpn = DiscoveryCandidate {
        provider_id: "netbird".into(),
        peer_id: "peer1".into(),
        priority: 10,
        ..direct.clone()
    };
    let second_peer = DiscoveryCandidate {
        peer_id: "peer2".into(),
        ..vpn.clone()
    };
    let other_provider = DiscoveryCandidate {
        provider_id: "tailscale".into(),
        ..vpn.clone()
    };
    let routes = vec![
        vpn.clone(),
        second_peer.clone(),
        direct.clone(),
        other_provider.clone(),
        vpn.clone(),
    ];
    let separate = resolve_hosts(routes.clone(), |_| Some(("PC".into(), String::new())));
    assert_eq!(separate.len(), 4);
    let merged = resolve_hosts(routes, |_| Some(("PC".into(), "aabbccddeeff".into())));
    assert_eq!(merged.len(), 1);
    assert_eq!(
        merged[0].endpoints,
        [direct, vpn, second_peer, other_provider]
    );
}

#[test]
fn matching_requires_mac_or_shared_endpoint() {
    let h = host("PC", "aa:bb:cc:dd:ee:ff", "one");
    assert!(h.matches(&host("new", "AABBCCDDEEFF", "two")));
    assert!(!h.matches(&host("PC", "000000000000", "two")));
    assert!(h.matches(&host("new", "", "one")));
    assert!(h.matches(&host("PC", "112233445566", "one")));
    assert!(!h.matches(&host("new", "112233445566", "one")));
}

#[test]
fn merge_keeps_known_values_and_prioritizes_lan() {
    let mut remote = host("old", "aa-bb-cc-dd-ee-ff", "remote");
    remote.endpoints[0].priority = 10;
    let mut hosts = vec![remote];
    merge_discovered_host(&mut hosts, host("Home", "AABBCCDDEEFF", "local"));
    merge_discovered_host(&mut hosts, host("", "00:00:00:00:00:00", "remote"));
    assert_eq!(hosts.len(), 1);
    assert_eq!(hosts[0].hostname, "Home");
    assert_eq!(hosts[0].mac, "AABBCCDDEEFF");
    assert_eq!(hosts[0].endpoints.len(), 2);
    assert_eq!(hosts[0].endpoints[0].target_address, "local");
}

#[test]
fn fallback_excludes_self_and_only_verified_hosts_are_merged() {
    let mut candidates = subnet_candidates([192, 168, 1, 5].into());
    assert_eq!(candidates.len(), 255);
    assert!(subnet_candidates([0; 4].into()).is_empty());
    candidates.push(candidates[0].clone());
    let mut calls = 0;
    let hosts = resolve_hosts(candidates, |c| {
        calls += 1;
        assert_ne!(c.target_address, "192.168.1.5");
        matches!(c.target_address.as_str(), "192.168.1.3" | "192.168.1.4")
            .then(|| ("Office".into(), "AABBCCDDEEFF".into()))
    });
    assert_eq!(calls, 255);
    assert_eq!(hosts.len(), 1);
    assert_eq!(hosts[0].endpoints.len(), 2);
}
