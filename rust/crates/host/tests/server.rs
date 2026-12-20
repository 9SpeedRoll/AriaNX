use artemis_host::*;
const XML: &str = include_str!("server.xml");

fn with(extra: &str) -> ServerInfo {
    parse_server_info(&XML.replace("</root>", &format!("{extra}</root>"))).unwrap()
}

#[test]
fn standard_info_and_busy_compatibility() {
    let info = parse_server_info(XML).unwrap();
    assert_eq!(info.kind, HostKind::Sunshine);
    assert!(info.is_sunshine() && info.paired);
    assert_eq!(
        info.codecs(),
        Codecs {
            hevc: true,
            hevc_main10: true,
            av1: true,
            av1_main10: true
        }
    );
    assert!(!info.extended_launch());
    let busy = XML
        .replace("SUNSHINE_SERVER_FREE", "_SERVER_BUSY")
        .replace("game>0", "game>21")
        .replace("47984", "65536");
    let info = parse_server_info(&busy).unwrap();
    assert_eq!(info.current_game, 0);
    assert_eq!(info.https_port, 47984);
    let active = busy
        .replace("_SERVER_BUSY", "SUNSHINE_SERVER_BUSY")
        .replace("65536", "41561");
    let info = parse_server_info(&active).unwrap();
    assert_eq!(info.current_game, 21);
    assert_eq!(info.https_port, 41561);
}

#[test]
fn lost_ack_guard_keeps_legacy_server_info_compatibility() {
    let info = parse_server_info(XML).unwrap();
    assert!(info.pairing_fields_unambiguous);
    let missing_port = XML.replace("<HttpsPort>47984</HttpsPort>", "");
    assert!(
        parse_server_info(&missing_port)
            .unwrap()
            .pairing_fields_unambiguous
    );
    for extra in [
        "<PairStatus>0</PairStatus>",
        "<uniqueid>a</uniqueid><uniqueid>b</uniqueid>",
        "<hostname>Another PC</hostname>",
        "<mac>00:00:00:00:00:00</mac>",
        "<appversion>7.1.0.0</appversion>",
        "<HttpsPort>47984</HttpsPort>",
        "<uniqueid><id>hidden</id></uniqueid>",
    ] {
        let legacy = with(extra);
        assert!(legacy.paired && legacy.hostname == info.hostname);
        assert!(!legacy.pairing_fields_unambiguous, "{extra}");
    }
    for malformed in ["", "0", "65536", "invalid", "+47984"] {
        let legacy = parse_server_info(&XML.replace("47984", malformed)).unwrap();
        assert_eq!(legacy.https_port, DEFAULT_HTTPS_PORT);
        assert!(!legacy.pairing_fields_unambiguous, "{malformed}");
    }
}

#[test]
fn reject_incomplete_or_unsupported_server_info() {
    for field in [
        "appversion",
        "PairStatus",
        "currentgame",
        "state",
        "ServerCodecModeSupport",
    ] {
        assert!(parse_server_info(&XML.replace(field, "other")).is_err());
    }
    for status in ["-1", "2", "unknown"] {
        let invalid = XML.replace("PairStatus>1", &format!("PairStatus>{status}"));
        assert_eq!(
            parse_server_info(&invalid).unwrap_err(),
            Error::InvalidField("PairStatus")
        );
    }
    for version in ["2.0", "8.1", "unknown"] {
        assert!(parse_server_info(&XML.replace("7.1.431.-1", version)).is_err());
    }
}

#[test]
fn apollo_extensions_follow_permissions_and_keep_server_indices() {
    let fields = "<currentgameuuid>x</currentgameuuid><Commands><ServerCommand>Restart</ServerCommand><ServerCommand>Reset display</ServerCommand></Commands>";
    let info = with(&format!("{fields}<Permission>0x120000</Permission>"));
    assert_eq!(info.kind, HostKind::Apollo);
    assert!(info.extended_launch() && info.can_send_commands() && info.supports_input_only());
    assert_eq!(info.server_commands, ["Restart", "Reset display"]);
    assert!(info.can_read_clipboard() && !info.can_write_clipboard());
    assert!(!with(&format!("{fields}<Permission>bad</Permission>")).can_send_commands());
    assert!(with(fields).can_send_commands());
    let hint = with(
        "<VirtualDisplayCapable>true</VirtualDisplayCapable><currentgameuuid>x</currentgameuuid>",
    );
    assert!(hint.extended_launch());
    assert!(!hint.supports_input_only());
    assert_eq!(hint.kind, HostKind::Sunshine);
}

#[test]
fn explicit_identity_outranks_permission_inference() {
    for (marker, kind) in [
        ("ApOLLo Vibepollo", HostKind::Vibepollo),
        ("Vibeshine", HostKind::Vibeshine),
        ("Punktfunk", HostKind::Punktfunk),
        ("Polaris", HostKind::Polaris),
        ("Solar-Flare", HostKind::SolarFlare),
        ("Alkaloid", HostKind::FoundationSunshine),
    ] {
        let xml = XML
            .replace("3.23.0.74", marker)
            .replace("</root>", "<Permission>65536</Permission></root>");
        let server = parse_server_info(&xml).unwrap();
        assert_eq!(server.kind, kind);
        assert_eq!(server.can_write_clipboard(), kind == HostKind::Vibepollo);
    }
    assert_eq!(
        with("<FsCapabilityVersion>1</FsCapabilityVersion>").kind,
        HostKind::FoundationSunshine
    );
}
