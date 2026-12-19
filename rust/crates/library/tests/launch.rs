use artemis_host::App;
use artemis_library::*;

#[test]
fn links_choose_the_correct_address_only_host() {
    let mut hosts = HostLibrary::default();
    for addr in ["first", "second"] {
        hosts.upsert(Host {
            address: addr.into(),
            ..Default::default()
        });
    }
    for url in [
        "MoonlightSwitch://second?app-id=9&name=Game+Night#unused",
        "moonlightswitch://launch?address=second;app_id=9;appName=Game%20Night",
        "moonlightswitch:--ip%3Dsecond%20--appid%3D9%20--appname%3D%22Game+Night%22",
        "moonlightswitch:?ip=second&appid=9&appname=Game%26%23160%3BNight",
    ] {
        let request = LaunchRequest::from_url(url).unwrap();
        assert_eq!(
            (request.app_id, request.app_name.as_str()),
            (9, "Game Night")
        );
        assert_eq!(
            request.resolve(&hosts).unwrap().preferred_address(),
            "second"
        );
    }
    assert!(
        LaunchRequest::from_url("moonlightswitch://missing?appid=42")
            .unwrap()
            .resolve(&hosts)
            .is_none()
    );
}

#[test]
fn forwarder_roundtrips_mac_and_address() {
    let app = App {
        id: 42,
        name: "Game Night 日本".into(),
        uuid: String::new(),
        server_order: 0,
    };
    for (mac, expected) in [
        ("00:00:00:00:00:00", "--ip=pc:50000"),
        ("aa:bc:de:12:34:56", "--host=aa:bc:de:12:34:56"),
    ] {
        let mut hosts = HostLibrary::default();
        let host = Host {
            mac: mac.into(),
            address: "pc:50000".into(),
            ..Default::default()
        };
        let args = forwarder_args(&host, &app).unwrap();
        assert_eq!(
            args,
            format!("{expected} --appid=42 --appname=Game&#160;Night&#160;日本")
        );
        let mut argv = vec!["Artemis-Switch.nro"];
        argv.extend(args.split_ascii_whitespace());
        let req = LaunchRequest::from_args(&argv).unwrap();
        assert_eq!(req.app_name, app.name);
        hosts.upsert(host);
        assert_eq!(req.resolve(&hosts).unwrap().preferred_address(), "pc:50000");
    }
}

#[test]
fn invalid_or_incomplete_links_are_rejected() {
    for url in [
        "https://pc?appid=7",
        "moonlightswitch://launch?appid=7",
        "moonlightswitch://pc",
        "moonlightswitch://pc?appid=8oops",
        "moonlightswitch://pc?appid=4294967296",
        "moonlightswitch://pc?appid=4&name=%ff",
        "moonlightswitch://pc?appid=1&name=%00",
        "moonlightswitch://pc#?appid=9",
    ] {
        assert!(LaunchRequest::from_url(url).is_none(), "{url}");
    }
    assert!(LaunchRequest::from_args(&["exe", "--appid=99", "--host="]).is_none());
}
