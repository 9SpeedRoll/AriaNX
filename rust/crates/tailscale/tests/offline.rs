#![cfg(not(target_os = "horizon"))]

use artemis_tailscale::{
    auth, control::*, packet::*, path::*, provider::*, state::*, CAPABILITY, REFERENCE,
};
use crypto_box::SecretKey;
use serde_json::{json, Value};
use std::{
    fs,
    time::{Duration, Instant},
};
use tempfile::tempdir;

#[test]
fn compatibility_and_control_keys() {
    let manifest: Value = serde_json::from_str(include_str!(
        "../../../../compatibility/tailscale/manifest.json"
    ))
    .unwrap();
    assert_eq!(manifest["accepted_capability_version"], CAPABILITY);
    assert_eq!(manifest["candidate_capability_version"], CAPABILITY);
    assert_eq!(manifest["protocol_reference_commit"], REFERENCE);
    assert_eq!(manifest["status"], "experimental-ready");
    let key = typed_key("mkey:", &[0xab; 32]);
    assert_eq!(
        control_key(json!({"publicKey":key}).to_string().as_bytes()),
        Ok([0xab; 32])
    );
    for s in [
        key.replace("ab", "AB"),
        key.replace("mkey:", "nodekey:"),
        typed_key("mkey:", &[0; 32]),
        key[..67].to_owned(),
    ] {
        assert!(control_key(json!({"publicKey":s}).to_string().as_bytes()).is_err());
    }
    let register: Value =
        serde_json::from_slice(&register_request(&[7; 32], "dummy\"key", "test")).unwrap();
    assert_eq!(register["Version"], 68);
    assert_eq!(register["Hostinfo"]["Hostname"], "test");
    assert_eq!(register["Hostinfo"]["Package"], "arianx-rust");
    assert_eq!(register["NodeKey"], typed_key("nodekey:", &[7; 32]));
    assert_eq!(register["Auth"]["AuthKey"], "dummy\"key");
    let mut req = MapRequest {
        node: &[1; 32],
        disco: &[2; 32],
        hostname: "",
        endpoints: &[],
        preferred_derp: 0,
        stream: true,
        omit_peers: false,
    };
    assert!(req.encode()["Hostinfo"]["NetInfo"].is_null());
    let default: Value = serde_json::from_slice(&register_request(&[7; 32], "", "")).unwrap();
    assert_eq!(default["Hostinfo"]["Hostname"], "arianx-rust");
    assert_eq!(req.encode()["Hostinfo"]["Hostname"], "arianx-rust");
    req.preferred_derp = 7;
    assert_eq!(req.encode()["Hostinfo"]["NetInfo"]["PreferredDERP"], 7);
}

#[test]
fn auth_file_precedence_bounds_and_fallback() {
    let dir = tempdir().unwrap();
    let custom = dir.path().join("custom.txt");
    let default = dir.path().join("tailscale/auth.key");
    let load = || auth::load(dir.path(), Some(&custom));
    assert!(load().is_err());
    fs::create_dir(default.parent().unwrap()).unwrap();
    fs::write(
        &default,
        "# fixture\r\n; ignored\nother=abc\n AUTH_KEY : '0123456789fixture'\r\n",
    )
    .unwrap();
    for invalid in [
        "short".into(),
        "0123456789 internal".into(),
        "x".repeat(1025),
        "#".repeat(4097),
    ] {
        fs::write(&custom, invalid).unwrap();
        assert_eq!(load().unwrap().key(), "0123456789fixture");
    }
    fs::write(&custom, "key=0123456789custom").unwrap();
    assert_eq!(load().unwrap().path, custom);
    assert_eq!(auth::candidates(dir.path(), Some(&default)).len(), 7);
}

