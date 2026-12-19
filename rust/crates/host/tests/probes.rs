use artemis_host::{IdentityProbe::*, *};

#[test]
fn bounded_best_effort_probes_use_web_ports() {
    for (probe, port, path) in [
        (VibeshineWeb, 47990, "/"),
        (PunktfunkHealth, 47992, "/api/v1/health"),
    ] {
        let request = probe.request();
        assert!(request.https && request.body.is_none());
        assert_eq!(probe.port(), port);
        assert_eq!(request.path, path);
        assert_eq!(request.max_response_bytes, 65536);
        assert_eq!(request.connect_timeout_ms, Some(350));
        assert_eq!(request.timeout_ms, 750);
    }
    let body = br#"{"status":"ok","version":"0.21.0","abi_version":7}"#;
    let identity = PunktfunkHealth.parse(200, body).unwrap();
    assert_eq!(identity.kind, HostKind::Punktfunk);
    assert_eq!(identity.kind.product(), "Punktfunk");
    assert_eq!(identity.version, "0.21.0");
    assert!(PunktfunkHealth.parse(201, body).is_none());
    assert!(PunktfunkHealth
        .parse(200, &[body.as_slice(), &vec![b' '; 65536]].concat())
        .is_none());
    for invalid in [
        r#"{"status":"down","version":"0.21.0","abi_version":7}"#,
        r#"{"status":"ok","version":"0.21.0"}"#,
        r#"{"status":"ok","version":"0.21.0","abi_version":7} trailing"#,
        r#"{"status":"ok","version":"0.21.0","abi_version":7broken}"#,
        r#"{"status":"ok","version":"0.21.0","abi_version":-1}"#,
        r#"{"status":"ok","version":"","abi_version":7}"#,
        r#"{"status":"ok","version":"0.21.0","abi_version":"7"}"#,
        r#"{"name":"unrelated-host"}"#,
        "not json",
    ] {
        assert!(PunktfunkHealth.parse(200, invalid.as_bytes()).is_none());
    }
}

#[test]
fn web_ui_requires_branding() {
    for html in [
        "<!doctype html><title>Vibeshine</title>",
        r#"<meta content="VIBESHINE">"#,
        "<meta content='Vibeshine'>",
    ] {
        assert_eq!(
            VibeshineWeb.parse(200, html.as_bytes()).unwrap().kind,
            HostKind::Vibeshine
        );
    }
    for html in [
        "<title>Sunshine</title>",
        "<p>Vibeshine is mentioned here</p>",
    ] {
        assert!(VibeshineWeb.parse(200, html.as_bytes()).is_none());
    }
}

#[test]
fn direct_generic_hosts_only_with_web_first_for_virtual_display() {
    let xml = include_str!("server.xml");
    let info = parse_server_info(xml).unwrap();
    assert_eq!(info.identity_probes(Route::Direct), [PunktfunkHealth]);
    let inferred = xml.replace(
        "</root>",
        "<Permission>1</Permission><VirtualDisplayCapable>true</VirtualDisplayCapable></root>",
    );
    let info = parse_server_info(&inferred).unwrap();
    assert_eq!(info.kind, HostKind::Apollo);
    assert_eq!(
        info.identity_probes(Route::Direct),
        [VibeshineWeb, PunktfunkHealth]
    );
    for route in [Route::Loopback, Route::NetBird] {
        assert!(info.identity_probes(route).is_empty());
    }
    for branded in [
        inferred.replace("3.23.0.74", "Apollo"),
        inferred.replace(
            "</root>",
            "<FsCapabilityVersion>1</FsCapabilityVersion></root>",
        ),
    ] {
        assert!(parse_server_info(&branded)
            .unwrap()
            .identity_probes(Route::Direct)
            .is_empty());
    }
}
