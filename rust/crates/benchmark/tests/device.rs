use artemis_benchmark::{
    DeviceReadings, Link, OperationMode, Profile, Report, RuntimeMetadata, Summary,
};

#[test]
fn device_sample_maps_to_both_exports_and_overlay() {
    let device = DeviceReadings {
        operation_mode: OperationMode::Docked,
        battery_percent: Some(63),
        battery_charging_enabled: Some(false),
        battery_power: artemis_benchmark::BatteryPower::OnBattery,
        cpu_clock_hz: 1_020_000_000,
        gpu_clock_hz: 768_000_000,
        memory_clock_hz: 1_600_000_000,
        link: Link::Wifi(2),
        wifi_rssi_dbm: Some(-63),
    };
    assert_eq!(device.link.label(), "2 / 3");
    assert_eq!(device.link.signal(), 2.0 / 3.0);
    assert_eq!(device.battery_label(), "63% · On battery");
    assert_eq!(RuntimeMetadata::clock_label(device.gpu_clock_hz), "768 MHz");
    let report = Report::new(Profile::default(), device.runtime(), Summary::default());
    let json = report.to_json();
    assert!(json.contains(r#""wifi_signal_bars": 2, "wifi_rssi_dbm": -63"#));
    let csv = report.to_csv();
    assert!(csv
        .lines()
        .next()
        .unwrap()
        .ends_with(",wifi_signal_bars,wifi_rssi_dbm"));
    assert!(csv.ends_with(",2,-63\n"));
    for expected in [
        "Nintendo Switch",
        "docked",
        "1020000000",
        "768000000",
        "1600000000",
        r#""battery_percent": 63"#,
        r#""battery_charging_enabled": false"#,
    ] {
        assert!(json.contains(expected), "{expected}");
    }
    let csv = report.to_csv_row();
    assert!(csv.contains("docked") && csv.contains("1020000000,768000000,1600000000"));
}

#[test]
fn wifi_without_rssi_keeps_real_zero_bars_and_no_fake_dbm() {
    let mut device = DeviceReadings {
        link: Link::Wifi(0),
        ..Default::default()
    };
    let report = Report::new(Profile::default(), device.runtime(), Summary::default());
    assert!(report
        .to_json()
        .contains(r#""wifi_signal_bars": 0, "wifi_rssi_dbm": null"#));
    assert!(report.to_csv().ends_with(",0,\n"));
    device.link = Link::Ethernet;
    device.wifi_rssi_dbm = Some(-63);
    assert!(device.runtime().wifi.is_none());
}

#[test]
fn missing_and_zero_measurements_remain_distinct() {
    let mut sample = DeviceReadings::default();
    assert_eq!(sample.link.label(), "-");
    assert_eq!(sample.battery_label(), "-");
    assert_eq!(sample.runtime().battery_percent, None);
    sample.battery_percent = Some(0);
    sample.link = Link::Ethernet;
    assert_eq!(sample.link.label(), "LAN");
    assert_eq!(sample.link.signal(), 0.0);
    assert_eq!(sample.battery_label(), "0%");
    assert_eq!(sample.runtime().battery_percent, Some(0));
}