#[test]
fn state_layout_authentication_and_migration() {
    let dir = tempdir().unwrap();
    let store = StateStore(dir.path().join("tailscale/state.bin"));
    let id = Identity::new(&[1; 32], &[2; 32], &[3; 32]);
    let kdf = Kdf {
        memory_kib: 8192,
        passes: 1,
    };
    store.save(&id, Some(b"fixture"), kdf).unwrap();
    assert_eq!(store.protection(), Ok(Protection::Passphrase));
    let mut bytes = fs::read(&store.0).unwrap();
    assert_eq!(bytes.len(), 180);
    assert_eq!(&bytes[..12], b"ARTTS01\0\x01\0\x01\0");
    assert_eq!(
        store.load_or_create(Some(b"wrong")).err(),
        Some("Tailscale state authentication failed")
    );
    assert_eq!(fs::read(&store.0).unwrap(), bytes);
    let unlocked = store.load(b"fixture").unwrap();
    assert!(unlocked == id);
    bytes[11] ^= 1;
    fs::write(&store.0, &bytes).unwrap();
    assert!(store.load(b"fixture").is_err());
    bytes[20] = 2;
    fs::write(&store.0, &bytes).unwrap();
    assert_eq!(
        store.load(b"fixture").err(),
        Some("unsupported state KDF parameters")
    );
    store.save(&unlocked, None, kdf).unwrap();
    assert_eq!(store.protection(), Ok(Protection::Plain));
    let mut bytes = fs::read(&store.0).unwrap();
    assert_eq!(&bytes[68..164], [[1; 32], [2; 32], [3; 32]].concat());
    bytes[80] ^= 1;
    fs::write(&store.0, bytes).unwrap();
    assert!(store.load_or_create(None).is_err());
}

#[test]
fn protection_changes_require_the_saved_password_and_preserve_identity() {
    let dir = tempdir().unwrap();
    let store = StateStore(dir.path().join("state.bin"));
    assert_eq!(store.saved_protection(), Ok(None));
    assert!(store.change_protection(&[], Some(b"fixture")).is_err());
    let id = store.load_or_create(None).unwrap();
    assert!(store.change_protection(&[], Some(b"")).is_err());
    store.change_protection(&[], Some(b"fixture")).unwrap();
    assert_eq!(store.saved_protection(), Ok(Some(Protection::Passphrase)));
    let bytes = fs::read(&store.0).unwrap();
    assert!(store.change_protection(b"wrong", None).is_err());
    assert_eq!(fs::read(&store.0).unwrap(), bytes);
    let backup = dir.path().join("state.bin.bak");
    fs::rename(&store.0, &backup).unwrap();
    assert_eq!(store.saved_protection(), Ok(Some(Protection::Passphrase)));
    assert!(!store.0.exists() && backup.exists());
    store.change_protection(b"fixture", None).unwrap();
    assert_eq!(store.saved_protection(), Ok(Some(Protection::Plain)));
    assert!(store.load(&[]).unwrap() == id);
}

#[test]
fn existing_primary_never_falls_back_to_stale_plain_backup() {
    let dir = tempdir().unwrap();
    let store = StateStore(dir.path().join("state.bin"));
    let backup = StateStore(dir.path().join("state.bin.bak"));
    let id = Identity::new(&[1; 32], &[2; 32], &[3; 32]);
    let stale = Identity::new(&[4; 32], &[5; 32], &[6; 32]);
    let kdf = Kdf {
        memory_kib: 8192,
        passes: 1,
    };
    store.save(&id, Some(b"fixture"), kdf).unwrap();
    backup.save(&stale, None, kdf).unwrap();
    let bytes = fs::read(&store.0).unwrap();
    assert_eq!(
        store.load_or_create(None).err(),
        Some("passphrase is required")
    );
    assert_eq!(
        store.load_or_create(Some(b"wrong")).err(),
        Some("Tailscale state authentication failed")
    );
    assert_eq!(fs::read(&store.0).unwrap(), bytes);
    assert!(store.load(b"fixture").unwrap() == id);
    fs::write(&store.0, b"damaged").unwrap();
    assert_eq!(
        store.load_or_create(None).err(),
        Some("invalid Tailscale state header")
    );
    assert_eq!(fs::read(&store.0).unwrap(), b"damaged");
    assert!(backup.load(&[]).unwrap() == stale);
}

