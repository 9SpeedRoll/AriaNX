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
