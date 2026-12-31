use artemis_host::*;

#[test]
fn route_specific_requests() {
    let direct = Request::server_info(false, Route::Direct);
    assert_eq!(direct.path, "/serverinfo?uniqueid=0123456789ABCDEF");
    assert!(!direct.https);
    assert_eq!(direct.timeout_ms, 1000);
    for route in [Route::Loopback, Route::NetBird] {
        assert!(Request::server_info(true, route).https);
        assert_eq!(Request::server_info(true, route).timeout_ms, 20000);
        assert_eq!(Request::app_list(route).timeout_ms, 20000);
        assert_eq!(Request::cancel(route).timeout_ms, 20000);
        let art = Request::box_art(42, route);
        assert_eq!(
            art.path,
            "/appasset?uniqueid=0123456789ABCDEF&appid=42&AssetType=2&AssetIdx=0"
        );
        assert_eq!(art.connect_timeout_ms, Some(5000));
        assert_eq!(art.timeout_ms, 10000);
    }
    assert_eq!(Route::NetBird.https_port(42000), 47984);
    assert_eq!(Route::Loopback.https_port(42000), 42000);
    assert!(Request::app_list(Route::Direct).https && Request::cancel(Route::Direct).https);
    assert!(!Request::unpair().https);
}

#[test]
fn clipboard_requires_direction_specific_permissions_and_limits() {
    let xml =
        include_str!("server.xml").replace("</root>", "<Permission>65536</Permission></root>");
    let mut server = parse_server_info(&xml).unwrap();
    assert!(Request::clipboard_get(&server, Route::Direct).is_err());
    let post = Request::clipboard_set(&server, "private", Route::Direct).unwrap();
    assert_eq!(post.max_response_bytes, 4096);
    assert_eq!(post.body.as_deref(), Some("private"));
    assert!(!format!("{post:?}").contains("private"));
    assert!(Request::clipboard_set(&server, &"å".repeat(32769), Route::Direct).is_err());
    server.permission = Some(0x20000);
    assert!(Request::clipboard_set(&server, "", Route::Direct).is_err());
    let get = Request::clipboard_get(&server, Route::Loopback).unwrap();
    assert_eq!(get.path, "/actions/clipboard?type=text");
    assert_eq!(get.max_response_bytes, 65536);
    assert!(get.body.is_none());
}

#[test]
fn pairing_round_trips_require_acknowledgements_and_valid_hex() {
    use PairStep::*;
    for (step, suffix, field) in [
        (
            ServerCert {
                salt: &[0x11; 16],
                client_cert: b"Ab",
            },
            "phrase=getservercert&salt=11111111111111111111111111111111&clientcert=4162",
            "plaincert",
        ),
        (
            ClientChallenge(&[0xab]),
            "clientchallenge=AB",
            "challengeresponse",
        ),
        (
            ServerChallengeResponse(&[0x00]),
            "serverchallengeresp=00",
            "pairingsecret",
        ),
        (ClientPairingSecret(&[0x0a]), "clientpairingsecret=0A", ""),
        (PairChallenge, "phrase=pairchallenge", ""),
    ] {
        let req = Request::pair(step, "AriaNX & +#é");
        assert_eq!(
            req.path,
            format!("/pair?uniqueid=0123456789ABCDEF&devicename=AriaNX%20%26%20%2B%23%C3%A9&updateState=1&{suffix}")
        );
        assert_eq!(req.https, matches!(step, PairChallenge));
        assert!(!format!("{req:?}").contains(suffix));
        let ack = r#"<root status_code="200"><paired>1</paired></root>"#;
        assert!(parse_pair(&ack.replace(">1<", ">0<"), step).is_err());
        if field.is_empty() {
            assert!(parse_pair(ack, step).unwrap().is_empty());
        } else {
            assert!(parse_pair(ack, step).is_err());
            let xml = ack.replace("</root>", &format!("<{field}>0aFF</{field}></root>"));
            assert_eq!(parse_pair(&xml, step).unwrap(), [10, 255]);
            for bad in ["ABC", "🧩", "  ", "+0"] {
                assert!(parse_pair(&xml.replace("0aFF", bad), step).is_err());
            }
        }
    }
}

#[test]
fn game_stream_id_overrides_only_the_anonymous_query_prefix() {
    let art = Request::box_art(42, Route::Direct).with_client_id(0x1234);
    assert_eq!(
        art.path,
        "/appasset?uniqueid=0000000000001234&appid=42&AssetType=2&AssetIdx=0"
    );
    assert_eq!(
        art.with_client_id(0x5678).path,
        "/appasset?uniqueid=0000000000001234&appid=42&AssetType=2&AssetIdx=0"
    );
    let xml =
        include_str!("server.xml").replace("</root>", "<Permission>65536</Permission></root>");
    let server = parse_server_info(&xml).unwrap();
    let body = "?uniqueid=0123456789ABCDEF";
    let post = Request::clipboard_set(&server, body, Route::Direct)
        .unwrap()
        .with_client_id(123);
    assert_eq!(post.path, "/actions/clipboard?type=text");
    assert_eq!(post.body.as_deref(), Some(body));
}

#[test]
fn connection_test_requests_bound_the_deadline_and_download() {
    let mut server = parse_server_info(include_str!("server.xml")).unwrap();
    let min = BANDWIDTH_PROBE_MIN_BYTES;
    let max = BANDWIDTH_PROBE_MAX_BYTES;
    assert_eq!((min, max), (65_536, 4_194_304));
    for (paired, version) in [(true, None), (true, Some(0)), (false, Some(1))] {
        server.paired = paired;
        server.bandwidth_probe_version = version;
        assert_eq!(
            Request::bandwidth_probe(&server, min, Route::Direct).unwrap_err(),
            Error::Rejected("Bandwidth test is unsupported")
        );
    }
    server.paired = true;
    for bytes in [0, min - 1, max + 1, u32::MAX] {
        assert_eq!(
            Request::bandwidth_probe(&server, bytes, Route::Direct).unwrap_err(),
            Error::InvalidField("bytes")
        );
    }
    for (route, timeout, connect) in [
        (Route::Direct, 10_000, 5_000),
        (Route::Loopback, 15_000, 10_000),
        (Route::NetBird, 15_000, 10_000),
    ] {
        let ping = Request::latency_probe(route);
        assert!(!ping.https && ping.body.is_none());
        assert_eq!(ping.path, "/serverinfo?uniqueid=0123456789ABCDEF");
        assert_eq!(ping.timeout_ms, 2_000);
        assert_eq!(ping.connect_timeout_ms, Some(2_000));
        for bytes in [min, 100_000, max] {
            let probe = Request::bandwidth_probe(&server, bytes, route)
                .unwrap()
                .with_client_id(1);
            assert!(probe.https && probe.body.is_none());
            assert_eq!(probe.path, format!("/bandwidth-probe?bytes={bytes}"));
            assert_eq!(probe.max_response_bytes, bytes as usize);
            assert_eq!(probe.timeout_ms, timeout);
            assert_eq!(probe.connect_timeout_ms, Some(connect));
        }
    }
}