#[test]
fn backup_recovery_weak_identity_and_home_hint() {
    let dir = tempdir().unwrap();
    let store = StateStore(dir.path().join("state.bin"));
    let id = Identity::new(&[1; 32], &[2; 32], &[1; 32]);
    store.save(&id, None, Kdf::default()).unwrap();
    fs::rename(&store.0, dir.path().join("state.bin.bak")).unwrap();
    fs::write(dir.path().join("state.bin.tmp"), "incomplete").unwrap();
    assert!(store.has_state());
    assert!(store.load(&[]).unwrap() == id);
    assert!(store.0.exists());
    let fresh = store.load_or_create(None).unwrap();
    assert!(!fresh.weak() && fresh != id);
    assert!(store.load_or_create(None).unwrap() == fresh);
    store.save_home_derp(7).unwrap();
    assert_eq!(store.home_derp(), Some(7));
    store.remove().unwrap();
    assert!(!store.has_state());
    assert!(store.load(&[]).is_err());
}

fn peer(id: u64, ip: &str) -> Value {
    json!({"ID":id,"StableID":format!("peer-{id}"),"Key":typed_key("nodekey:",&[7;32]),
        "DiscoKey":typed_key("discokey:",&[9;32]),"Addresses":[format!("{ip}/32")],"HomeDERP":7})
}
fn full() -> Value {
    let mut p = peer(42, "100.64.0.42");
    p["AllowedIPs"] = json!([
        "0.0.0.0/0",
        "100.64.0.42/32",
        "::/0",
        "192.168.1.0/24",
        "10.0.0.0/8"
    ]);
    p["Endpoints"] = json!(["127.0.0.1:41641", "[::1]:443", "bad", "127.0.0.1:0"]);
    p["Hostinfo"] = json!({"OS":"Windows","Services":[{"Proto":"tcp","Port":47989},
        {"Proto":"tcp","Port":47989},{"Proto":"udp","Port":48000},{"Proto":"tcp","Port":0},null]});
    json!({"Node":{"Addresses":["fd00::2/128","100.64.0.2/32"]},"Peers":[p],
        "DERPMap":{"Regions":{"7":{"Nodes":[{"HostName":"localhost"},{"IPv4":"127.0.0.1","STUNPort":-1},
            {"HostName":"localhost","STUNOnly":true}]}}}})
}
fn apply(d: &mut Directory, v: Value) -> artemis_tailscale::Result<()> {
    d.apply(v.to_string().as_bytes())
}

#[test]
fn atomic_directory_updates_keep_derp_and_resolve_numeric_patches() {
    let mut d = Directory::default();
    apply(&mut d, full()).unwrap();
    let p = &d.peers()["peer-42"];
    assert_eq!(p.os, "windows");
    assert!(p.services_known);
    assert_eq!(p.tcp_ports, [47989]);
    assert_eq!(p.endpoints.len(), 1);
    assert_eq!(p.subnets.len(), 2);
    let nodes = &d.regions()[&7].nodes;
    assert_eq!(nodes.len(), 2);
    assert_eq!(
        (nodes[0].port, nodes[0].stun_port, nodes[1].stun_port),
        (443, 3478, 0)
    );
    let mut bad = peer(42, "100.64.0.1");
    bad["StableID"] = json!("incorrect");
    assert!(apply(&mut d, json!({"PeersChanged":[bad,{}]})).is_err());
    assert!(apply(
        &mut d,
        json!({"DERPMap":{"Regions":[]},"PeersRemoved":[42]})
    )
    .is_err());
    apply(&mut d,json!({"PeersChangedPatch":[null,{"NodeID":999,"Online":false},{"NodeID":42,"Online":true}]})).unwrap();
    assert!(d.peers()["peer-42"].online);
    apply(&mut d, json!({"PeersRemoved":[42]})).unwrap();
    assert!(d.peers().is_empty());
    assert_eq!(d.regions().len(), 1);
}

