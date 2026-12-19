use artemis_remote::{config::*, matches_allowed_ips};
use std::path::Path;

const WG: &str = include_str!("fixtures/wg0.conf");
const NB: &str = include_str!("fixtures/static.json");
const DIR: &str = "tests/fixtures";

#[test]
fn wireguard_fixture_and_ipv4_routes() {
    let file = Secret::read(&wireguard_path(Path::new(DIR), Path::new(""))).unwrap();
    let cfg = WireGuardConfig::parse(file.expose());
    assert_eq!(cfg.validate(), Ok(()));
    assert_eq!(cfg.dns, "192.0.2.1");
    assert_eq!((cfg.listen_port, cfg.mtu), (51820, 1420));
    let peer = &cfg.peers[0];
    assert_eq!(peer.endpoint, "vpn.example.test:51820");
    assert_eq!(peer.keepalive, 25);
    assert_eq!(peer.preshared_key.len(), 44);
    for address in ["192.0.2.1", "198.51.100.7"] {
        assert!(matches_allowed_ips(address, peer.allowed_ips));
    }
    for address in ["192.0.3.1", "198.51.100.8", "fd00::2", "vpn.example.test"] {
        assert!(!matches_allowed_ips(address, peer.allowed_ips));
    }
    assert!(matches_allowed_ips("203.0.113.9", "0.0.0.0/0"));
    assert!(!matches_allowed_ips("203.0.113.9", "203.0.113.9/33, bad/0"));
}

#[test]
fn reported_problems_match_wireguard_settings() {
    use Problem::*;
    for (field, bad, problem) in [
        ("PrivateKey", "Unused", MissingPrivateKey),
        ("AAAA", "!", MalformedPrivateKey),
        ("Address", "Unused", MissingAddress),
        ("192.0.2.2/32", "192.0.2.256/32", MalformedAddress),
        ("fd00::2/128", "fd00::2/129", MalformedAddress),
        ("PublicKey", "Unused", MissingPeerPublicKey),
        ("BBBB", "!", MalformedPeerPublicKey),
        ("CCCC", "!", MalformedPeerPresharedKey),
        ("test:51820", "test:0", MalformedEndpoint),
        ("test:51820", "test:65536", MalformedEndpoint),
        (
            "ListenPort = 51820",
            "ListenPort = nope\nListenPort = 0",
            InvalidListenPort,
        ),
        ("1420", "575", InvalidMtu),
        ("1420", "1501", InvalidMtu),
        ("= 25", "= -1", InvalidKeepalive),
    ] {
        let changed = WG.replace(field, bad);
        assert_eq!(
            WireGuardConfig::parse(&changed).validate(),
            Err(problem),
            "{field}"
        );
    }
    let two = format!(
        "{WG}\n[Peer]\nPublicKey = {}\nAllowedIPs = 192.0.2.0/24",
        "B".repeat(43) + "="
    );
    assert_eq!(
        WireGuardConfig::parse(&two).validate(),
        Err(MultiplePeersUnsupported)
    );
    let two = format!("{two}\nEndpoint=bad");
    assert_eq!(
        WireGuardConfig::parse(&two).validate(),
        Err(MalformedEndpoint)
    );
    assert_eq!(
        MalformedPeerPresharedKey.i18n_key(),
        "artemis/settings/wireguard_problem_malformed_psk"
    );
}

#[test]
fn malformed_allowed_ips_and_incomplete_peers_fail_closed() {
    let mut bundle: serde_json::Value = serde_json::from_str(NB).unwrap();
    for invalid in [
        "",
        " ",
        "192.0.2.0/33",
        "::/129",
        "bad",
        "192.0.2.0/+1",
        "192.0.2.1,",
        "192.0.2.1,,::1",
        "bad, 192.0.2.1",
        "fd00::/64, 192.0.2.1/",
    ] {
        let wg = WG.replace("fd00::/8, 192.0.2.0/24, 198.51.100.7", invalid);
        assert!(WireGuardConfig::parse(&wg).validate().is_err(), "{invalid}");
        for value in [
            serde_json::json!(invalid),
            serde_json::json!(["192.0.2.1", invalid]),
        ] {
            bundle["Peers"][0]["AllowedIPs"] = value;
            assert_eq!(
                netbird_static_config(&bundle.to_string()).err(),
                Some("invalid_allowed_ips")
            );
        }
    }
    for extra in [
        "[Peer]",
        "[Peer]\nAllowedIPs=192.0.2.1",
        "[Peer]\nPublicKey= ",
    ] {
        let wg = format!("{WG}\n{extra}");
        assert_eq!(
            WireGuardConfig::parse(&wg).validate(),
            Err(Problem::MissingPeerPublicKey)
        );
    }
    let wg = WG.replace("AllowedIPs =", "AllowedIPs = invalid\nAllowedIPs =");
    assert!(WireGuardConfig::parse(&wg).validate().is_err());
    assert!(WireGuardConfig::parse(&WG.replace("AllowedIPs", "Unused"))
        .validate()
        .is_err());
    assert_eq!(
        netbird_static_config(&NB.replace("BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB=", "  "))
            .err(),
        Some("missing_peer_fields")
    );
}

