use artemis_discovery::wol::*;
use std::{fs, net::UdpSocket, time::Duration};

const MAC: &str = "AABBCCDDEEFF";

#[test]
fn validation_and_manual_mac_fallback() {
    for value in [
        "AA:BB:CC:DD:EE:FF",
        "aa-bb-cc-dd-ee-ff",
        "aabbccddeeff",
        " aa bb cc dd ee ff\t",
    ] {
        assert_eq!(normalize_mac_address(value).as_deref(), Some(MAC));
    }
    for bad in [
        "",
        "00:00:00:00:00:00",
        "000000000000",
        "AA:BB:CC:DD:EE",
        "GG:HH:II:JJ:KK:LL",
        "AABBCC",
        "AABBCCDDEEFF00",
    ] {
        assert_eq!(normalize_mac_address(bad), None);
        assert!(build_magic_packet(bad, "").is_none());
    }
    let mut settings = WakeOnLanOverride::default();
    assert!(!settings.has_usable_override_mac());
    settings.mac = "00:00:00:00:00:00".into();
    assert!(!settings.has_usable_override_mac());
    assert!(settings.can_wake(MAC));
    settings.mac = MAC.into();
    assert!(settings.has_usable_override_mac());
    assert!(settings.can_wake("000000000000"));
}

#[test]
fn classic_and_secure_on_frames() {
    let mut expected = vec![0xff; 6];
    expected.extend_from_slice(&[0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0xff].repeat(16));
    assert_eq!(expected.len(), 102);
    assert_eq!(build_magic_packet(MAC, "").unwrap(), expected);
    expected.extend_from_slice(&[0, 0x11, 0x22, 0x33, 0x44, 0x55]);
    assert_eq!(build_magic_packet(MAC, "001122334455").unwrap(), expected);
    for invalid in ["xyz", "1234567890", "000000000000"] {
        assert!(build_magic_packet(MAC, invalid).is_none());
    }
}

#[test]
fn static_relative_and_override_ports() {
    let mut settings = WakeOnLanOverride::default();
    for base in [0, 47989] {
        assert_eq!(
            wake_target_ports(&settings, base),
            [9, 47009, 47998, 47999, 48000, 48002, 48010]
        );
    }
    assert_eq!(
        wake_target_ports(&settings, 49000),
        [9, 47009, 49009, 49010, 49011, 49013, 49021]
    );
    assert_eq!(
        wake_target_ports(&settings, 47000),
        [9, 47009, 47010, 47011, 47013, 47021]
    );
    assert_eq!(wake_target_ports(&settings, 65535), [9, 47009]);
    for port in [9, 50000] {
        settings.port = port;
        assert_eq!(wake_target_ports(&settings, 47989), [port]);
    }
}

#[test]
fn address_expansion_is_ordered_and_unique() {
    let hosts = ["192.168.1.100".into(), "192.168.1.101".into()];
    let mut settings = WakeOnLanOverride::default();
    assert_eq!(
        wake_target_addresses(&settings, &hosts, Broadcast::Disabled),
        hosts
    );
    settings.address = "sunshine.example.com:47989".into();
    assert_eq!(
        wake_target_addresses(&settings, &hosts, Broadcast::Disabled),
        [
            "sunshine.example.com:47989",
            "192.168.1.100",
            "192.168.1.101"
        ]
    );
    settings.address = hosts[1].clone();
    let subnet = Broadcast::Subnet {
        address: [192, 168, 1, 4].into(),
        mask: [255, 255, 252, 0].into(),
    };
    assert_eq!(
        wake_target_addresses(&settings, &hosts, subnet),
        [
            "192.168.1.101",
            "192.168.1.100",
            "192.168.3.255",
            "255.255.255.255"
        ]
    );
}

#[test]
fn send_secure_on_to_loopback_only() {
    let receiver = UdpSocket::bind("127.0.0.1:0").unwrap();
    receiver
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let mut settings = WakeOnLanOverride {
        address: "127.0.0.1:49000".into(),
        port: receiver.local_addr().unwrap().port(),
        mac: MAC.into(),
        secure_on_password: "00:11:22:33:44:55".into(),
        resend_attempts: 1,
    };
    let hosts = ["127.0.0.1".into(), "127.0.0.1:99999".into()];
    assert_eq!(
        wake_up_host("112233445566", &hosts, &settings, Broadcast::Disabled).unwrap(),
        2
    );
    for _ in 0..2 {
        let mut bytes = [0; 128];
        let (size, sender) = receiver.recv_from(&mut bytes).unwrap();
        assert!(sender.ip().is_loopback());
        assert_eq!(
            &bytes[..size],
            build_magic_packet(MAC, "001122334455").unwrap()
        );
    }
    settings.secure_on_password = "bad".into();
    assert!(wake_up_host(MAC, &hosts, &settings, Broadcast::Disabled).is_err());
}

#[test]
fn mixed_dns_answers_are_checked_before_the_first_packet() {
    let receiver = UdpSocket::bind("127.0.0.1:0").unwrap();
    receiver.set_nonblocking(true).unwrap();
    let address = receiver.local_addr().unwrap();
    let settings = WakeOnLanOverride {
        address: "override.invalid".into(),
        port: address.port(),
        resend_attempts: 1,
        ..Default::default()
    };
    let mut count = 0;
    let attempt = artemis_discovery::wol::wake_up_host_checked(
        MAC,
        &[],
        &settings,
        Broadcast::Disabled,
        |name, _| {
            assert_eq!(name, "override.invalid");
            Ok(vec![address, "127.0.0.2:9".parse().unwrap()])
        },
        |_| {
            count += 1;
            if count == 2 {
                return Err(std::io::ErrorKind::PermissionDenied.into());
            }
            Ok(())
        },
    );
    assert_eq!(
        attempt.unwrap_err().kind(),
        std::io::ErrorKind::PermissionDenied
    );
    assert_eq!(count, 2);
    assert_eq!(
        receiver.recv_from(&mut [0; 128]).unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

#[test]
fn cpp_store_round_trip() {
    let dir = std::env::temp_dir().join(format!("artemis-wol-test-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let path = dir.join("artemis_wol_overrides.json");
    let key = "127.0.0.1";
    let empty = WakeOnLanOverridesStore::load(&dir).unwrap();
    assert!(!empty.get(key).can_wake(""));
    fs::write(&path,br#"{"schema_version":1,"hosts":{"127.0.0.1":{"mac":"AABBCCDDEEFF","port":9,"resend_attempts":2,"secure_on_password":"001122334455"}}}"#).unwrap();
    let mut store = WakeOnLanOverridesStore::load(&dir).unwrap();
    let settings = store.get(key);
    assert_eq!(settings.mac, MAC);
    assert_eq!(settings.resend_attempts, 2);
    assert_eq!(settings.port, 9);
    assert_eq!(settings.secure_on_password, "001122334455");
    store.clear(key);
    store.set(MAC, settings.clone());
    store.save(&dir).unwrap();
    let loaded = WakeOnLanOverridesStore::load(&dir).unwrap();
    assert!(!loaded.get(key).can_wake(""));
    assert!(loaded.get(MAC) == settings);
    fs::write(&path, br#"{"schema_version":2,"hosts":{}}"#).unwrap();
    assert!(WakeOnLanOverridesStore::load(&dir).is_err());
    fs::remove_file(path).unwrap();
    fs::remove_dir(dir).unwrap();
}