#[test]
fn numeric_key_patch_is_independent_of_presence_and_atomic() {
    let mut d = Directory::default();
    apply(&mut d, full()).unwrap();
    let next = typed_key("nodekey:", &[8; 32]);
    apply(
        &mut d,
        json!({"PeersChangedPatch":[{"NodeID":42,"Key":next}]}),
    )
    .unwrap();
    assert_eq!(d.peers()["peer-42"].node_key, [8; 32]);
    assert!(!d.peers()["peer-42"].online);
    for invalid in ["invalid".to_string(), typed_key("nodekey:", &[0; 32])] {
        assert!(apply(
            &mut d,
            json!({"PeersChangedPatch":[
                {"NodeID":42,"Online":true},
                {"NodeID":42,"Key":invalid}
            ]})
        )
        .is_err());
        assert_eq!(d.peers()["peer-42"].node_key, [8; 32]);
        assert!(!d.peers()["peer-42"].online);
    }
}

#[test]
fn projected_limit_and_duplicate_rejection() {
    let mut d = Directory::default();
    let peers: Vec<_> = (1..=1024).map(|i| peer(i, "100.64.0.1")).collect();
    apply(&mut d, json!({"Peers":peers})).unwrap();
    let new = peer(1025, "100.64.0.2");
    assert!(apply(&mut d, json!({"PeersChanged":[new]})).is_err());
    assert!(apply(&mut d, json!({"PeersRemoved":[1],"PeersChanged":[new,new]})).is_err());
    assert!(d.peers().contains_key("peer-1"));
    apply(&mut d, json!({"PeersRemoved":[1],"PeersChanged":[new]})).unwrap();
    assert_eq!(d.peers().len(), 1024);
    assert!(d.peers().contains_key("peer-1025"));
}

#[test]
fn direct_then_longest_prefix_then_presence() {
    let mut d = Directory::default();
    apply(&mut d, full()).unwrap();
    let mut a = peer(1, "100.64.0.1");
    let mut b = peer(2, "100.64.0.3");
    a["AllowedIPs"] = json!(["10.2.0.0/16", "100.64.0.42/32"]);
    b["AllowedIPs"] = json!(["10.2.0.0/16"]);
    b["Online"] = json!(true);
    apply(&mut d, json!({"PeersChanged":[a,b]})).unwrap();
    let route = |s: &str| d.resolve(s.parse().unwrap());
    assert_eq!(route("100.64.0.42").unwrap().peer_id, "peer-42");
    assert_eq!(route("10.2.1.3").unwrap().peer_id, "peer-2");
    assert_eq!(route("10.9.1.3").unwrap().peer_id, "peer-42");
    assert!(route("192.168.2.1").is_none());
}

#[test]
fn fragmented_frames_limits_and_reset() {
    let mut d = Decoder::new(Format::Derp);
    d.append(&[4, 0, 1, 0, 1]).unwrap();
    assert!(d.take().is_err());
    let wire = derp_frame(4, &[1, 2, 3]).unwrap();
    assert_eq!(wire, [4, 0, 0, 0, 3, 1, 2, 3]);
    d.append(&wire[..3]).unwrap();
    assert_eq!(d.take(), Ok(None));
    d.append(&wire[3..]).unwrap();
    assert_eq!(d.take().unwrap(), Some(Frame::Derp(4, vec![1, 2, 3])));
    let mut d = Decoder::new(Format::Map);
    d.append(b"\x02\0\0\0{").unwrap();
    assert_eq!(d.take(), Ok(None));
    d.append(b"}").unwrap();
    assert_eq!(d.take().unwrap(), Some(Frame::Map(b"{}".to_vec())));
    assert!(send_packet(&[1; 32], &vec![0; 65537]).is_err());
}

