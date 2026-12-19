use artemis_remote::{ports::*, ProviderId::*, *};

#[test]
fn migration_never_reinterprets_reserved_values() {
    for (value, legacy, stored, selector) in [
        (-1, Off, Off, Off),
        (0, WireGuard, Off, Off),
        (1, NetBird, WireGuard, WireGuard),
        (2, Off, NetBird, NetBird),
        (3, Off, Off, Tailscale),
        (4, Off, Tailscale, Off),
        (99, Off, Off, Off),
    ] {
        assert_eq!(ProviderId::from_legacy_vpn(value), legacy);
        assert_eq!(ProviderId::from_stored(value), stored);
        assert_eq!(ProviderId::from_selector(value), selector);
    }
    let order = [Off, WireGuard, NetBird, Tailscale];
    for (i, p) in order.into_iter().enumerate() {
        assert_eq!(p.selector_index(), i as i32);
        assert_eq!(ProviderId::from_stored(p as i32), p);
        assert_eq!(p.runtime_id(), ["", "wireguard", "netbird", "tailscale"][i]);
        for section in order {
            assert_eq!(p.settings_visible(section), section == p && p != Off);
        }
    }
}

#[test]
fn offsets_fall_back_independently_and_netbird_overrides_reset() {
    assert_eq!(tcp_ports(0), [47989, 47984, 48010]);
    assert_eq!(udp_ports(0), [47998, 48000, 47999, 48001, 48002, 48010]);
    assert_eq!(tcp_ports(48989), [48989, 48984, 49010]);
    assert_eq!(udp_ports(48989), [48998, 49000, 48999, 49001, 49002, 49010]);
    assert_eq!(tcp_ports(5), [5, 47984, 26]);
    assert_eq!(tcp_ports(65535), [65535, 65530, 48010]);
    let mut plan = PortMap::new(NetBird, 48989);
    plan.negotiate(Protocol::Tcp, RTSP, 55000);
    assert_eq!(plan.tcp()[2].remote, 55000);
    assert_eq!(plan.udp()[5].remote, 55000);
    plan.negotiate(Protocol::Tcp, RTSP, 0);
    assert_eq!(plan.tcp()[2].remote, 49010);
    assert_eq!(
        PortMap::new(Tailscale, 48989)
            .negotiate(Protocol::Udp, 49000, 0)
            .local,
        49000
    );
}

#[test]
fn target_keys_and_rtsp_authorities() {
    let ip = "192.0.2.1";
    for p in [None, Some(0), Some(HTTP)] {
        assert_eq!(target_key(ip, p), ip)
    }
    assert_eq!(split_target(&target_key(ip, Some(48989))), (ip, 48989));
    for invalid in [
        "192.0.2.1:",
        "192.0.2.1:0",
        "192.0.2.1:99999",
        "192.0.2.1:+42",
        "::1",
    ] {
        assert_eq!(split_target(invalid), (invalid, HTTP));
    }
    assert_eq!(
        netbird_rtsp_url("rtspenc://[2001:db8::1]:49010/stream?x=2"),
        (
            "rtspenc://127.0.0.1:48010/stream?x=2".to_owned(),
            Some(49010)
        )
    );
    assert_eq!(
        netbird_rtsp_url("rtspru://pc.test/session"),
        ("rtspru://127.0.0.1:48010/session".into(), None)
    );
    assert_eq!(netbird_rtsp_url("invalid"), ("invalid".into(), None));
}