#[test]
fn previews_suppress_mixed_assignments() {
    for line in [
        "name=demo, token=fixture",
        "name: demo; auth_key: fixture",
        "value=public password=fixture",
        "PrivateKey=first ; token=fixture",
        r#"name="demo", "key":"fixture""#,
    ] {
        assert!(!redact(line).contains("fixture"));
    }
    assert!(redact("Endpoint = vpn.example.test:51820").contains("vpn.example.test:51820"));
}

#[test]
fn static_bundle_conversion_and_rejections() {
    let text = netbird_static_config(NB).unwrap();
    let cfg = WireGuardConfig::parse(text.expose());
    cfg.validate().unwrap();
    assert_eq!(cfg.peers[0].allowed_ips, "192.0.2.0/24, 198.51.100.7");
    assert_eq!(cfg.peers[0].keepalive, 25);
    assert_eq!(cfg.peers[0].preshared_key.len(), 44);
    assert_eq!(cfg.mtu, 1420);
    assert_eq!(netbird_static_config("[]").err(), Some("invalid_json"));
    assert_eq!(
        netbird_static_config("{}").err(),
        Some("missing_static_fields")
    );
    assert_eq!(
        netbird_static_config(&NB.replace("\"198.51.100.7\"", "true")).err(),
        Some("invalid_allowed_ips")
    );
    assert_eq!(
        netbird_static_config(&NB.replace("192.0.2.2", r"192.0.2.2\n[Peer]")).err(),
        Some("invalid_field")
    );
    assert!(validate_netbird_login("", "fixture").is_err());
    assert!(validate_netbird_login("example.test", "").is_err());
}

#[test]
fn preview_redacts_before_display() {
    let preview = load_preview(&Path::new(DIR).join("wg0.conf"), DISPLAY_LIMIT).unwrap();
    assert!(!preview.truncated);
    for secret in ["AAAA", "CCCC"] {
        assert!(!preview.text.contains(secret))
    }
    for public in ["BBBB", "[REDACTED] ; generated locally", "192.0.2.2/32"] {
        assert!(preview.text.contains(public))
    }
    let mixed = redact(concat!(
        r#"{"AuthToken":"hide","name":"kept","nested_secret":"hide"}"#,
        "\nSeTuP_KeY = hide\napi-key: hide\nPASSWORD = hide\n# token=example\n"
    ));
    assert!(!mixed.contains("hide"));
    assert!(mixed.contains("\"name\":\"kept\""));
    assert!(mixed.contains("# token=example"));
    let json = redact(NB);
    assert!(json.contains("BBBB") && !json.contains("AAAA") && !json.contains("CCCC"));
    assert!(!redact(r#"{"a":{"to\u006ben":"hide"}}"#).contains("hide"));
    assert!(!redact("fixture-auth-00000001").contains("fixture"));
    assert!(!redact(r#"[{"name":"host","token":"hide"#).contains("hide"));
    for name in ["static.json", "wg0.conf"] {
        let small = load_preview(&Path::new(DIR).join(name), 72).unwrap();
        assert!(small.truncated && !small.text.contains("AAAA"));
    }
    assert_eq!(
        load_preview(Path::new(""), 32).unwrap_err(),
        PreviewError::Missing
    );
}

#[test]
fn deterministic_auth_key_lookup_and_limits() {
    let root = Path::new(DIR);
    let chosen = root.join("chosen.conf");
    let (path, key) = load_auth_key(root, &chosen).unwrap();
    assert_eq!(path, chosen);
    assert_eq!(key.expose(), "fixture-auth-00000002");
    let (path, key) = load_auth_key(root, &root.join("not-found")).unwrap();
    assert_eq!(path, root.join("tailscale/auth-key.txt"));
    assert_eq!(key.expose(), "fixture-auth-00000001");
    assert_eq!(parse_auth_key("too-short"), Err(AuthKeyError::Invalid));
    assert_eq!(parse_auth_key(&"x".repeat(4097)), Err(AuthKeyError::Size));
    assert_eq!(
        parse_auth_key(&"x".repeat(1025)),
        Err(AuthKeyError::Invalid)
    );
    assert_eq!(
        parse_auth_key("# comment\nname=x"),
        Err(AuthKeyError::NoKey)
    );
}