#[test]
fn derp_v2_info_and_packet_routing() {
    assert!(send_packet(&[1; 32], &[]).is_err());
    let alice = SecretKey::from([1; 32]);
    let bob = SecretKey::from([2; 32]);
    let dest = bob.public_key().to_bytes();
    let mut d = Decoder::new(Format::DerpInfo);
    d.append(&client_info(&alice, dest).unwrap()).unwrap();
    let Frame::Derp(2, payload) = d.take().unwrap().unwrap() else {
        panic!()
    };
    let sender = alice.public_key().to_bytes();
    assert_eq!(payload[..32], sender);
    let reply = Frame::Derp(3, payload[32..].to_vec());
    assert_eq!(
        server_info(&bob, sender, &reply).unwrap(),
        br#"{"version":2}"#
    );
    let mut wire = send_packet(&dest, b"packet").unwrap();
    assert_eq!(wire[0], 4);
    wire[0] = 5;
    d.append(&wire).unwrap();
    assert_eq!(
        recv_packet(&d.take().unwrap().unwrap()),
        Some((dest, b"packet".as_slice()))
    );
}

#[test]
fn disco_wire_authentication_and_legacy_ping() {
    let alice = SecretKey::from([1; 32]);
    let bob = SecretKey::from([2; 32]);
    let sender = alice.public_key().to_bytes();
    let ep = endpoint("127.0.0.1:3478").unwrap();
    for msg in [
        Disco::Ping([1; 12], None),
        Disco::Ping([3; 12], Some(sender)),
        Disco::Pong([2; 12], Some(ep)),
        Disco::CallMeMaybe(vec![ep]),
    ] {
        let mut wire = msg.seal(&alice, bob.public_key().to_bytes()).unwrap();
        assert_eq!(wire.len(), 62 + 16 + msg.encode().len());
        assert_eq!(Disco::open(&wire, &bob, sender), Some(msg));
        wire[70] ^= 1;
        assert!(Disco::open(&wire, &bob, sender).is_none());
    }
    assert!(Disco::decode(&[3, 0, 1]).is_none());
    assert!(Disco::decode(&[2, 0, 1]).is_none());
}

#[test]
fn stun_cookie_padding_and_transaction() {
    let tx = [3; 12];
    let req = stun_request(tx, true);
    assert_eq!(req.len(), 40);
    assert_eq!(&req[24..32], b"tailnode");
    assert_eq!(
        &req[36..],
        &(crc32fast::hash(&req[..32]) ^ 0x5354554e).to_be_bytes()
    );
    let mut reply = stun_request(tx, false);
    reply[0] = 1;
    reply[3] = 20;
    reply.extend_from_slice(&[0, 7, 0, 1, 9, 0, 0, 0, 0, 32, 0, 8, 0, 1]);
    reply.extend_from_slice(&(41641u16 ^ 0x2112).to_be_bytes());
    reply.extend_from_slice(&(0x7f000001u32 ^ 0x2112a442).to_be_bytes());
    assert_eq!(stun_response(&reply, tx), endpoint("127.0.0.1:41641"));
    assert!(stun_response(&reply, [0; 12]).is_none());
    reply[3] = 19;
    assert!(stun_response(&reply, tx).is_none());
}

