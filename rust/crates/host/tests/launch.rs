use artemis_host::*;

fn options() -> LaunchOptions {
    LaunchOptions {
        app_id: 42,
        width: 1280,
        height: 720,
        fps: 120,
        client_refresh_rate_x100: 11988,
        sops: true,
        gamepad_mask: 3,
        apollo: Some(ApolloOptions::default()),
        ..Default::default()
    }
}

#[test]
fn statistical_fec_requires_a_single_offer_and_a_reporting_client() {
    for (extra, supported) in [
        ("", false),
        ("<FecControlVersion>1</FecControlVersion>", true),
        ("<FecControlVersion>0</FecControlVersion>", false),
        ("<FecControlVersion>2</FecControlVersion>", false),
        ("<FecControlVersion>1<x/></FecControlVersion>", false),
        (
            "<FecControlVersion>1</FecControlVersion><FecControlVersion>0</FecControlVersion>",
            false,
        ),
    ] {
        let xml = include_str!("server.xml").replace("</root>", &format!("{extra}</root>"));
        let mut host = parse_server_info(&xml).unwrap();
        assert_eq!(host.fec_control_v1, supported);
        for game in [0, 42] {
            host.current_game = game;
            for report_fec in [false, true] {
                let opts = LaunchOptions {
                    report_fec,
                    ..options()
                };
                let request =
                    Request::launch(&host, &opts, &[0; 16], "&corever=1", Route::Direct).unwrap();
                assert_eq!(
                    request.path.matches("&rlFecPercentage=auto").count(),
                    usize::from(supported && report_fec)
                );
            }
        }
    }
}

#[test]
fn launch_and_resume_match_wire_format() {
    let mut host = parse_server_info(include_str!("server.xml")).unwrap();
    let key = [0xab; 16];
    let req = Request::launch(&host, &options(), &key, "&corever=1", Route::Direct).unwrap();
    assert_eq!(req.path,concat!("/launch?uniqueid=0123456789ABCDEF&appid=42&mode=1280x720x60&additionalStates=1&sops=1",
        "&rikey=ABABABABABABABABABABABABABABABAB&rikeyid=0&localAudioPlayMode=0&surroundAudioInfo=196610",
        "&remoteControllersBitmap=3&gcmap=3&corever=1"));
    assert!(!format!("{req:?}").contains("rikey"));
    assert!(req.https);
    assert_eq!(req.timeout_ms, 120000);
    host.kind = HostKind::Apollo;
    host.current_game = 42;
    let mut opts = options();
    opts.local_audio = true;
    opts.surround = true;
    let req = Request::launch(&host, &opts, &key, "", Route::Loopback).unwrap();
    assert_eq!(req.path,concat!("/resume?uniqueid=0123456789ABCDEF&mode=1280x720x119880",
        "&rikey=ABABABABABABABABABABABABABABABAB&rikeyid=0&localAudioPlayMode=1&surroundAudioInfo=16515078&scaleFactor=100"));
    assert!(req.https);
    assert_eq!(req.timeout_ms, 30000);
}

#[test]
fn extended_launch_and_display_capability_checks() {
    let mut host = parse_server_info(include_str!("server.xml")).unwrap();
    let mut opts = options();
    opts.apollo = Some(ApolloOptions {
        virtual_display: true,
        app_uuid: "abc&key=ä".into(),
        width: 1920,
        height: 1080,
        refresh_rate: 60,
        scale_factor: 75,
    });
    host.kind = HostKind::Vibepollo;
    let launch = |host: &ServerInfo, opts: &LaunchOptions| {
        Request::launch(host, opts, &[0; 16], "", Route::NetBird)
    };
    assert!(launch(&host, &opts).is_err());
    host.virtual_display_capable = true;
    assert!(launch(&host, &opts).is_err());
    host.virtual_display_driver_ready = true;
    assert!(launch(&host,&opts).unwrap().path.ends_with("&virtualDisplay=1&appuuid=abc%26key%3D%C3%A4&resolution=1920x1080&refreshRate=60&scaleFactor=75"));
    host.codec_mask = 0;
    opts.height = 2160;
    assert!(launch(&host, &opts).is_err());
    assert!(Request::launch(&host, &options(), &[0; 16], "&bad=1\r\n", Route::Direct).is_err());
}

