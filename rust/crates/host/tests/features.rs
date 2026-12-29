use artemis_host::*;
use CommandShortcut::*;

const LABELS: IntegrationLabels = IntegrationLabels {
    stream: "Stream",
    refresh: "Refresh",
    display: "Display",
    commands: "Commands",
};

fn host() -> ServerInfo {
    let mut host = parse_server_info(include_str!("server.xml")).unwrap();
    host.kind = HostKind::Apollo;
    host.server_commands = vec![
        "Toggle OSD".into(),
        "Restart".into(),
        "Reset Display Device Config".into(),
        "Custom backup".into(),
    ];
    host
}

#[test]
fn advertise_only_permitted_commands_preserving_wire_indices() {
    let mut info = host();
    assert_eq!(info.command_shortcut(Restart), Some(1));
    assert_eq!(info.command_shortcut(ResetDisplay), Some(2));
    assert_eq!(info.command_index(3), Some(3));
    assert_eq!(info.command_index(4), None);
    info.server_commands = vec![String::new(); 257];
    info.server_commands[255] = "Restart host".into();
    info.server_commands[256] = "reset display".into();
    assert_eq!(info.commands().len(), 256);
    assert_eq!(info.command_shortcut(Restart), Some(255));
    assert_eq!(info.command_shortcut(ResetDisplay), None);
    assert_eq!(info.command_index(256), None);
    info.permission = Some(0);
    assert!(info.commands().is_empty());
    assert_eq!(info.command_index(0), None);
    info.permission = Some(0x100000);
    info.kind = HostKind::Vibeshine;
    assert_eq!(info.command_shortcut(Restart), None);
}

#[test]
fn recognize_first_restart_and_prioritize_display_reset() {
    for name in [
        "Restart Sunshine",
        "restart apollo service",
        "Reboot host",
        "Restart Server",
        "Restart host and display",
    ] {
        assert_eq!(CommandShortcut::classify(name), Some(Restart));
    }
    for name in [
        "reset-display-device-persistence",
        "Restart host then reset monitor",
        "Reset virtual display",
        "Display device persistence",
    ] {
        assert_eq!(CommandShortcut::classify(name), Some(ResetDisplay));
    }
    for name in ["Toggle OSD", "Mute mic", "Restart monitor"] {
        assert_eq!(CommandShortcut::classify(name), None);
    }
    let mut info = host();
    info.server_commands = vec!["Restart Sunshine".into(), "restart apollo service".into()];
    assert_eq!(info.command_shortcut(Restart), Some(0));
}

#[test]
fn extension_overrides_are_family_specific() {
    let partial = HostCapabilities::detect("Apollo", "", "", "virtual-display,client-commands");
    assert!(partial.precise_refresh_rate && partial.virtual_display && partial.server_commands);
    assert!(!partial.clipboard_sync && !partial.input_only);
    let vibepollo = HostCapabilities::detect("", "", "Vibepollo", "clipboard,input_only");
    assert!(vibepollo.clipboard_sync && vibepollo.input_only);
    assert!(!vibepollo.virtual_display && !vibepollo.server_commands);
    for name in [
        "Sunshine",
        "Polaris",
        "Solar-Flare",
        "Foundation",
        "Vibeshine",
        "Punktfunk",
    ] {
        let basic =
            HostCapabilities::detect("", name, "", "virtual-display,server-commands,clipboard");
        assert!(!basic.virtual_display && !basic.server_commands && !basic.clipboard_sync);
    }
}

#[test]
fn localized_integration_summary_and_app_list_detail() {
    let mut info = host();
    assert_eq!(
        info.capabilities().summary("Apollo 1.0", &LABELS),
        "Apollo 1.0 · Stream · Refresh · Display · Commands"
    );
    assert_eq!(info.integration_detail("1.0",&LABELS,"Host display"),"Apollo 1.0 · Stream · Refresh · Display · Commands: Toggle OSD, Restart, Reset Display Device Config, Custom backup");
    info.kind = HostKind::Punktfunk;
    assert_eq!(
        info.integration_detail("0.21", &LABELS, "Host display"),
        "Punktfunk 0.21 · Stream · Host display"
    );
    info.kind = HostKind::Sunshine;
    assert_eq!(
        info.capabilities().summary("Sunshine", &LABELS),
        "Sunshine · Stream"
    );
}

#[test]
fn bandwidth_probe_requires_one_positive_version_on_the_root() {
    assert!(!HostCapabilities::detect("Apollo", "", "", "bandwidth-probe").bandwidth_probe);
    let version = |text: &str| format!("<BandwidthProbeVersion>{text}</BandwidthProbeVersion>");
    for (field, expected) in [
        (String::new(), None),
        (version(""), None),
        (version("  "), None),
        (version("0"), None),
        (version("+1"), None),
        (version("١"), None),
        (version("1.0"), None),
        (version("4294967296"), None),
        (version("1") + &version("1"), None),
        (version("1<nested/>"), None),
        (format!("<other>{}</other>", version("1")), None),
        (version("1"), Some(1)),
        (version(" 002\n"), Some(2)),
        (version("4294967295"), Some(u32::MAX)),
    ] {
        let xml = include_str!("server.xml").replace("</root>", &format!("{field}</root>"));
        for paired in [true, false] {
            let xml = xml.replace(
                "<PairStatus>1",
                &format!("<PairStatus>{}", u8::from(paired)),
            );
            let info = parse_server_info(&xml).unwrap();
            assert_eq!(info.paired, paired);
            assert_eq!(info.bandwidth_probe_version, expected, "{field}");
            assert_eq!(info.supports_bandwidth_probe(), expected.is_some());
            assert_eq!(info.capabilities().bandwidth_probe, expected.is_some());
        }
    }
}