#[test]
fn authenticated_direct_then_longest_prefix_then_online() {
    let peer = |id: &str, ip: &str, subnet: &str, online: bool| Peer {
        id: id.into(),
        addresses: vec![ip.parse().unwrap()],
        online,
        subnets: vec![subnet.into()],
        ..Peer::default()
    };
    let peers = [
        peer("online", "192.0.2.1", "198.51.100.0/24", true),
        peer("offline", "192.0.2.2", "198.51.100.0/24", false),
        peer("wide", "192.0.2.3", "198.51.0.0/16", true),
        peer("direct", "198.51.100.1", "0.0.0.0/0", false),
    ];
    let ts = Routes::Tailscale(&peers);
    assert_eq!(ts.resolve("198.51.100.1", None).unwrap().peer_id, "direct");
    assert_eq!(ts.resolve("198.51.100.2", None).unwrap().peer_id, "online");
    assert_eq!(ts.resolve("198.51.99.2", None).unwrap().peer_id, "wide");
    assert!(ts.resolve("203.0.113.1", None).is_none());
    assert!(Routes::NetBird(&peers)
        .resolve("198.51.100.2", None)
        .is_none());
}

#[test]
fn subnet_shortcuts_use_first_online_router_and_whole_octets() {
    for (subnet, prefix) in [
        ("10.0.0.0/8", "10."),
        ("172.16.0.0/20", "172.16."),
        ("192.0.2.7/32", "192.0.2."),
    ] {
        assert_eq!(subnet_input_prefix(subnet).as_deref(), Some(prefix));
    }
    for invalid in [
        "10.0.0.0",
        "0.0.0.0/0",
        "10.0.0.0/7",
        "10.0.0.0/33",
        "10.0.0.0/+8",
        "bad/16",
        "::/64",
    ] {
        assert_eq!(subnet_input_prefix(invalid), None);
    }
    let router = |id: &str, online: bool, subnets: &[&str]| Peer {
        id: id.into(),
        name: format!("{id}.test."),
        online,
        subnets: subnets.iter().map(|s| s.to_string()).collect(),
        ..Peer::default()
    };
    let shortcuts = subnet_shortcuts(&[
        router("old", false, &["192.0.2.0/24", "203.0.113.0/24"]),
        router("primary", true, &["192.0.2.0/24", "10.0.0.0/8"]),
        router("backup", true, &["192.0.2.0/24"]),
    ]);
    assert_eq!(shortcuts.len(), 2);
    assert_eq!(shortcuts[0].input_prefix, "192.0.2.");
    assert_eq!(shortcuts[0].via_name, "primary.test");
    assert_eq!(shortcuts[0].peer_id, "primary");
    assert_eq!(shortcuts[1].subnet, "10.0.0.0/8");
}

#[test]
fn probe_cache_keeps_hits_isolated_and_expires_misses_after_ten_minutes() {
    use std::time::{Duration, Instant};
    let cache = ProbeCache::default();
    let now = Instant::now();
    let boundary = now + Duration::from_secs(600);
    let later = boundary + Duration::from_nanos(1);
    assert_eq!(cache.lookup(NetBird, "pc", now), None);
    cache.store(NetBird, "pc", true, now);
    cache.store(Tailscale, "pc", false, now);
    assert_eq!(cache.lookup(Tailscale, "pc", boundary), Some(false));
    assert_eq!(cache.lookup(Tailscale, "pc", later), None);
    assert_eq!(cache.lookup(NetBird, "pc", later), Some(true));
    cache.store(Tailscale, "pc", false, later);
    cache.forget_misses();
    assert_eq!(cache.lookup(Tailscale, "pc", later), None);
    assert_eq!(cache.lookup(NetBird, "pc", later), Some(true));
    cache.clear();
    assert_eq!(cache.lookup(NetBird, "pc", later), None);
}

#[test]
fn host_filter_requires_positive_port_evidence() {
    let mut peer = Peer {
        name: "desktop.test.".into(),
        addresses: vec!["192.0.2.7".parse().unwrap()],
        ..Peer::default()
    };
    assert_eq!(peer.display_name(), "desktop.test");
    assert_eq!(peer.verdict(), PeerVerdict::Hidden);
    peer.online = true;
    peer.tcp_ports = Some(vec![443]);
    assert_eq!(peer.verdict(), PeerVerdict::Probe);
    peer.tcp_ports = Some(vec![HTTPS]);
    assert_eq!(peer.verdict(), PeerVerdict::Host);
    peer.os = "iPadOS".into();
    assert_eq!(peer.verdict(), PeerVerdict::Hidden);
}