fn session(url: &str, route: Route) -> Result<Session, Error> {
    parse_launch(
        &format!(
            r#"<root status_code="200"><gamesession>1</gamesession><sessionUrl0>{url}</sessionUrl0></root>"#
        ),
        route,
        48989,
    )
}

#[test]
fn rtsp_authority_handles_ipv6_path_and_custom_ports() {
    let url = "rtspenc://[2001:db8::1]:49020/stream?x=2";
    assert_eq!(
        session(url, Route::Direct).unwrap().url.as_deref(),
        Some(url)
    );
    let relay = session(url, Route::NetBird).unwrap();
    assert_eq!(relay.remote_rtsp_port, 49020);
    assert_eq!(
        relay.url.as_deref(),
        Some("rtspenc://127.0.0.1:48010/stream?x=2")
    );
    let mirror = session(url, Route::Loopback).unwrap();
    assert_eq!(mirror.remote_rtsp_port, 49020);
    assert_eq!(
        mirror.url.as_deref(),
        Some("rtspenc://127.0.0.1:49020/stream?x=2")
    );
    for (url, expected) in [
        (
            "rtspenc://[::1]/stream?x=2",
            "rtspenc://[::1]:49010/stream?x=2",
        ),
        (
            "rtspru://pc.local/session",
            "rtspru://pc.local:49010/session",
        ),
    ] {
        assert_eq!(
            session(url, Route::Direct).unwrap().url.as_deref(),
            Some(expected)
        );
    }
    let url = "rtspru://pc.local/session";
    assert_eq!(session(url, Route::NetBird).unwrap().remote_rtsp_port, 0);
    assert_eq!(
        session(url, Route::Loopback).unwrap().remote_rtsp_port,
        49010
    );
    let resume = parse_launch(
        r#"<root status_code="200"><resume>1</resume></root>"#,
        Route::Direct,
        47989,
    )
    .unwrap();
    assert_eq!(resume.url, None);
}

#[test]
fn invalid_or_refused_sessions_do_not_start() {
    for xml in [
        r#"<root status_code="200"><gamesession>0</gamesession></root>"#,
        r#"<root status_code="200"/>"#,
        r#"<root status_code="403"><resume>1</resume></root>"#,
    ] {
        assert!(parse_launch(xml, Route::Direct, 47989).is_err());
    }
    for url in [
        "rtsp://x:99999",
        "https://pc.local",
        "rtsp://x:0",
        "rtsp://a@b:123",
        "rtsp://[foo]:42",
        "rtsp://x:4&#10;2",
    ] {
        assert!(session(url, Route::Loopback).is_err());
    }
}

#[test]
fn invalid_launch_acknowledgements_never_confirm_a_session() {
    for xml in [
        r#"<root status_code="200"><gamesession>1</gamesession><gamesession>0</gamesession></root>"#,
        r#"<root status_code="200"><resume>1</resume><resume>1</resume></root>"#,
        r#"<root status_code="200"><gamesession>1</gamesession><resume>0</resume></root>"#,
        r#"<root status_code="200"><gamesession>1<error/></gamesession></root>"#,
        r#"<root status_code="200"><gamesession>+1</gamesession></root>"#,
        r#"<root status_code="200"><resume>yes</resume></root>"#,
        r#"<root status_code="200" status_code="403"><gamesession>1</gamesession></root>"#,
        r#"<root status_code="+200"><gamesession>1</gamesession></root>"#,
        r#"<root status_code="200oops"><gamesession>1</gamesession></root>"#,
        r#"<root status_code="403"><gamesession>1</gamesession></root>"#,
    ] {
        assert!(parse_launch(xml, Route::Direct, 47989).is_err(), "{xml}");
    }
}