#[test]
fn direct_path_requires_matching_pongs_and_expires_to_derp() {
    let mut d = DirectPath::default();
    let t = Instant::now();
    let a = endpoint("127.0.0.1:1").unwrap();
    let b = endpoint("127.0.0.1:2").unwrap();
    for ep in [a, b, b] {
        d.add(ep);
    }
    assert_eq!(d.due(t), [a, b]);
    d.sent([1; 12], a, t);
    d.sent([2; 12], b, t);
    assert!(d.due(t + Duration::from_secs(1)).is_empty());
    assert!(d.pong([1; 12], b, t).is_none());
    assert!(d.pong([1; 12], a, t).is_none());
    assert_eq!(d.pong([2; 12], b, t + Duration::from_millis(40)), Some(40));
    d.sent([3; 12], a, t + Duration::from_millis(41));
    d.pong([3; 12], a, t + Duration::from_millis(43)).unwrap();
    let best = d.best(t + Duration::from_secs(6)).unwrap();
    assert_eq!(best.endpoint, a);
    assert!(d.best(t + Duration::from_secs(7)).is_none());
    let mut info = PathState::default();
    info.derp = Some(7);
    info.confirmed(best, t);
    assert_eq!(
        info.current(t + Duration::from_secs(15)),
        Path::Direct(best)
    );
    assert_eq!(info.current(t + Duration::from_secs(16)), Path::Derp(7));
}

#[test]
fn route_lifecycle_backoff_and_custom_stream_ports() {
    let mut p = OfflineProvider::default();
    p.start(true, None).unwrap();
    p.connected().unwrap();
    let map = full().to_string();
    p.update(map.as_bytes()).unwrap();
    assert_eq!(p.status(), Status::Ready);
    assert_eq!(p.home_derp(), Some(7));
    assert!(p.activate("192.168.1.50:99999", false, true).is_err());
    let plan = p.activate("192.168.1.50:48989", false, true).unwrap();
    assert_eq!(plan.route.peer_address.to_string(), "100.64.0.42");
    assert_eq!(plan.route.target.to_string(), "192.168.1.50");
    assert!(!plan.probe_direct && plan.udp.is_empty());
    assert_eq!(plan.tcp, [48989, 48984, 49010]);
    plan.prepare();
    plan.ensure_port(1, 55000, true);
    plan.ensure_port(55000, 0, true);
    assert_eq!(plan.udp, [48998, 49000, 48999, 49001, 49002, 49010, 55000]);
    for delay in [1, 2, 4, 8, 16, 30, 30] {
        assert_eq!(p.disconnected(), Some(Duration::from_secs(delay)));
        assert!(!p.needs_login_key());
        assert!(p.active().unwrap().streaming);
    }
    p.connected().unwrap();
    p.update(map.as_bytes()).unwrap();
    assert!(p.activate("100.64.0.42", true, true).unwrap().probe_direct);
    p.update(br#"{"PeersRemoved":[42]}"#).unwrap();
    assert!(p.active().is_none());
    p.stop();
    assert_eq!(p.status(), Status::Stopped);
    assert!(p.directory().peers().is_empty());
    assert!(p.disconnected().is_none());
}

#[test]
fn invalidated_plans_cannot_survive_peer_key_or_relay_loss() {
    let mut provider = OfflineProvider::default();
    provider.start(true, None).unwrap();
    provider.connected().unwrap();
    let mut rotated = peer(42, "100.64.0.42");
    rotated["Key"] = json!(typed_key("nodekey:", &[8; 32]));
    for update in [
        json!({"PeersChanged":[rotated]}),
        json!({"DERPMap":{"Regions":{}}}),
    ] {
        provider.update(full().to_string().as_bytes()).unwrap();
        provider.activate("100.64.0.42", false, false).unwrap();
        provider.update(update.to_string().as_bytes()).unwrap();
        assert!(provider.active().is_none());
    }
    assert!(provider.activate("100.64.0.42", true, true).is_err());
}

#[test]
fn initial_failure_and_invalid_map_fail_closed() {
    let mut p = OfflineProvider::default();
    p.start(false, None).unwrap();
    assert_eq!(p.disconnected(), None);
    assert_eq!(p.status(), Status::NeedsAuthentication);
    p.stop();
    p.start(true, None).unwrap();
    p.connected().unwrap();
    assert!(p.update(br#"{"Peers":[]}"#).is_err());
    assert_eq!(p.status(), Status::Error);
    assert!(p.activate("127.0.0.1", false, false).is_err());
}
