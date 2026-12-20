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
    };
    assert_eq!(device.link.label(), "2 / 3");
    assert_eq!(device.link.signal(), 2.0 / 3.0);
    assert_eq!(device.battery_label(), "63% · On battery");
    assert_eq!(RuntimeMetadata::clock_label(device.gpu_clock_hz), "768 MHz");
    let report = Report::new(Profile::default(), device.runtime(), Summary::default());
    let json = report.to_json();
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
